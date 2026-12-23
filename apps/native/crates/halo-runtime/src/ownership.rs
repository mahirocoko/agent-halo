use std::{
    collections::{BTreeMap, BTreeSet, HashSet, VecDeque},
    path::Path,
    time::{Duration, Instant},
};

use halo_core::{
    bridge::BridgeError,
    liveness::{
        LIVENESS_INTERVAL_MS, LivenessIdentity, LivenessTarget, LivenessTracker,
        MAX_LIVENESS_TARGETS, PROCESS_START_TOLERANCE_MS,
    },
    presence::event_session_status,
};
use halo_system::runtime_usage::{RuntimeUsageSnapshot, RuntimeUsageStatus};

use crate::{
    Event, HerdrTarget, ProtectedBridgeHost, SessionSummary, TrustedSessionTarget,
    TrustedSessionTargets,
};
use halo_core::protocol::EventType;

const MAX_SAMPLE_AGE: Duration = Duration::from_millis(LIVENESS_INTERVAL_MS * 2);
// Both bridge implementations can truncate history to their newest 500 rows.
const BRIDGE_REPLAY_LIMIT: usize = 500;
const SEEN_EVENT_LIMIT: usize = BRIDGE_REPLAY_LIMIT * 2;

#[derive(Default)]
pub struct Ownership {
    generation: u64,
    hydrated: bool,
    partial: bool,
    claims: BTreeMap<String, Claim>,
    protected_bridge_hosts: BTreeSet<ProtectedBridgeHost>,
    bridge_host_capacity_exceeded: bool,
    connected_at_ms: Option<i64>,
    seen_ids: HashSet<String>,
    seen_order: VecDeque<(String, i64)>,
    forgotten_through_ms: Option<i64>,
}

struct Claim {
    target: LivenessTarget,
    live: Option<Event>,
    verified: Verification,
    bound_start: Option<u64>,
}

#[derive(Default)]
enum Verification {
    #[default]
    Pending,
    Present {
        start: u64,
        checked_at: Instant,
    },
    Ended,
}

impl Ownership {
    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn reset(&mut self, connected_at_ms: Option<i64>) {
        self.generation = self.generation.wrapping_add(1);
        self.hydrated = false;
        self.partial = false;
        self.claims.clear();
        self.connected_at_ms = connected_at_ms;
    }

    pub fn snapshot(&mut self, accepted: usize, rejected: usize) {
        self.hydrated = true;
        self.partial |= rejected != 0 || accepted >= BRIDGE_REPLAY_LIMIT;
    }

    pub fn warning(&mut self, warning: &str) {
        if is_snapshot_retry(warning) {
            self.hydrated = false;
        } else {
            self.mark_partial();
        }
    }

    pub fn mark_partial(&mut self) {
        self.partial = true;
    }

    /// Remember event IDs across bridge subscriptions. Old events must stay
    /// ineligible even after their IDs leave the bounded deduplication window.
    pub fn remember(&mut self, event: &Event) -> bool {
        if !self.seen_ids.insert(event.id.clone()) {
            return false;
        }
        self.seen_order
            .push_back((event.id.clone(), event.timestamp_ms()));
        if self.seen_order.len() > SEEN_EVENT_LIMIT
            && let Some((id, at)) = self.seen_order.pop_front()
        {
            self.seen_ids.remove(&id);
            self.forgotten_through_ms = Some(
                self.forgotten_through_ms
                    .map_or(at, |previous| previous.max(at)),
            );
        }
        true
    }

