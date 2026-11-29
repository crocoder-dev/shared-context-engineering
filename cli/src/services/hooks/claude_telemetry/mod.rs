//! Collects Claude Code lifecycle and model usage observations from hook
//! payloads and transcripts and exports them as OTLP log records through the
//! managed telemetry endpoint. Interpretation, deduplication, and aggregation
//! belong to the backend.
//!
//! The synthetic transcript fixtures under `fixtures/` are derived from
//! <https://github.com/dash0hq/dash0-agent-plugin> at commit
//! `093fb794a98a04f935eb91d7865aac959cc35eb0` (Apache-2.0). The upstream
//! `LICENSE` is copied to `fixtures/LICENSE`.

mod checkpoint;
mod error;
mod export;
mod hook;
mod transcript;

#[cfg(test)]
pub(crate) mod tests;

pub(crate) use error::TelemetryError;
pub(crate) use hook::{managed_collector, observe_hook, Authorization, Collector};
