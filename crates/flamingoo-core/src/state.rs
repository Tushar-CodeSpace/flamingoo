//! Domain lifecycle state enums and guarded transition predicates.
//!
//! String representations must match SQLite `CHECK` constraints in `migrations/0001_init.sql`.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::error::CoreError;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunState {
    Pending,
    Queued,
    Running,
    Cancelling,
    Succeeded,
    Failed,
    Cancelled,
    TimedOut,
}

impl RunState {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Cancelling => "cancelling",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::TimedOut => "timed_out",
        }
    }

    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            Self::Succeeded | Self::Failed | Self::Cancelled | Self::TimedOut
        )
    }

    pub fn can_transition_to(&self, next: Self) -> bool {
        matches!(
            (self, next),
            (Self::Pending, Self::Queued)
                | (Self::Queued, Self::Running)
                | (Self::Queued, Self::Cancelled)
                | (Self::Running, Self::Succeeded)
                | (Self::Running, Self::Failed)
                | (Self::Running, Self::TimedOut)
                | (Self::Running, Self::Cancelling)
                | (Self::Cancelling, Self::Cancelled)
        )
    }

    pub fn ensure_transition(&self, next: Self) -> Result<(), CoreError> {
        if self.can_transition_to(next) {
            Ok(())
        } else {
            Err(CoreError::InvalidTransition {
                entity: "run",
                from: self.as_str().to_string(),
                to: next.as_str().to_string(),
            })
        }
    }
}

impl fmt::Display for RunState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for RunState {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "pending" => Ok(Self::Pending),
            "queued" => Ok(Self::Queued),
            "running" => Ok(Self::Running),
            "cancelling" => Ok(Self::Cancelling),
            "succeeded" => Ok(Self::Succeeded),
            "failed" => Ok(Self::Failed),
            "cancelled" => Ok(Self::Cancelled),
            "timed_out" => Ok(Self::TimedOut),
            other => Err(CoreError::validation(format!("unknown run state: {other}"))),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobRunState {
    Blocked,
    Queued,
    Assigned,
    Running,
    Cancelling,
    Succeeded,
    Failed,
    Cancelled,
    Skipped,
    TimedOut,
}

impl JobRunState {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Blocked => "blocked",
            Self::Queued => "queued",
            Self::Assigned => "assigned",
            Self::Running => "running",
            Self::Cancelling => "cancelling",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Skipped => "skipped",
            Self::TimedOut => "timed_out",
        }
    }

    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            Self::Succeeded | Self::Failed | Self::Cancelled | Self::Skipped | Self::TimedOut
        )
    }

    pub fn is_active(&self) -> bool {
        matches!(self, Self::Assigned | Self::Running | Self::Cancelling)
    }

    pub fn can_transition_to(&self, next: Self) -> bool {
        matches!(
            (self, next),
            (Self::Blocked, Self::Queued)
                | (Self::Blocked, Self::Skipped)
                | (Self::Blocked, Self::Cancelled)
                | (Self::Queued, Self::Assigned)
                | (Self::Queued, Self::Cancelled)
                | (Self::Assigned, Self::Running)
                | (Self::Assigned, Self::Cancelling)
                | (Self::Assigned, Self::Failed)
                | (Self::Running, Self::Succeeded)
                | (Self::Running, Self::Failed)
                | (Self::Running, Self::TimedOut)
                | (Self::Running, Self::Cancelling)
                | (Self::Cancelling, Self::Cancelled)
        )
    }

    pub fn ensure_transition(&self, next: Self) -> Result<(), CoreError> {
        if self.can_transition_to(next) {
            Ok(())
        } else {
            Err(CoreError::InvalidTransition {
                entity: "job_run",
                from: self.as_str().to_string(),
                to: next.as_str().to_string(),
            })
        }
    }
}