    pub fn observe(&mut self, event: &Event, live: bool) {
        let first = self.remember(event);
        if event.event_type() == EventType::BridgeReady {
            self.observe_bridge_ready(event);
            return;
        }
        let at = event.timestamp_ms();
        let live = live
            && first
            && self
                .connected_at_ms
                .is_some_and(|connected| at >= connected)
            && self
                .forgotten_through_ms
                .is_none_or(|forgotten| at > forgotten);
        let Some(runtime) = &event.scope.runtime else {
            return;
        };
        let (Some(id), Some(cwd)) = (&event.scope.conversation_id, &event.scope.cwd) else {
            self.mark_partial();
            return;
        };
        let identity = LivenessIdentity {
            conversation_id: id.clone(),
            process_id: runtime.source_pid,
            source_started_at_ms: runtime.source_started_at_ms,
        };
        if let Some(claim) = self.claims.get_mut(id) {
            if claim.target.identity != identity
                || claim.target.cwd != *cwd
                || claim.target.source_kind != runtime.source_kind
            {
                self.mark_partial();
                return;
            }
            if live
                && claim
                    .live
                    .as_ref()
                    .is_none_or(|previous| previous.timestamp_ms() <= event.timestamp_ms())
            {
                claim.target.runtime_event_id.clone_from(&event.id);
                claim.live = Some(event.clone());
            }
        } else if self.claims.len() < MAX_LIVENESS_TARGETS {
            self.claims.insert(
                id.clone(),
                Claim {
                    target: LivenessTarget {
                        identity,
                        runtime_event_id: event.id.clone(),
                        cwd: cwd.clone(),
                        source_kind: runtime.source_kind.clone(),
                    },
                    live: live.then(|| event.clone()),
                    verified: Verification::Pending,
                    bound_start: None,
                },
            );
        } else {
            self.mark_partial();
        }
    }

    fn observe_bridge_ready(&mut self, event: &Event) {
        let scope = &event.scope;
        if scope.conversation_id.is_some() || scope.cwd.is_some() || scope.agent_id.is_some() {
            self.mark_partial();
            return;
        }
        let Some(runtime) = &scope.runtime else {
            return;
        };
        // The shipped Letta owner has process metadata but no session on
        // bridge_ready. Keep it solely as defensive process protection.
        if runtime.source_kind != "lettaHost" {
            self.mark_partial();
            return;
        }
        let host = ProtectedBridgeHost {
            process_id: runtime.source_pid,
            source_started_at_ms: runtime.source_started_at_ms,
        };
        if self.protected_bridge_hosts.len() < BRIDGE_REPLAY_LIMIT
            || self.protected_bridge_hosts.contains(&host)
        {
            self.protected_bridge_hosts.insert(host);
        } else {
            self.bridge_host_capacity_exceeded = true;
        }
    }

    pub fn protected_bridge_hosts(&self) -> Vec<ProtectedBridgeHost> {
        self.protected_bridge_hosts.iter().copied().collect()
    }

    pub fn sampling_targets(&self) -> impl Iterator<Item = &LivenessTarget> {
        self.claims.values().filter_map(|claim| {
            (!matches!(claim.verified, Verification::Ended)).then_some(&claim.target)
        })
    }

    pub fn has_tombstone_conflict(&self, liveness: &LivenessTracker) -> bool {
        // A tombstone bars this exact claim from the terminal target list.
        // Preserve uncertainty for Services until a native sample confirms
        // that the process identity actually ended.
        self.claims.values().any(|claim| {
            !matches!(claim.verified, Verification::Ended)
                && liveness.is_ended(&claim.target.identity)
        })
    }

    pub fn record(
        &mut self,
        target: &LivenessTarget,
        sample: &RuntimeUsageSnapshot,
        checked_at: Instant,
    ) {
        let Some(claim) = self.claims.get_mut(&target.identity.conversation_id) else {
            return;
        };
        if claim.target.identity != target.identity
            || claim.target.cwd != target.cwd
            || claim.target.source_kind != target.source_kind
            || matches!(claim.verified, Verification::Ended)
        {
            return;
        }
        claim.verified = match sample.status {
            RuntimeUsageStatus::Missing | RuntimeUsageStatus::PidReused => Verification::Ended,
            RuntimeUsageStatus::Ok => {
                match sample.process_start_time_ms.filter(|start| {
                    *start > 0
                        && start.abs_diff(target.identity.source_started_at_ms)
                            <= PROCESS_START_TOLERANCE_MS
                }) {
                    Some(start) if claim.bound_start.is_some_and(|bound| bound != start) => {
                        Verification::Ended
                    }
                    Some(start) => {
                        claim.bound_start = Some(start);
                        Verification::Present { start, checked_at }
                    }
                    None => Verification::Pending,
                }
            }
            _ => Verification::Pending,
        };
    }

