//! Core domain library for `flamingoo`.
//!
//! Deliberately free of HTTP (`axum`, `reqwest`, `tower-http`) and CLI (`clap`) dependencies.

pub mod error;
pub mod ids;
pub mod pipeline;
pub mod queue;
pub mod runner;
pub mod security;
pub mod state;
pub mod storage;
pub mod workspace;

pub use error::CoreError;