impl fmt::Display for JobRunState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for JobRunState {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "blocked" => Ok(Self::Blocked),
            "queued" => Ok(Self::Queued),
            "assigned" => Ok(Self::Assigned),
            "running" => Ok(Self::Running),
            "cancelling" => Ok(Self::Cancelling),
            "succeeded" => Ok(Self::Succeeded),
            "failed" => Ok(Self::Failed),
            "cancelled" => Ok(Self::Cancelled),
            "skipped" => Ok(Self::Skipped),
            "timed_out" => Ok(Self::TimedOut),
            other => Err(CoreError::validation(format!(
                "unknown job_run state: {other}"
            ))),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepRunState {
    Pending,
    Running,
    Succeeded,
    Failed,
    Cancelled,
    Skipped,
    TimedOut,
}

impl StepRunState {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Skipped => "skipped",
            Self::TimedOut => "timed_out",
        }
    }

    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            Self::Succeeded | Self::Failed | Self::Cancelled | Self::Skipped | Self::TimedOut
        )
    }

    pub fn can_transition_to(&self, next: Self) -> bool {
        matches!(
            (self, next),
            (Self::Pending, Self::Running)
                | (Self::Pending, Self::Skipped)
                | (Self::Pending, Self::Cancelled)
                | (Self::Running, Self::Succeeded)
                | (Self::Running, Self::Failed)
                | (Self::Running, Self::TimedOut)
                | (Self::Running, Self::Cancelled)
        )
    }
}

impl fmt::Display for StepRunState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for StepRunState {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "pending" => Ok(Self::Pending),
            "running" => Ok(Self::Running),
            "succeeded" => Ok(Self::Succeeded),
            "failed" => Ok(Self::Failed),
            "cancelled" => Ok(Self::Cancelled),
            "skipped" => Ok(Self::Skipped),
            "timed_out" => Ok(Self::TimedOut),
            other => Err(CoreError::validation(format!(
                "unknown step_run state: {other}"
            ))),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunnerStatus {
    Online,
    Busy,
    Draining,
    Offline,
    Disabled,
}

impl RunnerStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Online => "online",
            Self::Busy => "busy",
            Self::Draining => "draining",
            Self::Offline => "offline",
            Self::Disabled => "disabled",
        }
    }
}

impl fmt::Display for RunnerStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for RunnerStatus {
    type Err = CoreError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "online" => Ok(Self::Online),
            "busy" => Ok(Self::Busy),
            "draining" => Ok(Self::Draining),
            "offline" => Ok(Self::Offline),
            "disabled" => Ok(Self::Disabled),
            other => Err(CoreError::validation(format!(
                "unknown runner status: {other}"
            ))),
        }
    }
}

/// Computes the aggregate terminal `RunState` once every job in a run is terminal.
pub fn compute_run_terminal_state(was_cancelling: bool, job_states: &[JobRunState]) -> RunState {
    if was_cancelling {
        return RunState::Cancelled;
    }
    if job_states.contains(&JobRunState::TimedOut) {
        return RunState::TimedOut;
    }
    if job_states.contains(&JobRunState::Failed) {
        return RunState::Failed;
    }
    if job_states.contains(&JobRunState::Cancelled) {
        return RunState::Cancelled;
    }
    RunState::Succeeded
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queued_run_transitions_directly_to_cancelled() {
        assert!(RunState::Queued.can_transition_to(RunState::Cancelled));
        assert!(!RunState::Queued.can_transition_to(RunState::Cancelling));
        assert!(RunState::Running.can_transition_to(RunState::Cancelling));
        assert!(RunState::Cancelling.can_transition_to(RunState::Cancelled));
    }

    #[test]
    fn terminal_states_are_immutable() {
        for next in [
            RunState::Pending,
            RunState::Queued,
            RunState::Running,
            RunState::Cancelling,
            RunState::Succeeded,
            RunState::Failed,
            RunState::Cancelled,
            RunState::TimedOut,
        ] {
            assert!(!RunState::Succeeded.can_transition_to(next));
            assert!(!RunState::Failed.can_transition_to(next));
            assert!(!RunState::Cancelled.can_transition_to(next));
            assert!(!RunState::TimedOut.can_transition_to(next));
        }
    }

    #[test]
    fn aggregate_run_state_precedence() {
        assert_eq!(
            compute_run_terminal_state(true, &[JobRunState::Succeeded]),
            RunState::Cancelled
        );
        assert_eq!(
            compute_run_terminal_state(false, &[JobRunState::Failed, JobRunState::TimedOut]),
            RunState::TimedOut
        );
        assert_eq!(
            compute_run_terminal_state(false, &[JobRunState::Succeeded, JobRunState::Skipped]),
            RunState::Succeeded
        );
    }
}