    pub fn project(
        &self,
        rows: &[SessionSummary],
        now_ms: i64,
        now: Instant,
    ) -> TrustedSessionTargets {
        if !self.hydrated || self.partial || self.bridge_host_capacity_exceeded {
            return TrustedSessionTargets::Unknown;
        }
        let mut targets = Vec::new();
        for claim in self.claims.values() {
            let (start, checked_at) = match claim.verified {
                Verification::Ended => continue,
                Verification::Present { start, checked_at } => (start, checked_at),
                Verification::Pending => return TrustedSessionTargets::Unknown,
            };
            let Some(live) = &claim.live else {
                return TrustedSessionTargets::Unknown;
            };
            if now.saturating_duration_since(checked_at) >= MAX_SAMPLE_AGE {
                return TrustedSessionTargets::Unknown;
            }

            let identity = &claim.target.identity;
            let row = rows
                .iter()
                .find(|row| row.conversation_id == identity.conversation_id);
            let project = row
                .map(|row| row.project.as_str())
                .or_else(|| {
                    Path::new(&claim.target.cwd)
                        .file_name()
                        .and_then(|name| name.to_str())
                })
                .unwrap_or("Workspace");
            let status = row.map_or_else(|| event_session_status(live, now_ms), |row| row.status);
            let herdr = live
                .scope
                .runtime
                .as_ref()
                .and_then(|runtime| runtime.herdr.as_ref());
            targets.push(TrustedSessionTarget {
                conversation_id: identity.conversation_id.clone(),
                event_id: claim.target.runtime_event_id.clone(),
                process_id: identity.process_id,
                started_at_ms: start,
                cwd: claim.target.cwd.clone(),
                project: project.to_owned(),
                source_kind: claim.target.source_kind.clone(),
                herdr: exact_herdr(herdr, identity).cloned(),
                last_activity_ms: row
                    .map_or(live.timestamp_ms(), |row| row.last_activity_at_ms)
                    .max(0) as u64,
                quiet: !status.needs_liveness(),
            });
        }
        TrustedSessionTargets::Complete(targets)
    }
}

fn is_snapshot_retry(warning: &str) -> bool {
    // Within a subscription BridgeClient also reports a malformed SSE frame
    // as a Warning. Only its snapshot request errors can recover by hydrating.
    [
        BridgeError::Timeout,
        BridgeError::SnapshotUnavailable,
        BridgeError::SnapshotTooLarge,
    ]
    .iter()
    .any(|error| warning == error.to_string())
        || matches!(
            warning,
            "Agent Halo bridge HTTP request failed" | "Agent Halo bridge snapshot was malformed"
        )
        || warning.starts_with("Agent Halo bridge returned HTTP ")
}

fn exact_herdr<'a>(
    herdr: Option<&'a HerdrTarget>,
    identity: &LivenessIdentity,
) -> Option<&'a HerdrTarget> {
    herdr.filter(|pane| {
        pane.source_pid == identity.process_id
            && pane.source_started_at_ms == identity.source_started_at_ms
    })
}

#[cfg(test)]
mod tests {
    use halo_core::liveness::EndedIdentity;
    use serde_json::json;

    use super::*;

    fn event(id: &str, pid: i32) -> Event {
        serde_json::from_value(json!({
            "version": 2, "id": id, "timestamp": "2026-01-02T00:00:00Z",
            "conversationId": "fixture-session", "cwd": "/tmp/workspace-fixture",
            "runtime": {
                "sourcePid": pid, "sourceStartedAtMs": 1_700_000_000_000i64, "sourceKind": "codexHost",
                "herdr": {"socketPath": "/tmp/fixture.sock", "paneId": "pane-fixture",
                    "sourcePid": 42, "sourceStartedAtMs": 1_700_000_000_000i64},
            },
            "type": "turn_start", "data": {"inputCount": 1},
        })).unwrap()
    }

    fn verify_fixture(
        owner: &mut Ownership,
        at: i64,
        checked_at: Instant,
        status: RuntimeUsageStatus,
    ) {
        let target = owner.sampling_targets().next().unwrap().clone();
        let sample = RuntimeUsageSnapshot {
            conversation_id: target.identity.conversation_id.clone(),
            process_id: target.identity.process_id,
            process_start_time_ms: Some(target.identity.source_started_at_ms),
            cwd: Some(target.cwd.clone()),
            sampled_at_ms: at as u64,
            status,
            error: None,
            host: None,
            children: None,
        };
        owner.record(&target, &sample, checked_at);
    }

