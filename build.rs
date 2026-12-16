//! Records which source this binary was built from, for `summonr --version`,
//! `summonr self-install` and `summonr doctor`.
//!
//! A build is a *release* build only when every one of these holds:
//! the work tree is clean (no modified, staged or untracked files), HEAD
//! carries the tag `v<crate version>`, HEAD is on `origin/master`, and
//! `SUMMONR_DEV_BUILD` is not set. Anything else is a *dev* build, and its
//! version says so. On a trusted builder, checkout, Git configuration and
//! toolchain, git runs with every `GIT_*` variable cleared (so
//! `GIT_DIR`/`GIT_WORK_TREE` cannot point it at another checkout), and
//! skip-worktree or assume-unchanged entries count as dirty.
//!
//! "On origin/master" and "tagged" are facts about this checkout's refs;
//! this stamp is not independent provenance on an untrusted host. The hall
//! installs only CI-built release artifacts (`release.yml`), verified via
//! `gh` against the release author, master ancestry, and workflow run.

use std::path::{Path, PathBuf};

#[path = "src/build_git.rs"]
mod build_git;

fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let out = build_git::command(dir).args(args).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim_end().to_string())
}

fn git_ok(dir: &Path, args: &[&str]) -> bool {
    build_git::command(dir).args(args).status().is_ok_and(|s| s.success())
}

fn main() {
    let root = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let version = std::env::var("CARGO_PKG_VERSION").expect("CARGO_PKG_VERSION");

    // Rebuild the facts whenever the sources, the branch, the index or the
    // tags change. Directories are watched recursively by cargo.
    for p in ["src", "crates", "examples", "Cargo.toml", "Cargo.lock", "build.rs"] {
        println!("cargo:rerun-if-changed={}", root.join(p).display());
    }
    println!("cargo:rerun-if-env-changed=SUMMONR_DEV_BUILD");
    for var in build_git::GIT_ENV {
        println!("cargo:rerun-if-env-changed={var}");
    }
    if let Some(git_dir) = git(&root, &["rev-parse", "--absolute-git-dir"]) {
        let git_dir = PathBuf::from(git_dir);
        let common = git(&root, &["rev-parse", "--git-common-dir"])
            .map(|c| if Path::new(&c).is_absolute() { PathBuf::from(c) } else { root.join(c) })
            .unwrap_or_else(|| git_dir.clone());
        for p in [git_dir.join("HEAD"), git_dir.join("index"), common.join("packed-refs"), common.join("refs")] {
            println!("cargo:rerun-if-changed={}", p.display());
        }
    }

    let sha = git(&root, &["rev-parse", "--verify", "HEAD"])
        .filter(|s| s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .unwrap_or_else(|| "unknown".into());
    let known = sha != "unknown";
    // Skip-worktree and assume-unchanged entries hide edits from `git
    // status`, so any such entry makes the tree dirty.
    let dirty = !known
        || git(&root, &["status", "--porcelain=v1", "--untracked-files=normal"])
            .is_none_or(|s| !s.is_empty())
        || git(&root, &["ls-files", "-v"]).is_none_or(|s| !build_git::hidden_changes(&s).is_empty());
    let tag = format!("v{version}");
    let tagged = known
        && git(&root, &["tag", "--points-at", "HEAD"])
            .is_some_and(|tags| tags.lines().any(|t| t == tag));
    let on_master = known
        && git_ok(&root, &["merge-base", "--is-ancestor", "HEAD", "refs/remotes/origin/master"]);
    let forced_dev = std::env::var_os("SUMMONR_DEV_BUILD").is_some_and(|v| !v.is_empty() && v != "0");
    let release = known && !dirty && tagged && on_master && !forced_dev;

    let mut why = Vec::new();
    if !known {
        why.push("no git commit");
    }
    if known && dirty {
        why.push("dirty tree");
    }
    if known && !tagged {
        why.push("untagged");
    }
    if known && !on_master {
        why.push("not on origin/master");
    }
    if forced_dev {
        why.push("SUMMONR_DEV_BUILD");
    }

    println!("cargo:rustc-env=SUMMONR_BUILD_SHA={sha}");
    println!("cargo:rustc-env=SUMMONR_BUILD_DIRTY={}", if dirty { "1" } else { "0" });
    println!("cargo:rustc-env=SUMMONR_BUILD_CHANNEL={}", if release { "release" } else { "dev" });
    println!("cargo:rustc-env=SUMMONR_BUILD_DEV_REASON={}", why.join(", "));
}
