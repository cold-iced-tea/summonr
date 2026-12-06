use serde_json::{json, Value};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

struct Env {
    root: PathBuf,
    home: PathBuf,
    bare: PathBuf,
    main_repo: PathBuf,
    worktree: PathBuf,
    gh_log: PathBuf,
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn run_git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", "Alice")
        .env("GIT_AUTHOR_EMAIL", "alice@example.com")
        .env("GIT_COMMITTER_NAME", "Alice")
        .env("GIT_COMMITTER_EMAIL", "alice@example.com")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

impl Env {
    fn new(mode: &str, branch: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "summonr-land-e2e-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed),
        ));
        let home = root.join("home");
        let bare = root.join("origin.git");
        let main_repo = root.join("demo");
        let worktree = root.join("demo-wt");
        let gh_log = root.join("gh.log");
        let gh_state = root.join("gh-state.json");
        let gh_script = root.join("fake-gh");

        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&bare).unwrap();
        std::fs::create_dir_all(&main_repo).unwrap();

        run_git(&bare, &["init", "--bare", "-b", "master"]);
        run_git(&main_repo, &["init", "-b", "master"]);
        run_git(&main_repo, &["remote", "add", "origin", bare.to_str().unwrap()]);
        std::fs::write(main_repo.join("README.md"), "hello\n").unwrap();
        run_git(&main_repo, &["add", "README.md"]);
        run_git(&main_repo, &["commit", "-q", "-m", "init"]);
        run_git(&main_repo, &["push", "-q", "-u", "origin", "master"]);

        run_git(
            &main_repo,
            &["worktree", "add", "-q", "-b", branch, worktree.to_str().unwrap(), "master"],
        );
        std::fs::write(worktree.join("change.txt"), "feature work\n").unwrap();
        run_git(&worktree, &["add", "change.txt"]);
        run_git(&worktree, &["commit", "-q", "-m", "add change"]);

        let init_state = json!({
            "mode": mode,
            "branch": branch,
            "bare": bare.to_string_lossy(),
            "pr_open": false,
            "merged": false,
            "polls": 0
        });
        std::fs::write(&gh_state, init_state.to_string()).unwrap();

        // Fake `gh` backed by python3 so JSON handling is exact and readable.
        let script = format!(
            r#"#!/usr/bin/env python3
import json, subprocess, sys

LOG = {log:?}
STATE = {state:?}
args = sys.argv[1:]
with open(LOG, "a") as f:
    f.write(" ".join(args) + "\n")

with open(STATE) as f:
    st = json.load(f)

def save():
    with open(STATE, "w") as f:
        json.dump(st, f)

def remote_head(branch):
    out = subprocess.check_output(
        ["git", "--git-dir", st["bare"], "rev-parse", "--verify", f"refs/heads/{{branch}}"],
        text=True,
    ).strip()
    return out

def remote_master():
    return remote_head("master")

if args[:2] == ["pr", "create"]:
    st["pr_open"] = True
    save()
    print("https://github.com/alice/demo/pull/42")
    sys.exit(0)

if args[:2] == ["pr", "list"]:
    want_checks = any("statusCheckRollup" in a for a in args)
    want_base = any("baseRefName" in a for a in args)
    if not st["pr_open"]:
        print("[]")
        sys.exit(0)
    if st["merged"] and not want_checks:
        print("[]")
        sys.exit(0)
    head = remote_head(st["branch"])
    if want_checks:
        st["polls"] += 1
        save()
        mode = st["mode"]
        if mode == "green":
            if st["polls"] == 1:
                checks = [{{"name": "ci", "status": "IN_PROGRESS", "conclusion": ""}}]
            else:
                checks = [{{"name": "ci", "status": "COMPLETED", "conclusion": "SUCCESS"}}]
        elif mode == "red":
            checks = [{{"name": "ci", "status": "COMPLETED", "conclusion": "FAILURE"}}]
        elif mode == "head_moved":
            head = "9" * 40
            checks = [{{"name": "ci", "status": "COMPLETED", "conclusion": "SUCCESS"}}]
        elif mode == "timeout":
            checks = [{{"name": "ci", "status": "IN_PROGRESS", "conclusion": ""}}]
        else:
            checks = []
        print(json.dumps([{{
            "number": 42,
            "url": "https://github.com/alice/demo/pull/42",
            "state": "MERGED" if st["merged"] else "OPEN",
            "isCrossRepository": False,
            "headRefOid": head,
            "statusCheckRollup": checks,
        }}]))
        sys.exit(0)
    if want_base:
        print(json.dumps([{{
            "number": 42,
            "url": "https://github.com/alice/demo/pull/42",
            "state": "OPEN",
            "isCrossRepository": False,
            "headRefOid": head,
            "baseRefName": "master",
            "baseRefOid": remote_master(),
        }}]))
        sys.exit(0)
    print(json.dumps([{{
        "url": "https://github.com/alice/demo/pull/42",
        "state": "OPEN",
        "isCrossRepository": False,
    }}]))
    sys.exit(0)

if args[:2] == ["pr", "merge"]:
    if "--match-head-commit" not in args:
        sys.stderr.write("missing --match-head-commit\n")
        sys.exit(1)
    sha = args[args.index("--match-head-commit") + 1]
    actual = remote_head(st["branch"])
    if sha != actual:
        sys.stderr.write(f"head sha mismatch: expected {{sha}}, actual {{actual}}\n")
        sys.exit(1)
    subprocess.check_call(
        ["git", "--git-dir", st["bare"], "update-ref", "refs/heads/master", sha]
    )
    st["merged"] = True
    save()
    sys.exit(0)

sys.stderr.write(f"unexpected gh invocation: {{args}}\n")
sys.exit(1)
"#,
            log = gh_log.to_string_lossy(),
            state = gh_state.to_string_lossy(),
        );
        std::fs::write(&gh_script, script).unwrap();
        std::fs::set_permissions(&gh_script, std::fs::Permissions::from_mode(0o755)).unwrap();

        let cfg_dir = home.join("config");
        std::fs::create_dir_all(&cfg_dir).unwrap();
        std::fs::write(
            cfg_dir.join("config.yaml"),
            format!(
                "gh: {}\nrepos:\n  demo:\n    path: {}\n    trunk: master\n    remote: origin\n",
                gh_script.display(),
                main_repo.display(),
            ),
        )
        .unwrap();

        let env = Self { root, home, bare, main_repo, worktree, gh_log };
        let ritual_path = repo_root().join("rituals/repo/land.yaml");
        let (code, _, err) = env.summonr(&["inscribe", ritual_path.to_str().unwrap()]);
        assert_eq!(code, 0, "inscribe failed: {err}");
        let (code, _, err) = env.summonr(&["allow", "land", "--from", "git", "--all"]);
        assert_eq!(code, 0, "allow git failed: {err}");
        let (code, _, err) = env.summonr(&["allow", "land", "--from", "gh", "--all"]);
        assert_eq!(code, 0, "allow gh failed: {err}");
        env
    }

    fn summonr(&self, args: &[&str]) -> (i32, String, String) {
        let out = Command::new(env!("CARGO_BIN_EXE_summonr"))
            .args(args)
            .env("SUMMONR_HOME", &self.home)
            .env("HOME", &self.home)
            .env_remove("SUMMONR_SOCKET")
            .env_remove("XDG_RUNTIME_DIR")
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("XDG_STATE_HOME")
            .env_remove("XDG_DATA_HOME")
            .env_remove("XDG_CACHE_HOME")
            .output()
            .unwrap();
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).to_string(),
            String::from_utf8_lossy(&out.stderr).to_string(),
        )
    }

    fn run_land(&self, branch: &str, timeout_ms: u64) -> (i32, Value, String) {
        let (code, stdout, stderr) = self.summonr(&[
            "run",
            "land",
            "--arg",
            "repo=demo",
            "--arg",
            &format!("branch={branch}"),
            "--arg",
            "interval_ms=5",
            "--arg",
            &format!("timeout_ms={timeout_ms}"),
            "--wait",
            "--json",
        ]);
        let parsed: Value = serde_json::from_str(&stdout).unwrap_or_else(|e| {
            panic!("invalid json (code={code}): {e}\nstdout:\n{stdout}\nstderr:\n{stderr}")
        });
        (code, parsed, stderr)
    }

    fn gh_calls(&self) -> String {
        std::fs::read_to_string(&self.gh_log).unwrap_or_default()
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        let _ = Command::new(env!("CARGO_BIN_EXE_summonr"))
            .env("SUMMONR_HOME", &self.home)
            .env("HOME", &self.home)
            .env_remove("SUMMONR_SOCKET")
            .env_remove("XDG_RUNTIME_DIR")
            .args(["core", "stop", "--json"])
            .output();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[test]
fn land_green_merges_and_cleans_up() {
    let env = Env::new("green", "feat/ok");
    let tip = run_git(&env.worktree, &["rev-parse", "HEAD"]);

    let (code, out, err) = env.run_land("feat/ok", 5000);
    assert_eq!(code, 0, "expected success: {out}\nstderr: {err}");
    assert_eq!(out["outcome"], "returned");
    let data = &out["data"]["result"];
    assert_eq!(data["state"], "landed");
    assert_eq!(data["pr"], "https://github.com/alice/demo/pull/42");
    assert_eq!(data["head_sha"], tip);
    assert_eq!(data["merge_commit"], tip);
    assert_eq!(
        data["cleaned"],
        json!({"remote_branch": true, "worktree": true, "local_branch": true})
    );

    // Remote branch deleted, worktree removed, local branch deleted.
    let remote_refs = run_git(&env.bare, &["for-each-ref", "--format=%(refname:short)", "refs/heads"]);
    assert_eq!(remote_refs, "master");
    assert!(!env.worktree.exists(), "worktree should be removed");
    let local_refs = run_git(&env.main_repo, &["for-each-ref", "--format=%(refname:short)", "refs/heads"]);
    assert_eq!(local_refs, "master");
}

#[test]
fn land_red_ci_returns_ci_failed_without_merging() {
    let env = Env::new("red", "feat/red");
    let tip = run_git(&env.worktree, &["rev-parse", "HEAD"]);

    let (code, out, err) = env.run_land("feat/red", 5000);
    assert_eq!(code, 0, "negative result should still be a completed run: {out}\nstderr: {err}");
    assert_eq!(out["outcome"], "returned");
    let data = &out["data"]["result"];
    assert_eq!(data["state"], "ci_failed");
    assert_eq!(data["head_sha"], tip);
    assert_eq!(data["merge_commit"], Value::Null);
    assert_eq!(
        data["cleaned"],
        json!({"remote_branch": false, "worktree": false, "local_branch": false})
    );
    assert!(!env.gh_calls().contains("pr merge"), "must not merge on red CI");
    assert!(env.worktree.exists(), "worktree should remain");
}

#[test]
fn land_head_moved_returns_head_moved_without_merging() {
    let env = Env::new("head_moved", "feat/moved");

    let (code, out, err) = env.run_land("feat/moved", 5000);
    assert_eq!(code, 0, "head_moved should be a completed run: {out}\nstderr: {err}");
    assert_eq!(out["outcome"], "returned");
    let data = &out["data"]["result"];
    assert_eq!(data["state"], "head_moved");
    assert_eq!(data["head_sha"], "9".repeat(40));
    assert_eq!(data["merge_commit"], Value::Null);
    assert_eq!(
        data["cleaned"],
        json!({"remote_branch": false, "worktree": false, "local_branch": false})
    );
    assert!(!env.gh_calls().contains("pr merge"), "must not merge when head moved");
}

#[test]
fn land_timeout_returns_timed_out_without_merging() {
    let env = Env::new("timeout", "feat/slow");

    let (code, out, err) = env.run_land("feat/slow", 30);
    assert_eq!(code, 0, "timed_out should be a completed run: {out}\nstderr: {err}");
    assert_eq!(out["outcome"], "returned");
    let data = &out["data"]["result"];
    assert_eq!(data["state"], "timed_out");
    assert_eq!(data["merge_commit"], Value::Null);
    assert_eq!(
        data["cleaned"],
        json!({"remote_branch": false, "worktree": false, "local_branch": false})
    );
    assert!(!env.gh_calls().contains("pr merge"), "must not merge on timeout");
}

#[test]
fn land_refuses_trunk() {
    let env = Env::new("green", "feat/ok");

    let (code, out, _) = env.run_land("master", 5000);
    assert_ne!(code, 0, "trunk must be refused: {out}");
    assert!(
        out.to_string().contains("trunk"),
        "expected trunk refusal message, got: {out}"
    );
    assert!(env.gh_calls().is_empty(), "must not invoke gh for trunk");
}

#[test]
fn land_refuses_missing_and_dirty_worktree() {
    let env = Env::new("green", "feat/dirty");

    // Missing worktree (branch exists locally without a worktree).
    run_git(&env.main_repo, &["branch", "feat/no-wt", "master"]);
    let (code, out, _) = env.run_land("feat/no-wt", 5000);
    assert_ne!(code, 0, "missing worktree must be refused: {out}");
    assert!(
        out.to_string().contains("worktree"),
        "expected missing worktree message, got: {out}"
    );

    // Dirty worktree.
    std::fs::write(env.worktree.join("scratch.txt"), "uncommitted\n").unwrap();
    let (code, out, _) = env.run_land("feat/dirty", 5000);
    assert_ne!(code, 0, "dirty worktree must be refused: {out}");
    assert!(
        out.to_string().contains("uncommitted changes"),
        "expected dirty worktree message, got: {out}"
    );
    assert!(env.gh_calls().is_empty(), "must not invoke gh when worktree is missing or dirty");
}