    #[test]
    fn targets_require_complete_hydration_live_provenance_and_a_fresh_exact_sample() {
        let mut owner = Ownership::default();
        let replay = event("fixture-event", 42);
        let now = Instant::now();
        let at = replay.timestamp_ms();
        owner.reset(Some(at));
        assert_eq!(owner.project(&[], at, now), TrustedSessionTargets::Unknown);
        owner.snapshot(1, 0);
        assert_eq!(
            owner.project(&[], at, now),
            TrustedSessionTargets::Complete(vec![])
        );

        owner.observe(&replay, false);
        verify_fixture(&mut owner, at, now, RuntimeUsageStatus::Ok);
        assert_eq!(owner.project(&[], at, now), TrustedSessionTargets::Unknown);
        owner.observe(&replay, true);
        assert_eq!(owner.project(&[], at, now), TrustedSessionTargets::Unknown);
        owner.observe(&event("fresh-event", 42), true);
        let TrustedSessionTargets::Complete(targets) = owner.project(&[], at, now) else {
            panic!("live exact identity should be available");
        };
        assert_eq!(targets[0].process_id, 42);
        assert_eq!(targets[0].herdr.as_ref().unwrap().pane_id, "pane-fixture");
        assert_eq!(
            owner.project(&[], at, now + MAX_SAMPLE_AGE),
            TrustedSessionTargets::Unknown
        );

        verify_fixture(&mut owner, at, now, RuntimeUsageStatus::Unavailable);
        assert_eq!(owner.project(&[], at, now), TrustedSessionTargets::Unknown);

        verify_fixture(&mut owner, at, now, RuntimeUsageStatus::Ok);
        owner.observe(&event("conflicting-identity", 99), true);
        assert_eq!(owner.project(&[], at, now), TrustedSessionTargets::Unknown);
        owner.reset(Some(at));
        owner.snapshot(0, 1);
        assert_eq!(owner.project(&[], at, now), TrustedSessionTargets::Unknown);
    }

    #[test]
    fn old_sse_id_cannot_establish_trust_before_or_after_reconnect_snapshot() {
        let prior = event("prior-live", 42);
        let now = Instant::now();
        let at = prior.timestamp_ms();
        let mut owner = Ownership::default();
        owner.reset(Some(at));
        owner.observe(&prior, true);
        owner.snapshot(1, 0);
        owner.observe(&prior, false);
        verify_fixture(&mut owner, at, now, RuntimeUsageStatus::Ok);
        assert!(matches!(
            owner.project(&[], at, now),
            TrustedSessionTargets::Complete(_)
        ));

        for replay_first in [false, true] {
            // Keep the timestamp equal across the reconnect to exercise ID
            // provenance independently of the connection's time floor.
            owner.reset(Some(at));
            if !replay_first {
                owner.observe(&prior, true);
            }
            owner.snapshot(1, 0);
            owner.observe(&prior, false);
            owner.observe(&prior, true);
            verify_fixture(&mut owner, at, now, RuntimeUsageStatus::Ok);
            assert_eq!(owner.project(&[], at, now), TrustedSessionTargets::Unknown);
            let genuinely_new = event(&format!("new-live-{replay_first}"), 42);
            owner.observe(&genuinely_new, true);
            assert!(
                matches!(owner.project(&[], at, now), TrustedSessionTargets::Complete(targets) if targets.first().is_some_and(|target| target.event_id == genuinely_new.id))
            );
        }
    }

    #[test]
    fn evicting_an_event_id_does_not_make_old_evidence_fresh() {
        let prior = event("expired-id", 42);
        let at = prior.timestamp_ms();
        let mut owner = Ownership::default();
        owner.reset(Some(at));
        owner.observe(&prior, true);
        for index in 0..SEEN_EVENT_LIMIT {
            owner.remember(&event(&format!("seen-{index}"), 42));
        }
        assert!(!owner.seen_ids.contains(&prior.id));
        owner.reset(Some(at));
        owner.snapshot(1, 0);
        owner.observe(&prior, true);
        let now = Instant::now();
        verify_fixture(&mut owner, at, now, RuntimeUsageStatus::Ok);
        assert_eq!(owner.project(&[], at, now), TrustedSessionTargets::Unknown);
    }

