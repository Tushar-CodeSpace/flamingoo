//! Library entrypoint for `flamingood` (exposes router and services for integration tests).
#![allow(clippy::type_complexity)] // sqlx::query_as row tuples without the extra FromRow derive feature.

pub mod api;
pub mod auth;
pub mod config;
pub mod dispatcher;
pub mod embedded_runner;
pub mod events;
pub mod janitor;
pub mod recovery;
pub mod scheduler;
pub mod static_assets;
