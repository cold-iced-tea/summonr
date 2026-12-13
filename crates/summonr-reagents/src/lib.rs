//! Summonr capability dispatch, bounded subprocess runner (`proc`),
//! `cancellable_http`, and all built-in reagents.

pub(crate) use summonr_proto::{cancel, schema};
pub(crate) use summonr_ritual::{ritual, stdlib};

pub(crate) mod util {
    pub use summonr_proto::config::*;
    pub use summonr_proto::util::*;
    #[cfg(test)]
    pub use summonr_test_support::write_executable;
}

#[cfg(test)]
pub(crate) use summonr_test_support::git_fixture;

pub mod cancellable_http;
pub mod reagent;
pub mod reagents;

pub use reagents::{
    cmd_reagent, colab_reagent, delete_scan_reagent, file_reagent, gh_reagent, git_reagent,
    http_reagent, lot_reagent, mcp_reagent, sight_reagent, trial_reagent, wasm_reagent,
};
