//! Summonr runtime core: SQLite state (`store`), execution engine (`exec`),
//! JSON-RPC socket server/client (`core`, `rpc`), signed links/listeners,
//! epitaphs, presence, pacts, jobs, rites, and reliquaries.
//!
//! This is the sole crate in the workspace that links `rusqlite`.

pub use summonr_authority::{charter, scope};
pub use summonr_backend::{attune, backend, cassette, command_backend, io, plan, records};
pub use summonr_proto::{cancel, ipc_frame, outcome, schema, window_design};
pub use summonr_reagents::{
    cancellable_http, cmd_reagent, colab_reagent, file_reagent, gh_reagent, git_reagent,
    http_reagent, lot_reagent, mcp_reagent, reagent, reagents, sight_reagent, trial_reagent,
    wasm_reagent,
};
pub use summonr_ritual::{stdlib, touchstone};

#[cfg(test)]
pub(crate) use summonr_test_support::git_fixture;

pub mod core;
pub mod drill;
pub mod envelope;
pub mod epitaph;
pub mod exec;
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
