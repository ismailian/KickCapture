//! Explicit recording lifecycle state machine.

use std::fmt;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordingStatus {
    Initializing,
    Resolving,
    Connecting,
    Recording,
    Recovering,
    Stopping,
    Finalizing,
    Completed,
    Interrupted,
    Failed,
}

impl RecordingStatus {
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Interrupted | Self::Failed)
    }

    /// Allowed transitions (see README section 13). Any non-terminal state
    /// may fail or begin stopping.
    pub fn can_transition_to(self, next: Self) -> bool {
        use RecordingStatus::*;
        if self == next {
            return true;
        }
        match (self, next) {
            (s, Failed) if !s.is_terminal() => true,
            (Initializing | Resolving | Connecting | Recording | Recovering, Stopping) => true,
            (Initializing, Resolving)
            | (Resolving, Connecting)
            | (Connecting, Recording)
            | (Recording, Recovering)
            | (Recovering, Recording)
            | (Recovering, Resolving)
            | (Recording, Resolving)
            | (Stopping, Finalizing)
            | (Finalizing, Completed | Interrupted) => true,
            // `recover` re-opens an interrupted or crashed recording.
            (Interrupted | Recording | Recovering | Stopping | Finalizing, Initializing) => true,
            _ => false,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Initializing => "INITIALIZING",
            Self::Resolving => "RESOLVING",
            Self::Connecting => "CONNECTING",
            Self::Recording => "RECORDING",
            Self::Recovering => "RECOVERING",
            Self::Stopping => "STOPPING",
            Self::Finalizing => "FINALIZING",
            Self::Completed => "COMPLETED",
            Self::Interrupted => "INTERRUPTED",
            Self::Failed => "FAILED",
        }
    }
}

impl fmt::Display for RecordingStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

#[cfg(test)]
mod tests {
    use super::RecordingStatus::*;

    #[test]
    fn happy_path_is_allowed() {
        let path = [Initializing, Resolving, Connecting, Recording, Recovering, Recording, Stopping, Finalizing, Completed];
        for w in path.windows(2) {
            assert!(w[0].can_transition_to(w[1]), "{:?} -> {:?}", w[0], w[1]);
        }
    }

    #[test]
    fn invalid_transitions_are_rejected() {
        assert!(!Completed.can_transition_to(Recording));
        assert!(!Recording.can_transition_to(Completed));
        assert!(!Failed.can_transition_to(Stopping));
        assert!(!Initializing.can_transition_to(Recording));
        assert!(Recording.can_transition_to(Failed));
        assert!(!Completed.can_transition_to(Failed));
    }
}
