//! Summonr runtime core: SQLite state (`store`), execution engine (`exec`),
//! JSON-RPC socket server/client (`core`, `rpc`), signed links/listeners,
//! epitaphs, presence, pacts, jobs, rites, and reliquaries.
//!
//! This is the sole crate in the workspace that links `rusqlite`.

pub(crate) use summonr_authority::{charter, scope};
pub(crate) use summonr_authority::biba;
pub(crate) use summonr_backend::{attune, backend, cassette, command_backend, io, pinned_dir, plan, records};
pub(crate) use summonr_proto::{cancel, ipc_frame, outcome, schema, window_design};
pub(crate) use summonr_reagents::{file_reagent, git_reagent, reagent, reagents, trial_reagent};
pub(crate) use summonr_ritual::touchstone;

#[cfg(test)]
pub(crate) use summonr_test_support::git_fixture;

pub mod actuarial;
pub mod apert;
pub mod build_info;
pub mod chancery;
pub mod core;
pub mod drill;
pub mod envelope;
pub mod epitaph;
pub mod exec;
pub mod foqa;
pub mod held_integrity;
pub mod immunity;
pub mod inoculation;
pub mod jobs;
pub mod keys;
pub mod link;
pub mod listen;
pub mod pact;
pub mod presence;
pub mod reliquary;
pub mod requests;
pub mod rite;
pub mod ritual;
pub mod rpc;
pub mod sidecar;
pub mod store;
pub mod tls;
pub mod tsa;
pub mod util;

pub fn outcome_exit(outcome: &str) -> i32 {
    outcome
        .parse::<outcome::Outcome>()
        .map(outcome::Outcome::exit_code)
        .unwrap_or(11)
}
