//! Strongly typed UUIDv7 identifiers for domain entities.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::error::CoreError;

macro_rules! define_id {
    ($name:ident, $label:expr) => {
        #[derive(
            Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
        )]
        #[serde(transparent)]
        pub struct $name(Uuid);

        impl $name {
            /// Generates a new time-ordered UUIDv7 identifier.
            pub fn new() -> Self {
                Self(Uuid::now_v7())
            }

            /// Wraps an existing `Uuid`.
            pub fn from_uuid(uuid: Uuid) -> Self {
                Self(uuid)
            }

            /// Returns the underlying `Uuid`.
            pub fn as_uuid(&self) -> Uuid {
                self.0
            }

            /// Returns the hyphenated lowercase UUID string representation.
            pub fn as_string(&self) -> String {
                self.0.hyphenated().to_string()
            }
        }

        impl Default for $name {
            fn default() -> Self {
                Self::new()
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{}", self.0.hyphenated())
            }
        }

        impl FromStr for $name {
            type Err = CoreError;

            fn from_str(s: &str) -> Result<Self, Self::Err> {
                Uuid::parse_str(s).map(Self).map_err(|err| {
                    CoreError::validation(format!("invalid {} '{s}': {err}", $label))
                })
            }
        }
    };
}

define_id!(PipelineId, "pipeline_id");
define_id!(TriggerId, "trigger_id");
define_id!(RunId, "run_id");
define_id!(JobRunId, "job_run_id");
define_id!(StepRunId, "step_run_id");
define_id!(RunnerId, "runner_id");
define_id!(ArtifactId, "artifact_id");
define_id!(SecretId, "secret_id");
define_id!(ApiTokenId, "api_token_id");
