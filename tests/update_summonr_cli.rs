mod common;
use serde_json::{json, Value};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

struct Env {
    root: PathBuf,
    home: PathBuf,
    main_repo: PathBuf,
    install_dir: PathBuf,
    fake_bin: PathBuf,
    cargo_log: PathBuf,
    tmp_root: PathBuf,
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
    fn new(cargo_mode: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "summonr-update-e2e-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed),
        ));
        let home = root.join("home");
        let bare = root.join("origin.git");
        let main_repo = root.join("summonr-repo");
        let install_dir = root.join("local-bin");
        let fake_bin = root.join("fake-bin");
        let tmp_root = root.join("tmp");
        let cargo_log = root.join("cargo.log");

        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&bare).unwrap();
        std::fs::create_dir_all(&main_repo).unwrap();
        std::fs::create_dir_all(&install_dir).unwrap();
        std::fs::create_dir_all(&fake_bin).unwrap();
        std::fs::create_dir_all(&tmp_root).unwrap();

        // Bare origin + working repo with an existing v0.4.0 and a new release tag v0.4.1
        // plus a branch named v0.4.9 (NOT a tag) to verify branches are refused.
        run_git(&bare, &["init", "--bare", "-b", "master"]);
        run_git(&main_repo, &["init", "-b", "master"]);
        run_git(&main_repo, &["remote", "add", "origin", bare.to_str().unwrap()]);
        std::fs::write(main_repo.join("VERSION"), "0.4.0\n").unwrap();
        run_git(&main_repo, &["add", "VERSION"]);
        run_git(&main_repo, &["commit", "-q", "-m", "v0.4.0"]);
        run_git(&main_repo, &["tag", "-a", "v0.4.0", "-m", "release v0.4.0"]);
        run_git(&main_repo, &["push", "-q", "-u", "origin", "master", "v0.4.0"]);

        // Create release v0.4.1 directly on origin via a temporary clone so main_repo
        // doesn't even have v0.4.1 locally yet (exercises fetch-from-origin).
        let pusher = root.join("pusher");
        run_git(&root, &["clone", "-q", bare.to_str().unwrap(), pusher.to_str().unwrap()]);
        std::fs::write(pusher.join("VERSION"), "0.4.1\n").unwrap();
        run_git(&pusher, &["add", "VERSION"]);
        run_git(&pusher, &["commit", "-q", "-m", "release v0.4.1"]);
        run_git(&pusher, &["tag", "-a", "v0.4.1", "-m", "release v0.4.1"]);
        run_git(&pusher, &["push", "-q", "origin", "master", "refs/tags/v0.4.1"]);

        // Also create a branch (NOT a tag) named v0.4.9 on origin.
        run_git(&pusher, &["checkout", "-q", "-b", "v0.4.9"]);
        std::fs::write(pusher.join("VERSION"), "0.4.9\n").unwrap();
        run_git(&pusher, &["add", "VERSION"]);
        run_git(&pusher, &["commit", "-q", "-m", "branch v0.4.9"]);
        run_git(&pusher, &["push", "-q", "origin", "refs/heads/v0.4.9"]);
        std::fs::remove_dir_all(&pusher).unwrap();

        // Leave an uncommitted dirty file in main_repo to prove the ritual never
        // builds in or touches the user's working checkout.
        std::fs::write(main_repo.join("DIRTY_LOCAL_WORK.txt"), "do not touch\n").unwrap();

        // Pre-install fake current summonr 0.4.0 binary in install_dir.
        common::write_executable(
            &install_dir.join("summonr"),
            "#!/bin/sh\nif [ \"${1:-}\" = \"--version\" ]; then\n  echo \"summonr 0.4.0\"\n  exit 0\nfi\necho \"unexpected args: $*\" >&2\nexit 1\n",
        );

        // Fake `cargo` in fake_bin to keep tests fast and deterministic while verifying
        // exact flags (`build --release --locked` and `test --locked`) and temp checkout.
        let fake_cargo = format!(
            r##"#!/usr/bin/env python3
import os, pathlib, sys

LOG = {log:?}
MODE = {mode:?}
MAIN_REPO = os.path.realpath({main_repo:?})
args = sys.argv[1:]
cwd = os.path.realpath(os.getcwd())

with open(LOG, "a") as f:
    f.write(f"cwd={{cwd}} args={{' '.join(args)}}\n")

# Must NEVER run inside the user's working repo.
if cwd == MAIN_REPO or cwd.startswith(MAIN_REPO + os.sep):
    sys.stderr.write(f"refusing to run cargo inside working repo: {{cwd}}\n")
    sys.exit(99)

# Clean checkout must not contain the user's dirty local file.
if os.path.exists(os.path.join(cwd, "DIRTY_LOCAL_WORK.txt")):
    sys.stderr.write("dirty local file leaked into temp checkout\n")
    sys.exit(98)

target_dir = os.environ.get("CARGO_TARGET_DIR") or os.path.join(cwd, "target")
version = pathlib.Path(cwd, "VERSION").read_text().strip()
if MODE == "wrong_version":
    version = "0.4.0"

if args == ["build", "--release", "--locked"]:
    if MODE == "build_fail":
        sys.stderr.write("error[E0425]: simulated build failure\n")
        sys.exit(101)
    out_dir = pathlib.Path(target_dir, "release")
    out_dir.mkdir(parents=True, exist_ok=True)
    bin_path = out_dir / "summonr"
    bin_path.write_text(
        f"#!/bin/sh\nif [ \"${{1:-}}\" = \"--version\" ]; then\n  echo \"summonr {{version}}\"\n  exit 0\nfi\nexit 1\n"
    )
    os.chmod(bin_path, 0o755)
    sys.exit(0)

if args == ["test", "--locked"]:
    if MODE == "test_fail":
        sys.stderr.write("test suite_case ... FAILED\n")
        sys.exit(101)
    sys.exit(0)

sys.stderr.write(f"unexpected cargo invocation: {{args}}\n")
sys.exit(2)
"##,
            log = cargo_log.to_string_lossy(),
            mode = cargo_mode,
            main_repo = main_repo.to_string_lossy(),
        );
        common::write_executable(&fake_bin.join("cargo"), &fake_cargo);

        let helper = repo_root().join("scripts/update-summonr-helper");
        let cfg_dir = home.join("config");
        std::fs::create_dir_all(&cfg_dir).unwrap();
        let config_yaml = format!(
            r#"commands:
  update-summonr-version:
    effect: read
    program: "{helper}"
    cwd: "{main_repo}"
    args: [version, --install-dir, "${{install_dir}}"]
    params:
      install_dir: {{enum: ["{install_dir}"]}}
  update-summonr-fetch-tag:
    effect: read
    program: "{helper}"
    cwd: "{main_repo}"
    args: [fetch-tag, --tag, "${{tag}}"]
    params:
      tag: {{max_length: 32}}
  update-summonr-build:
    effect: read
    program: "{helper}"
    cwd: "{main_repo}"
    timeout_ms: 120000
    args: [build, --tag, "${{tag}}", --commit, "${{commit}}"]
    params:
      tag: {{max_length: 32}}
      commit: {{max_length: 40}}
  update-summonr-test:
    effect: read
    program: "{helper}"
    cwd: "{main_repo}"
    timeout_ms: 120000
    args: [test, --work-dir, "${{work_dir}}"]
    params:
      work_dir: {{max_length: 4096}}
  update-summonr-install:
    effect: write
    program: "{helper}"
    cwd: "{main_repo}"
    args: [install, --tag, "${{tag}}", --work-dir, "${{work_dir}}", --install-dir, "${{install_dir}}"]
    params:
      tag: {{max_length: 32}}
      work_dir: {{max_length: 4096}}
      install_dir: {{enum: ["{install_dir}"]}}
  update-summonr-cleanup:
    effect: read
    program: "{helper}"
    cwd: "{main_repo}"
    args: [cleanup, --work-dir, "${{work_dir}}"]
    params:
      work_dir: {{max_length: 4096}}
"#,
            helper = helper.display(),
            main_repo = main_repo.display(),
            install_dir = install_dir.display(),
        );
        std::fs::write(cfg_dir.join("config.yaml"), config_yaml).unwrap();

        let env = Self {
            root,
            home,
            main_repo,
            install_dir,
            fake_bin,
            cargo_log,
            tmp_root,
        };
        env.setup();
        env
    }

    fn path_env(&self) -> String {
        let base = std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".into());
        format!("{}:{base}", self.fake_bin.display())
    }

    fn cli(&self, args: &[&str]) -> (i32, Value) {
        let out = Command::new(env!("CARGO_BIN_EXE_summonr"))
            .env("SUMMONR_HOME", &self.home)
            .env("HOME", &self.home)
            .env("PATH", self.path_env())
            .env("TMPDIR", &self.tmp_root)
            .env_remove("SUMMONR_SOCKET")
            .env_remove("XDG_RUNTIME_DIR")
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("XDG_STATE_HOME")
            .env_remove("XDG_DATA_HOME")
            .env_remove("XDG_CACHE_HOME")
            .args(args)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        let code = out.status.code().unwrap_or(-1);
        let v: Value = serde_json::from_str(stdout.trim()).unwrap_or_else(|e| {
            panic!("summonr {args:?} (exit {code}) bad json: {e}\nstdout: {stdout}\nstderr: {stderr}")
        });
        (code, v)
    }

    fn setup(&self) {
        let ritual = repo_root().join("rituals/repo/update-summonr.yaml");
        let (code, v) = self.cli(&["inscribe", ritual.to_str().unwrap(), "--json"]);
        assert_eq!(code, 0, "inscribe failed: {v}");
        for cmd in [
            "update-summonr-version",
            "update-summonr-fetch-tag",
            "update-summonr-build",
            "update-summonr-test",
            "update-summonr-cleanup",
        ] {
            let on = format!("command={cmd}");
            let (code, v) = self.cli(&[
                "allow",
                "update-summonr",
                "--from",
                "cmd",
                "--select",
                "read",
                "--on",
                &on,
                "--json",
            ]);
            assert_eq!(code, 0, "allow {cmd} failed: {v}");
        }
        let (code, v) = self.cli(&[
            "allow",
            "update-summonr",
            "--from",
            "cmd",
            "--select",
            "write",
            "--on",
            "command=update-summonr-install",
            "--hold",
            "never",
            "--json",
        ]);
        assert_eq!(code, 0, "allow install failed: {v}");
    }

    fn run_update(&self, tag: &str, install_dir: &Path, simulate: bool) -> (i32, Value) {
        let tag_arg = format!("tag={tag}");
        let dir_arg = format!("install_dir={}", install_dir.display());
        let mut args = vec![
            "run",
            "update-summonr",
            "--arg",
            &tag_arg,
            "--arg",
            &dir_arg,
            "--wait",
            "--json",
        ];
        if simulate {
            args.push("--simulate");
        }
        self.cli(&args)
    }

    fn installed_version(&self) -> String {
        let out = Command::new(self.install_dir.join("summonr"))
            .arg("--version")
            .output()
            .unwrap();
        assert!(out.status.success());
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn assert_no_leaked_temp_dirs(&self) {
        let entries: Vec<_> = std::fs::read_dir(&self.tmp_root)
            .unwrap()
            .filter_map(std::result::Result::ok)
            .collect();
        assert!(
            entries.is_empty(),
            "expected no leaked temp dirs in {}, found: {:?}",
            self.tmp_root.display(),
            entries.iter().map(std::fs::DirEntry::path).collect::<Vec<_>>()
        );
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        let _ = Command::new(env!("CARGO_BIN_EXE_summonr"))
            .env("SUMMONR_HOME", &self.home)
            .env("HOME", &self.home)
            .env_remove("SUMMONR_SOCKET")
            .env_remove("XDG_RUNTIME_DIR")
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("XDG_STATE_HOME")
            .env_remove("XDG_DATA_HOME")
            .env_remove("XDG_CACHE_HOME")
            .args(["core", "stop", "--json"])
            .output();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[test]
fn update_summonr_compiles_cleanly() {
    let ritual = repo_root().join("rituals/repo/update-summonr.yaml");
    let out = Command::new(env!("CARGO_BIN_EXE_summonr"))
        .args(["compile", ritual.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "summonr compile failed: stdout={stdout}\nstderr={stderr}"
    );
    let v: Value = serde_json::from_str(stdout.trim()).unwrap();
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["data"]["valid"], true, "{v}");
}

#[test]
fn drill_covers_bad_tag_and_failed_test_with_writes_simulated() {
    let env = Env::new("test_fail");
    let drill_path = env.root.join("update-summonr.drill.yaml");
    let install_dir = env.install_dir.to_string_lossy();
    let drill_yaml = format!(
        r#"drill: update-summonr-guardrails
ritual: update-summonr
cases:
  - id: bad-tag-branch-name
    inputs:
      tag: master
      install_dir: "{install_dir}"
    expect:
      outcome: returned
      model_calls: 0
      counts: {{applied: 0, simulated: 0}}
      result:
        state: bad_tag
        new_version: null
        next: []
  - id: bad-tag-sha
    inputs:
      tag: 5e83399
      install_dir: "{install_dir}"
    expect:
      outcome: returned
      model_calls: 0
      counts: {{applied: 0, simulated: 0}}
      result:
        state: bad_tag
        new_version: null
        next: []
  - id: bad-tag-prerelease
    inputs:
      tag: v0.4.1-rc1
      install_dir: "{install_dir}"
    expect:
      outcome: returned
      model_calls: 0
      counts: {{applied: 0, simulated: 0}}
      result:
        state: bad_tag
        new_version: null
        next: []
  - id: bad-tag-remote-branch-not-tag
    inputs:
      tag: v0.4.9
      install_dir: "{install_dir}"
    expect:
      outcome: returned
      model_calls: 0
      counts: {{applied: 0, simulated: 0}}
      result:
        state: bad_tag
        old_version: "0.4.0"
        new_version: null
        next: []
  - id: failed-tests-never-installs
    inputs:
      tag: v0.4.1
      install_dir: "{install_dir}"
    expect:
      outcome: returned
      model_calls: 0
      counts: {{applied: 0, simulated: 0}}
      result:
        state: tests_failed
        old_version: "0.4.0"
        new_version: null
        next: []
"#
    );
    std::fs::write(&drill_path, drill_yaml).unwrap();

    let (code, v) = env.cli(&["cases", "update-summonr", "--against", drill_path.to_str().unwrap(), "--json"]);
    assert_eq!(code, 0, "drill failed: {v}");
    assert_eq!(v["data"]["passed"], 5, "{v}");
    assert_eq!(v["data"]["failed"], 0, "{v}");
    assert_eq!(env.installed_version(), "summonr 0.4.0");
    assert!(!env.install_dir.join("summonr.prev").exists());
    env.assert_no_leaked_temp_dirs();
}

#[test]
fn drill_simulated_install_leaves_binary_untouched() {
    let env = Env::new("ok");
    let drill_path = env.root.join("update-summonr-sim.drill.yaml");
    let install_dir = env.install_dir.to_string_lossy();
    let expected_sudo = format!(
        "sudo install -m 0755 {install_dir}/summonr /usr/local/bin/summonr"
    );
    let drill_yaml = format!(
        r#"drill: update-summonr-simulated-install
ritual: update-summonr
cases:
  - id: simulated-install
    inputs:
      tag: v0.4.1
      install_dir: "{install_dir}"
    expect:
      outcome: returned
      model_calls: 0
      counts: {{applied: 0, simulated: 1}}
      result:
        state: installed
        old_version: "0.4.0"
        new_version: "0.4.1"
        next:
          - summonr core restart
          - "{expected_sudo}"
"#
    );
    std::fs::write(&drill_path, drill_yaml).unwrap();

    let (code, v) = env.cli(&["cases", "update-summonr", "--against", drill_path.to_str().unwrap(), "--json"]);
    assert_eq!(code, 0, "drill failed: {v}");
    assert_eq!(v["data"]["passed"], 1, "{v}");
    assert_eq!(v["data"]["failed"], 0, "{v}");
    assert_eq!(env.installed_version(), "summonr 0.4.0");
    assert!(!env.install_dir.join("summonr.prev").exists());
    env.assert_no_leaked_temp_dirs();
}

#[test]
fn build_failure_stops_without_running_tests_or_installing() {
    let env = Env::new("build_fail");
    let (code, v) = env.run_update("v0.4.1", &env.install_dir, false);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["data"]["outcome"], "returned", "{v}");
    assert_eq!(
        v["data"]["result"],
        json!({
            "state": "build_failed",
            "old_version": "0.4.0",
            "new_version": null,
            "next": []
        })
    );
    let log = std::fs::read_to_string(&env.cargo_log).unwrap();
    assert!(log.contains("build --release --locked"), "{log}");
    assert!(!log.contains("test --locked"), "tests ran after build failed: {log}");
    assert_eq!(env.installed_version(), "summonr 0.4.0");
    assert!(!env.install_dir.join("summonr.prev").exists());
    env.assert_no_leaked_temp_dirs();
}

#[test]
fn live_install_backs_up_atomically_and_verifies_version() {
    let env = Env::new("ok");
    let (code, v) = env.run_update("v0.4.1", &env.install_dir, false);
    assert_eq!(code, 0, "{v}");
    assert_eq!(v["data"]["outcome"], "returned", "{v}");
    assert_eq!(
        v["data"]["result"],
        json!({
            "state": "installed",
            "old_version": "0.4.0",
            "new_version": "0.4.1",
            "next": [
                "summonr core restart",
                format!("sudo install -m 0755 {}/summonr /usr/local/bin/summonr", env.install_dir.display())
            ]
        })
    );

    // Installed binary reports 0.4.1, mode is 0755, backup reports 0.4.0, no leftover .new.
    assert_eq!(env.installed_version(), "summonr 0.4.1");
    let mode = std::fs::metadata(env.install_dir.join("summonr"))
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o755);
    assert!(!env.install_dir.join("summonr.new").exists());
    let prev = Command::new(env.install_dir.join("summonr.prev"))
        .arg("--version")
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&prev.stdout).trim(), "summonr 0.4.0");

    // Cargo ran build --release --locked and test --locked in clean temp checkout.
    let log = std::fs::read_to_string(&env.cargo_log).unwrap();
    assert!(log.contains("build --release --locked"), "{log}");
    assert!(log.contains("test --locked"), "{log}");

    // User's working repo remained completely untouched.
    assert!(env.main_repo.join("DIRTY_LOCAL_WORK.txt").exists());
    assert_eq!(
        std::fs::read_to_string(env.main_repo.join("VERSION")).unwrap(),
        "0.4.0\n"
    );

    env.assert_no_leaked_temp_dirs();
}

#[test]
fn version_mismatch_after_install_fails_loudly() {
    let env = Env::new("wrong_version");
    let (code, v) = env.run_update("v0.4.1", &env.install_dir, false);
    assert_ne!(code, 0, "expected failure on version mismatch: {v}");
    assert_ne!(v["data"]["outcome"], "returned", "{v}");
    assert_eq!(env.installed_version(), "summonr 0.4.0");
    assert!(!env.install_dir.join("summonr.new").exists());
    assert!(!env.install_dir.join("summonr.prev").exists());
    env.assert_no_leaked_temp_dirs();
}

#[test]
fn ungranted_install_dir_is_refused() {
    let env = Env::new("ok");
    let rogue_dir = env.root.join("rogue-bin");
    std::fs::create_dir_all(&rogue_dir).unwrap();
    let (code, v) = env.run_update("v0.4.1", &rogue_dir, false);
    assert_ne!(code, 0, "expected refusal for ungranted install_dir: {v}");
    assert!(!rogue_dir.join("summonr").exists());
    env.assert_no_leaked_temp_dirs();
}