    #[test]
    fn capped_replay_cannot_assert_a_complete_population_even_with_a_verified_target() {
        let fresh = event("fresh-next-to-full-replay", 42);
        let at = fresh.timestamp_ms();
        let now = Instant::now();
        let mut owner = Ownership::default();
        owner.reset(Some(at));
        owner.snapshot(BRIDGE_REPLAY_LIMIT - 1, 0);
        assert_eq!(
            owner.project(&[], at, now),
            TrustedSessionTargets::Complete(vec![])
        );
        owner.snapshot(BRIDGE_REPLAY_LIMIT, 0);
        owner.observe(&fresh, true);
        verify_fixture(&mut owner, at, now, RuntimeUsageStatus::Ok);
        assert_eq!(owner.project(&[], at, now), TrustedSessionTargets::Unknown);
    }

    #[test]
    fn tombstone_conflicts_only_with_an_exact_host_not_confirmed_ended() {
        let live = event("host-before-tombstone", 42);
        let at = live.timestamp_ms();
        let now = Instant::now();
        let mut owner = Ownership::default();
        owner.reset(Some(at));
        owner.snapshot(0, 0);
        owner.observe(&live, true);
        verify_fixture(&mut owner, at, now, RuntimeUsageStatus::Ok);
        let exact = owner.sampling_targets().next().unwrap().identity.clone();
        let previous = LivenessIdentity {
            source_started_at_ms: exact.source_started_at_ms - 1,
            ..exact.clone()
        };
        let mut liveness = LivenessTracker::default();
        liveness.restore_ended(
            [EndedIdentity {
                identity: previous,
                ended_at_ms: at,
            }],
            at,
        );
        assert!(!owner.has_tombstone_conflict(&liveness));
        liveness.restore_ended(
            [EndedIdentity {
                identity: exact,
                ended_at_ms: at,
            }],
            at,
        );
        assert!(owner.has_tombstone_conflict(&liveness));
        verify_fixture(&mut owner, at, now, RuntimeUsageStatus::Unavailable);
        assert!(owner.has_tombstone_conflict(&liveness));
        verify_fixture(&mut owner, at, now, RuntimeUsageStatus::Missing);
        assert!(!owner.has_tombstone_conflict(&liveness));
        assert_eq!(
            owner.project(&[], at, now),
            TrustedSessionTargets::Complete(vec![])
        );
    }

    #[test]
    fn legacy_lifecycle_is_deny_only_and_malformed_scope_still_fails_closed() {
        let ready: Event = serde_json::from_value(json!({
            "version": 2, "id": "legacy-ready", "timestamp": "2026-01-02T00:00:00Z",
            "type": "bridge_ready", "data": {"port": 47621, "logFile": "", "ssePath": "/events", "healthPath": "/health"},
            "runtime": {"sourcePid": 42, "sourceStartedAtMs": 1_700_000_000_000i64, "sourceKind": "lettaHost"},
        })).unwrap();
        let at = ready.timestamp_ms();
        let now = Instant::now();
        let mut owner = Ownership::default();
        owner.reset(Some(at));
        owner.observe(&ready, true);
        assert!(owner.sampling_targets().next().is_none());
        assert_eq!(owner.project(&[], at, now), TrustedSessionTargets::Unknown);
        owner.snapshot(1, 0);
        assert_eq!(
            owner.project(&[], at, now),
            TrustedSessionTargets::Complete(vec![])
        );
        let protected = [ProtectedBridgeHost {
            process_id: 42,
            source_started_at_ms: 1_700_000_000_000,
        }];
        assert_eq!(owner.protected_bridge_hosts(), protected);

        owner.reset(Some(at));
        owner.snapshot(0, 0);
        assert_eq!(owner.protected_bridge_hosts(), protected);
        let mut invalid = event("malformed-session", 42);
        invalid.scope.cwd = None;
        owner.observe(&invalid, true);
        assert_eq!(owner.project(&[], at, now), TrustedSessionTargets::Unknown);
        owner.reset(Some(at));
        owner.snapshot(0, 0);
        invalid = ready;
        invalid.scope.conversation_id = Some("fake-bridge-session".into());
        invalid.scope.cwd = Some("/tmp/fixture".into());
        owner.observe(&invalid, true);
        assert!(owner.sampling_targets().next().is_none());
        assert_eq!(owner.project(&[], at, now), TrustedSessionTargets::Unknown);
    }
}
