//! A standalone Sessions surface. The host owns presence, terminal focus and history.

use halo_core::presence::SessionStatus;
use halo_core::sessions::SessionSummary;

#[cfg(target_os = "macos")]
mod appkit;
#[cfg(target_os = "macos")]
pub use appkit::SessionsView;

/// A snapshot of the conversation at the time a history control was shown.
/// Revalidate the scope against the current store before applying a mutation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryTarget {
    pub conversation_id: String,
    pub last_activity_at_ms: i64,
    pub status: SessionStatus,
}

impl From<&SessionSummary> for HistoryTarget {
    fn from(row: &SessionSummary) -> Self {
        Self {
            conversation_id: row.conversation_id.clone(),
            last_activity_at_ms: row.last_activity_at_ms,
            status: row.status,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompletedScope {
    Session,
    Workspace,
    Section,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionAction {
    /// Use the host's guarded focus implementation to resolve the conversation.
    Focus { conversation_id: String },
    /// Hide completed history until fresh activity. One row, a group, or all visible completions.
    DismissCompleted {
        scope: CompletedScope,
        targets: Vec<HistoryTarget>,
    },
    /// Remove local history for the confirmed scope.
    DeleteHistory(Vec<HistoryTarget>),
    /// The detail route changed. The host can supply detail immediately with set_detail.
    SelectionChanged(Option<String>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionNotice {
    Status(String),
    Error(String),
}
