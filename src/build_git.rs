//! Git calls that decide whether a build is a release, shared by `build.rs`
//! (which stamps the build) and `summonr self-install` (which checks the
//! checkout again before installing).
//!
//! The answer must come from the checkout itself, so every call:
//! * drops every `GIT_*` variable from the environment (`GIT_DIR`,
//!   `GIT_WORK_TREE`, `GIT_INDEX_FILE`, `GIT_OBJECT_DIRECTORY`,
//!   `GIT_COMMON_DIR`, `GIT_CONFIG*`, …), which could point git at another
//!   repository, index or configuration;
//! * turns off the file-system monitor and the untracked cache, which can
//!   report a stale clean state;
//! * and [`hidden_changes`] treats index entries marked skip-worktree or
//!   assume-unchanged as dirty, since `git status` does not look at them.

use std::path::Path;
use std::process::Command;

/// Variables `build.rs` names in `rerun-if-env-changed`. They are cleared on
/// every call anyway; a change still forces the stamp to be recomputed.
#[allow(dead_code)]
pub const GIT_ENV: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_COMMON_DIR",
    "GIT_NAMESPACE",
    "GIT_CEILING_DIRECTORIES",
    "GIT_DISCOVERY_ACROSS_FILESYSTEM",
    "GIT_CONFIG",
    "GIT_CONFIG_GLOBAL",
    "GIT_CONFIG_SYSTEM",
    "GIT_CONFIG_NOSYSTEM",
    "GIT_CONFIG_COUNT",
    "GIT_CONFIG_PARAMETERS",
    "GIT_REPLACE_REF_BASE",
    "GIT_NO_REPLACE_OBJECTS",
];

/// `git -C dir …` with no inherited `GIT_*` variable and no fsmonitor,
/// untracked cache or replace refs.
pub fn command(dir: &Path) -> Command {
    let mut cmd = Command::new("git");
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("GIT_") {
            cmd.env_remove(&key);
        }
    }
    cmd.env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .arg("-C")
        .arg(dir)
        .args(["-c", "core.fsmonitor=false", "-c", "core.untrackedCache=false"]);
    cmd
}

/// Index entries `git status` does not check: from `git ls-files -v`, every
/// entry tagged `S` (skip-worktree) or with a lowercase tag
/// (assume-unchanged).
pub fn hidden_changes(ls_files_v: &str) -> Vec<String> {
    ls_files_v
        .lines()
        .filter(|line| {
            line.chars()
                .next()
                .is_some_and(|tag| tag == 'S' || tag.is_ascii_lowercase())
        })
        .map(|line| line.get(2..).unwrap_or(line).to_string())
        .collect()
}
