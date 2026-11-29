//! Claude Code telemetry reconstruction.
//!
//! Transcript parsing rules, billing-mode detection, and the compatibility
//! fixtures under `fixtures/` are ported from
//! <https://github.com/dash0hq/dash0-agent-plugin> at commit
//! `093fb794a98a04f935eb91d7865aac959cc35eb0` (Apache-2.0). The upstream
//! `LICENSE` is copied to `fixtures/LICENSE`.

pub mod error;
pub mod gate;
pub mod hook;
pub mod observe;
pub mod otlp;
pub mod preflight;
pub mod pricing;
pub mod production;
pub mod sender;
pub mod state;
pub mod usage;

#[cfg(test)]
mod accounting;
#[cfg(test)]
mod attribution;
#[cfg(test)]
mod cutover;
#[cfg(test)]
mod fail_open;
#[cfg(test)]
mod gating;
#[cfg(test)]
pub(crate) mod hook_support;
#[cfg(test)]
mod metrics;
#[cfg(test)]
mod parity;
#[cfg(test)]
mod privacy;
#[cfg(test)]
mod real_process_shim;
#[cfg(test)]
mod spans;
#[cfg(test)]
mod test_support;
