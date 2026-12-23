//! Exact, read-only process liveness. The host supplies observations from its
//! platform process API. Every result stays attached to the sampled identity.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::{
    protocol::{Event, EventRuntime},
    sessions::SessionSummary,
};

pub const MAX_LIVENESS_TARGETS: usize = 64;
pub const MAX_ENDED_IDENTITIES: usize = 512;
pub const LIVENESS_INTERVAL_MS: u64 = 5_000;
pub const PROCESS_START_TOLERANCE_MS: u64 = 2_000;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LivenessIdentity {
    pub conversation_id: String,
    pub process_id: i32,
    pub source_started_at_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LivenessTarget {
    pub identity: LivenessIdentity,
    pub runtime_event_id: String,
    pub cwd: String,
    pub source_kind: String,
}

impl LivenessTarget {
    pub(crate) fn new(row: &SessionSummary, event: &Event, runtime: &EventRuntime) -> Option<Self> {
        let cwd = row
            .workspace_path
            .as_ref()
            .or(event.scope.cwd.as_ref())
            .filter(|cwd| !cwd.is_empty())?;
        Some(Self {
            identity: LivenessIdentity {
                conversation_id: row.conversation_id.clone(),
                process_id: runtime.source_pid,
                source_started_at_ms: runtime.source_started_at_ms,
            },
            runtime_event_id: event.id.clone(),
            cwd: cwd.clone(),
            source_kind: runtime.source_kind.clone(),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProcessObservation<'a> {
    Present {
        started_at_ms: u64,
        cwd: Option<&'a str>,
    },
    Missing,
    Unavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LivenessStatus {
    Alive,
    Missing,
    PidReused,
    IdentityMismatch,
    Unavailable,
}

impl LivenessStatus {
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Missing | Self::PidReused)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EndedIdentity {
    pub identity: LivenessIdentity,
    pub ended_at_ms: i64,
}

#[derive(Debug, Clone, Copy)]
struct ProcessBinding {
    started_at_ms: Option<u64>,
    sample: LivenessSample,
}

/// Dispatch order of one native request, shared by its distinct targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct LivenessSample(u64);

#[derive(Debug, Default)]
pub struct LivenessTracker {
    ended: HashMap<LivenessIdentity, i64>,
    bindings: HashMap<LivenessIdentity, ProcessBinding>,
    sample_sequence: u64,
}

impl LivenessTracker {
    pub fn is_ended(&self, identity: &LivenessIdentity) -> bool {
        self.ended.contains_key(identity)
    }

    pub fn ended_identities(&self) -> Vec<EndedIdentity> {
        let mut entries: Vec<_> = self
            .ended
            .iter()
            .map(|(identity, ended_at_ms)| EndedIdentity {
                identity: identity.clone(),
                ended_at_ms: *ended_at_ms,
            })
            .collect();
        entries.sort_by(|a, b| {
            b.ended_at_ms
                .cmp(&a.ended_at_ms)
                .then(a.identity.cmp(&b.identity))
        });
        entries
    }

    pub fn restore_ended(&mut self, entries: impl IntoIterator<Item = EndedIdentity>, now_ms: i64) {
        for entry in entries {
            if (0..=now_ms.saturating_add(300_000)).contains(&entry.ended_at_ms)
                && entry.identity.process_id > 1
                && entry.identity.source_started_at_ms > 0
                && !entry.identity.conversation_id.is_empty()
            {
                self.remember_end(entry.identity, entry.ended_at_ms);
            }
        }
    }

    /// Capture observation order before dispatching asynchronous process I/O.
    pub fn begin_sample(&mut self) -> LivenessSample {
        self.sample_sequence += 1;
        LivenessSample(self.sample_sequence)
    }

    /// Submit a validated, synchronous result in arrival order.
    pub fn record_status(
        &mut self,
        target: &LivenessTarget,
        status: LivenessStatus,
        sampled_at_ms: i64,
    ) {
        let sample = self.begin_sample();
        self.record_status_for_sample(target, status, sample, sampled_at_ms);
    }

    /// Apply a validated async result unless a newer request already reported
    /// on this identity. Wall time is used only to persist a terminal result.
    pub fn record_status_for_sample(
        &mut self,
        target: &LivenessTarget,
        status: LivenessStatus,
        sample: LivenessSample,
        sampled_at_ms: i64,
    ) {
        self.record_observation(target, status, None, sample, sampled_at_ms);
    }

    /// Classify and apply a synchronous observation in arrival order.
    pub fn observe(
        &mut self,
        target: &LivenessTarget,
        observation: ProcessObservation<'_>,
        sampled_at_ms: i64,
    ) -> LivenessStatus {
        let sample = self.begin_sample();
        self.observe_for_sample(target, observation, sample, sampled_at_ms)
    }

    /// A confirmed native start binds the identity before validating cwd,
    /// including when cwd is unreadable.
    pub fn observe_for_sample(
        &mut self,
        target: &LivenessTarget,
        observation: ProcessObservation<'_>,
        sample: LivenessSample,
        sampled_at_ms: i64,
    ) -> LivenessStatus {
        let bound_start = self
            .bindings
            .get(&target.identity)
            .and_then(|binding| binding.started_at_ms);
        let (status, start) = match observation {
            ProcessObservation::Missing => (LivenessStatus::Missing, None),
            ProcessObservation::Unavailable => (LivenessStatus::Unavailable, None),
            ProcessObservation::Present {
                started_at_ms: 0, ..
            } => (LivenessStatus::Unavailable, None),
            ProcessObservation::Present { started_at_ms, .. }
                if target.identity.source_started_at_ms.abs_diff(started_at_ms)
                    > PROCESS_START_TOLERANCE_MS
                    || bound_start.is_some_and(|bound| bound != started_at_ms) =>
            {
                (LivenessStatus::PidReused, None)
            }
            ProcessObservation::Present { started_at_ms, cwd } => {
                let status = match cwd {
                    None => LivenessStatus::Unavailable,
                    Some(cwd) if cwd != target.cwd => LivenessStatus::IdentityMismatch,
                    Some(_) => LivenessStatus::Alive,
                };
                (status, Some(started_at_ms))
            }
        };
        self.record_observation(target, status, start, sample, sampled_at_ms);
        status
    }

    fn record_observation(
        &mut self,
        target: &LivenessTarget,
        status: LivenessStatus,
        start: Option<u64>,
        sample: LivenessSample,
        sampled_at_ms: i64,
    ) {
        if self.is_ended(&target.identity)
            || self
                .bindings
                .get(&target.identity)
                .is_some_and(|binding| binding.sample >= sample)
        {
            return;
        }
        if status.is_terminal() {
            self.remember_end(target.identity.clone(), sampled_at_ms);
            return;
        }

        let binding = self
            .bindings
            .entry(target.identity.clone())
            .or_insert(ProcessBinding {
                started_at_ms: None,
                sample,
            });
        binding.started_at_ms = start.or(binding.started_at_ms);
        binding.sample = sample;
        if self.bindings.len() > MAX_ENDED_IDENTITIES
            && let Some((oldest, _)) = self
                .bindings
                .iter()
                .min_by_key(|(key, binding)| (binding.sample, *key))
        {
            let key = oldest.clone();
            self.bindings.remove(&key);
        }
    }

    fn remember_end(&mut self, identity: LivenessIdentity, ended_at_ms: i64) {
        self.bindings.remove(&identity);
        let at = self.ended.entry(identity).or_insert(ended_at_ms);
        *at = (*at).max(ended_at_ms);
        if self.ended.len() > MAX_ENDED_IDENTITIES
            && let Some((oldest, _)) = self.ended.iter().min_by_key(|(key, at)| (**at, *key))
        {
            let key = oldest.clone();
            self.ended.remove(&key);
        }
    }
}
