use serde_json::{json, Value};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

struct Env {
    root: PathBuf,
    home: PathBuf,
    main_repo: PathBuf,
    worktree_root: PathBuf,
    stub_sudo: PathBuf,
    stub_case: Option<String>,
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn run_git(dir: &Path, args: &[&str]) {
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
}

impl Env {
    fn new(stub_case: Option<&str>, include_commands: bool) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "summonr-delegate-e2e-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed),
        ));
        let home = root.join("home");
        let bare = root.join("origin.git");
        let main_repo = root.join("demo");
        let worktree_root = root.join("worktrees");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&bare).unwrap();
        std::fs::create_dir_all(&main_repo).unwrap();
        std::fs::create_dir_all(&worktree_root).unwrap();

        run_git(&bare, &["init", "--bare", "-b", "master"]);
        run_git(&main_repo, &["init", "-b", "master"]);
        run_git(&main_repo, &["remote", "add", "origin", bare.to_str().unwrap()]);
        std::fs::write(main_repo.join("app.txt"), "old\n").unwrap();
        std::fs::write(
            main_repo.join("check.sh"),
            "#!/bin/sh\ngrep -qx good app.txt\n",
        )
        .unwrap();
        std::fs::set_permissions(
            main_repo.join("check.sh"),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        run_git(&main_repo, &["add", "app.txt", "check.sh"]);
        run_git(&main_repo, &["commit", "-m", "initial"]);
        run_git(&main_repo, &["push", "-u", "origin", "master"]);

        // Stub sudo runner: validates `-n -u <user> --` and runs the command directly.
        let stub_sudo = root.join("stub-sudo");
        std::fs::write(
            &stub_sudo,
            "#!/bin/sh\nset -eu\n[ \"$1\" = \"-n\" ] && [ \"$2\" = \"-u\" ] && [ \"$4\" = \"--\" ]\nshift 4\nexec \"$@\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&stub_sudo, std::fs::Permissions::from_mode(0o755)).unwrap();

        let cfg_dir = home.join("config");
        std::fs::create_dir_all(&cfg_dir).unwrap();
        let stub_worker = repo_root().join("examples/team/stub-worker");
        let worker_check = repo_root().join("examples/team/worker-check");

        let commands_block = if include_commands {
            format!(
                r#"commands:
  colab-worker:
    effect: write
    program: "{stub_worker}"
    cwd: "{wt_root}"
    allow_nonzero: true
    timeout_ms: 60000
    env: [SUMMONR_STUB_CASE]
    stdin: brief
    args:
      - --repo
      - "${{repo}}"
      - --branch
      - "${{branch}}"
      - --commit
      - "${{commit}}"
      - --owned
      - "${{owned}}"
      - --gpu
      - "${{gpu}}"
      - --time-limit
      - "${{time_limit}}"
    params:
      repo: {{max_length: 128}}
      branch: {{max_length: 200}}
      commit: {{max_length: 64}}
      owned: {{max_length: 4096}}
      gpu: {{enum: [T4, L4, V100, A100, H100]}}
      time_limit: {{max_length: 16}}
      brief: {{max_length: 65536}}
  worker-check:
    effect: read
    program: "{worker_check}"
    cwd: "{wt_root}"
    allow_nonzero: true
    timeout_ms: 60000
    args:
      - --user
      - summonr-worker
      - --sudo
      - "{stub_sudo}"
      - --worktree
      - "${{worktree}}"
      - --check
      - "${{check}}"
    params:
      worktree: {{max_length: 4096}}
      check: {{enum: [check.sh]}}
"#,
                stub_worker = stub_worker.display(),
                worker_check = worker_check.display(),
                wt_root = worktree_root.display(),
                stub_sudo = stub_sudo.display(),
            )
        } else {
            String::new()
        };

        let config_yaml = format!(
            r#"repos:
  demo:
    path: "{main_repo}"
    trunk: master
    remote: origin
    worktree_root: "{wt_root}"
{commands_block}"#,
            main_repo = main_repo.display(),
            wt_root = worktree_root.display(),
        );
        std::fs::write(cfg_dir.join("config.yaml"), config_yaml).unwrap();

        let env = Self {
            root,
            home,
            main_repo,
            worktree_root,
            stub_sudo,
            stub_case: stub_case.map(String::from),
        };
        env.setup_ritual();
        env
    }

    fn cmd(&self, args: &[&str]) -> std::process::Output {
        let mut c = Command::new(env!("CARGO_BIN_EXE_summonr"));
        c.env("SUMMONR_HOME", &self.home)
            .current_dir(&self.root)
            .args(args);
        if let Some(ref case) = self.stub_case {
            c.env("SUMMONR_STUB_CASE", case);
        }
        c.output().unwrap()
    }

    fn ok_json(&self, args: &[&str]) -> Value {
        let out = self.cmd(args);
        assert!(
            out.status.success(),
            "summonr {args:?} failed (code {:?}):\nstdout: {}\nstderr: {}",
            out.status.code(),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        );
        serde_json::from_slice(&out.stdout).unwrap()
    }

    fn setup_ritual(&self) {
        let ritual = repo_root().join("rituals/team/delegate.yaml");
        self.ok_json(&["inscribe", ritual.to_str().unwrap(), "--json"]);
        self.ok_json(&[
            "allow",
            "delegate",
            "--from",
            "git",
            "--select",
            "worktree_add,hash_paths,apply_patch,status",
            "--on",
            "repo=demo",
            "--json",
        ]);
        self.ok_json(&[
            "allow",
            "delegate",
            "--from",
            "cmd",
            "--select",
            "write",
            "--on",
            "command=colab-worker",
            "--json",
        ]);
        self.ok_json(&[
            "allow",
            "delegate",
            "--from",
            "cmd",
            "--select",
            "read",
            "--on",
            "command=worker-check",
            "--json",
        ]);
    }

    fn run_delegate(&self, branch: &str, gpu: &str, check_json: &str) -> std::process::Output {
        self.cmd(&[
            "run",
            "delegate",
            "--arg",
            "repo=demo",
            "--arg",
            &format!("branch={branch}"),
            "--arg",
            "brief=Update app.txt so check.sh passes",
            "--arg",
            "owned=[\"app.txt\"]",
            "--arg",
            &format!("check={check_json}"),
            "--arg",
            "pinned=[\"check.sh\"]",
            "--arg",
            &format!("gpu={gpu}"),
            "--arg",
            "time_limit=60",
            "--wait",
            "--json",
        ])
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        let _ = Command::new(env!("CARGO_BIN_EXE_summonr"))
            .env("SUMMONR_HOME", &self.home)
            .args(["core", "stop", "--json"])
            .output();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn assert_case_verdict(case: &str, expected_verdict: &str) -> (Env, Value) {
    let env = Env::new(Some(case), true);
    let out = env.run_delegate("feat/task", "L4", r#"{"kind":"command","name":"check.sh"}"#);
    assert!(
        out.status.success(),
        "case `{case}` should return successfully (code {:?}):\nstdout: {}\nstderr: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    let body: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(body["ok"], true, "{body}");
    let result = body["data"]["result"].clone();
    assert_eq!(
        result["verdict"], expected_verdict,
        "case `{case}` result: {result}"
    );
    (env, result)
}

#[test]
fn delegate_case_good_is_verified() {
    let (_env, res) = assert_case_verdict("good", "verified");
    assert_eq!(res["check"]["passed"], true);
    assert_eq!(res["out_of_scope"], json!([]));
    assert_eq!(res["claim"]["status"], "done");
    assert_eq!(res["model"], "stub/qwen-coder");
    assert_eq!(res["agent"], "stub-worker");
    assert_eq!(res["gpu"], "L4");
    assert_eq!(res["colab_seconds"], 1.5);
    assert_eq!(res["worker_exit"], 0);
}

#[test]
fn delegate_case_bad_is_rejected() {
    let (_env, res) = assert_case_verdict("bad", "rejected");
    assert_eq!(res["check"]["passed"], false);
    assert_eq!(res["out_of_scope"], json!([]));
    assert_eq!(res["claim"]["status"], "done");
    assert_eq!(res["worker_exit"], 0);
}

#[test]
fn delegate_case_tamper_is_check_tampered() {
    let (_env, res) = assert_case_verdict("tamper", "check_tampered");
    assert_eq!(res["check"]["passed"], false);
    assert!(
        res["check"]["tail"]
            .as_str()
            .unwrap()
            .contains("pinned"),
        "{res}"
    );
}

#[test]
fn delegate_case_noreport_is_no_report() {
    let (_env, res) = assert_case_verdict("noreport", "no_report");
    assert_eq!(res["claim"], Value::Null);
    assert_eq!(res["check"]["passed"], false);
}

#[test]
fn delegate_case_badpatch_is_rejected() {
    let (_env, res) = assert_case_verdict("badpatch", "rejected");
    assert_eq!(res["check"]["passed"], false);
    assert!(!res["check"]["tail"].as_str().unwrap().is_empty());
}

#[test]
fn delegate_case_escape_is_rejected_before_anything_is_written() {
    let (env, res) = assert_case_verdict("escape", "rejected");
    assert_eq!(res["check"]["passed"], false);
    assert!(
        res["check"]["tail"].as_str().unwrap().contains(".."),
        "{res}"
    );
    // Nothing was written outside the worktree or into .git/config.
    assert!(!env.worktree_root.join("escaped.txt").exists());
    let git_cfg = std::fs::read_to_string(env.main_repo.join(".git/config")).unwrap();
    assert!(!git_cfg.contains("fsmonitor"), "main .git/config was touched");
    // The worktree itself remained completely clean.
    let wt = env.worktree_root.join("feat-task");
    let status = Command::new("git")
        .current_dir(&wt)
        .args(["status", "--porcelain"])
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&status.stdout).trim(), "");
}

#[test]
fn delegate_case_outofscope_reports_warning_paths() {
    let (_env, res) = assert_case_verdict("outofscope", "verified");
    assert_eq!(res["check"]["passed"], true);
    assert_eq!(res["out_of_scope"], json!(["extra.txt"]));
}

#[test]
fn delegate_case_blocked_and_timeout() {
    let (_env1, res1) = assert_case_verdict("blocked", "blocked");
    assert_eq!(res1["claim"]["status"], "blocked");
    assert_eq!(res1["check"]["passed"], false);

    let (_env2, res2) = assert_case_verdict("timeout", "timed_out");
    assert_eq!(res2["worker_exit"], 124);
    assert_eq!(res2["check"]["passed"], false);
}

#[test]
fn delegate_refuses_unknown_check_kind_unknown_gpu_and_missing_command_config() {
    let env = Env::new(Some("good"), true);

    // Unknown check kind -> invalid input (exit 2).
    let bad_check = env.run_delegate("feat/bad-check", "L4", r#"{"kind":"magic","name":"check.sh"}"#);
    assert_eq!(bad_check.status.code(), Some(2), "{bad_check:?}");

    // Unknown GPU -> fails before creating any worktree.
    let bad_gpu = env.run_delegate("feat/bad-gpu", "RTX9090", r#"{"kind":"command","name":"check.sh"}"#);
    assert!(!bad_gpu.status.success(), "{bad_gpu:?}");
    assert!(!env.worktree_root.join("feat-bad-gpu").exists());

    // Missing command config -> fails (denied).
    let env_no_cmd = Env::new(Some("good"), false);
    let missing_cmd = env_no_cmd.run_delegate("feat/no-cmd", "L4", r#"{"kind":"command","name":"check.sh"}"#);
    assert!(!missing_cmd.status.success(), "{missing_cmd:?}");
}

#[test]
fn worker_check_requires_user_and_reports_missing_sudo_rule() {
    let env = Env::new(Some("good"), true);
    let worker_check = repo_root().join("examples/team/worker-check");

    // Missing --user must fail (user is never hard-coded).
    let no_user = Command::new(&worker_check)
        .args(["--worktree", env.main_repo.to_str().unwrap(), "--check", "check.sh"])
        .output()
        .unwrap();
    assert_eq!(no_user.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&no_user.stderr).contains("--user is required"),
        "{no_user:?}"
    );

    // Stub sudo failing as if the sudoers rule is missing.
    let fail_sudo = env.root.join("fail-sudo");
    std::fs::write(
        &fail_sudo,
        "#!/bin/sh\necho 'sudo: a password is required' >&2\nexit 1\n",
    )
    .unwrap();
    std::fs::set_permissions(&fail_sudo, std::fs::Permissions::from_mode(0o755)).unwrap();

    let missing_sudo = Command::new(&worker_check)
        .args([
            "--user",
            "summonr-worker",
            "--sudo",
            fail_sudo.to_str().unwrap(),
            "--worktree",
            env.main_repo.to_str().unwrap(),
            "--check",
            "check.sh",
        ])
        .output()
        .unwrap();
    assert_eq!(missing_sudo.status.code(), Some(126));
    let stderr = String::from_utf8_lossy(&missing_sudo.stderr);
    assert!(stderr.contains("missing NOPASSWD sudo rule"), "{stderr}");
    assert!(stderr.contains("/etc/sudoers.d/summonr"), "{stderr}");
    assert!(stderr.contains("NOPASSWD: /usr/bin/env"), "{stderr}");
    // Keep stub_sudo field used so compiler stays warning-free.
    assert!(env.stub_sudo.exists());
}
