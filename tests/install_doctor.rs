//! `summonr --version`, `self-install`, `doctor` and `core migrate`, driven
//! through the CLI in temporary directories. Nothing here touches the real
//! install paths: every canonical directory is a temp dir, and nothing runs
//! as root.

mod common;
use common::CliHome;
use serde_json::Value;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

fn version_json(home: &CliHome) -> Value {
    home.ok_json(&["--version", "--json"])["data"].clone()
}

fn sha256(path: &Path) -> String {
    let out = Command::new("sha256sum").arg(path).output().unwrap();
    String::from_utf8_lossy(&out.stdout).split_whitespace().next().unwrap().to_string()
}

fn private_dir(path: &Path) {
    std::fs::create_dir_all(path).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// A minimal valid SQLite database with the given `user_version`.
fn sqlite_at_schema(path: &Path, version: i32) {
    let mut page = vec![0u8; 4096];
    page[0..16].copy_from_slice(b"SQLite format 3\0");
    page[16..24].copy_from_slice(&[0x10, 0x00, 1, 1, 0, 64, 32, 32]);
    page[24..28].copy_from_slice(&1u32.to_be_bytes());
    page[28..32].copy_from_slice(&1u32.to_be_bytes());
    page[56..60].copy_from_slice(&1u32.to_be_bytes());
    page[60..64].copy_from_slice(&version.to_be_bytes());
    page[92..96].copy_from_slice(&1u32.to_be_bytes());
    page[96..100].copy_from_slice(&3_046_000u32.to_be_bytes());
    page[100] = 0x0d;
    page[105..107].copy_from_slice(&4096u16.to_be_bytes());
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, page).unwrap();
}

#[test]
fn version_reports_crate_version_commit_and_schema() {
    let home = CliHome::new("summonr-version");
    let v = version_json(&home);
    assert_eq!(v["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(v["layout"], "generation", "{v}");
    assert!(v["schema"].as_i64().unwrap() >= 21, "{v}");
    let sha = v["sha"].as_str().unwrap();
    assert!(sha == "unknown" || (sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit())), "{v}");
    let channel = v["channel"].as_str().unwrap();
    assert!(channel == "release" || channel == "dev", "{v}");
    if v["dirty"] == true {
        assert_eq!(channel, "dev", "a dirty build is never a release: {v}");
    }
    let build = v["build"].as_str().unwrap();
    assert!(build.starts_with(env!("CARGO_PKG_VERSION")), "{v}");
    assert_eq!(build.contains("-dev+"), channel == "dev", "{v}");
    // The text form names the same facts.
    let out = home.cmd().arg("--version").output().unwrap();
    let line = String::from_utf8_lossy(&out.stdout);
    assert!(line.starts_with(&format!("summonr {}", env!("CARGO_PKG_VERSION"))), "{line}");
    assert!(line.contains(&sha[..sha.len().min(12)]), "{line}");
    assert!(line.contains(&format!("schema {}", v["schema"])), "{line}");
}

#[test]
fn self_install_refuses_a_checkout_that_is_not_this_build() {
    let home = CliHome::new("summonr-selfinstall-src");
    let repo = home.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    common::run_git(&repo, &["init", "-q", "-b", "master"]);
    std::fs::write(repo.join("f"), "x").unwrap();
    common::run_git(&repo, &["add", "."]);
    common::run_git(&repo, &["commit", "-q", "-m", "x"]);
    std::fs::write(repo.join("f"), "dirty").unwrap();
    let bin = home.join("bin");
    private_dir(&bin);
    let (code, body) = home.run_json(&["self-install", "--repo", repo.to_str().unwrap(), "--bin-dir", bin.to_str().unwrap()]);
    assert_eq!(code, 2, "{body}");
    let msg = body["error"]["message"].as_str().unwrap();
    assert!(msg.contains("rebuild") || msg.contains("not built from a git checkout"), "{msg}");
    assert!(!bin.join("summonr").exists(), "nothing installed");
}

#[test]
fn the_root_step_is_refused_without_root_and_its_hash() {
    let home = CliHome::new("summonr-selfinstall-root");
    let (code, body) = home.run_json(&["self-install", "--system", "--sha256", &"0".repeat(64)]);
    assert_eq!(code, 2, "{body}");
    assert!(body["error"]["message"].as_str().unwrap().contains("with sudo"), "{body}");
    let (code, body) = home.run_json(&["self-install", "--sha256", &"0".repeat(64)]);
    assert_eq!(code, 2, "{body}");
}

#[test]
fn dev_self_install_installs_one_binary_and_links_the_stale_copy() {
    let home = CliHome::new("summonr-selfinstall-dev");
    if version_json(&home)["channel"] == "release" {
        return; // `--dev` is refused for a release build; covered by unit tests.
    }
    let bin = home.join("canon");
    private_dir(&bin);
    let local = home.join(".local/bin");
    private_dir(&local);
    std::fs::write(local.join("summonr"), b"\x7fELF a stale copy").unwrap();
    let path = format!("{}:/usr/bin:/bin", local.display());
    // This machine's own system units may name state databases this user
    // cannot read; that refusal has its own test below.
    let out = home
        .cmd()
        .env("PATH", &path)
        .args(["self-install", "--dev", "--force-unknown-schema", "--bin-dir", bin.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    let body: Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&out.stdout)));
    let code = out.status.code().unwrap();
    // 12 only when this machine has other summonr units the temp canonical cannot satisfy.
    assert!(code == 0 || code == 12, "{body}");
    let canonical = bin.join("summonr");
    assert_eq!(sha256(&canonical), sha256(Path::new(env!("CARGO_BIN_EXE_summonr"))));
    assert_eq!(std::fs::metadata(&canonical).unwrap().permissions().mode() & 0o7777, 0o755);
    assert_eq!(std::fs::read_link(local.join("summonr")).unwrap(), canonical);
    let steps = body["data"]["steps"].to_string();
    assert!(steps.contains("install") && steps.contains("link"), "{body}");
    // Running it again changes nothing.
    let again = home
        .cmd()
        .env("PATH", &path)
        .args(["self-install", "--dev", "--force-unknown-schema", "--bin-dir", bin.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    let body: Value = serde_json::from_slice(&again.stdout).unwrap();
    assert_eq!(body["data"]["canonical"]["current"], true, "{body}");
    assert!(!body["data"]["steps"].to_string().contains("link "), "{body}");
}

#[test]
fn self_install_refuses_a_database_it_cannot_read() {
    let home = CliHome::new("summonr-selfinstall-unreadable");
    if version_json(&home)["channel"] == "release" || unsafe { libc::geteuid() } == 0 {
        return; // A release build refuses on the source check first; root reads everything.
    }
    let bin = home.join("canon");
    private_dir(&bin);
    // A user unit whose state database this user cannot read.
    let other = home.join("service-home");
    sqlite_at_schema(&other.join("state/summonr.db"), 1);
    std::fs::set_permissions(other.join("state/summonr.db"), std::fs::Permissions::from_mode(0o000)).unwrap();
    let units = home.join(".config/systemd/user");
    std::fs::create_dir_all(&units).unwrap();
    std::fs::write(
        units.join("summonr-test.service"),
        format!("[Service]\nEnvironment=SUMMONR_HOME={}\nExecStart={}/summonr core\n", other.display(), bin.display()),
    )
    .unwrap();
    let run = |extra: &[&str]| {
        let mut args = vec!["self-install", "--dev", "--bin-dir", bin.to_str().unwrap(), "--json"];
        args.extend(extra);
        let out = home.cmd().env("XDG_CONFIG_HOME", home.join(".config")).args(&args).output().unwrap();
        (out.status.code().unwrap(), serde_json::from_slice::<Value>(&out.stdout).unwrap())
    };
    let (code, body) = run(&[]);
    assert_eq!(code, 5, "{body}");
    assert!(body["error"]["message"].as_str().unwrap().contains("cannot tell the schema"), "{body}");
    assert!(!bin.join("summonr").exists(), "nothing installed");
    let (code, body) = run(&["--force-unknown-schema"]);
    assert!(code == 0 || code == 12, "{body}");
    assert!(bin.join("summonr").exists());
}

#[test]
fn self_install_refuses_when_the_database_is_newer_than_the_binary() {
    let home = CliHome::new("summonr-selfinstall-newer");
    let v = version_json(&home);
    sqlite_at_schema(&home.join("state/summonr.db"), v["schema"].as_i64().unwrap() as i32 + 1);
    let bin = home.join("canon");
    private_dir(&bin);
    let dev = if v["channel"] == "dev" { vec!["--dev"] } else { vec![] };
    let mut args = vec!["self-install", "--bin-dir", bin.to_str().unwrap()];
    args.extend(dev);
    let (code, body) = home.run_json(&args);
    if v["channel"] == "release" && code == 2 {
        return; // A release build refuses on the source check first.
    }
    assert_eq!(code, 5, "{body}");
    let msg = body["error"]["message"].as_str().unwrap();
    assert!(msg.contains("refusing to downgrade") && msg.contains(v["build"].as_str().unwrap()), "{msg}");
    assert!(!bin.join("summonr").exists(), "nothing installed");
}

#[test]
fn core_migrate_refuses_a_newer_database_without_touching_it() {
    let home = CliHome::new("summonr-migrate-newer");
    let db = home.join("state/summonr.db");
    sqlite_at_schema(&db, i32::MAX);
    let before = sha256(&db);
    let (code, body) = home.run_json(&["core", "migrate"]);
    assert_eq!(code, 5, "{body}");
    let msg = body["error"]["message"].as_str().unwrap();
    assert!(msg.contains("is newer than schema version") && msg.contains("writer version unknown"), "{msg}");
    assert!(msg.contains(version_json(&home)["build"].as_str().unwrap()), "names this binary's build: {msg}");
    assert!(!home.join("state/backups").exists());
    assert_eq!(sha256(&db), before, "the refused database is untouched");
}

#[test]
fn core_migrate_with_no_database_says_so() {
    let home = CliHome::new("summonr-migrate-none");
    let (code, body) = home.run_json(&["core", "migrate"]);
    assert_eq!(code, 11, "{body}");
    assert!(body["error"]["message"].as_str().unwrap().contains("no state database"), "{body}");
}

#[test]
fn doctor_flags_a_drifted_copy() {
    let home = CliHome::new("summonr-doctor-cli");
    let canon = home.join("canon");
    private_dir(&canon);
    std::fs::copy(env!("CARGO_BIN_EXE_summonr"), canon.join("summonr")).unwrap();
    let cargo = home.join(".cargo/bin");
    private_dir(&cargo);
    std::fs::write(cargo.join("summonr"), b"an older build").unwrap();
    std::fs::write(
        home.join(".claude.json"),
        format!(r#"{{"mcpServers":{{"summonr":{{"command":"{}","args":["mcp"]}}}}}}"#, cargo.join("summonr").display()),
    )
    .unwrap();
    let out = home
        .cmd()
        .env("PATH", format!("{}:/usr/bin:/bin", canon.display()))
        .args(["doctor", "--bin-dir", canon.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(12), "{}", String::from_utf8_lossy(&out.stdout));
    let body: Value = serde_json::from_slice(&out.stdout).unwrap();
    let problems = body["data"]["problems"].to_string();
    assert!(problems.contains("different summonr binaries"), "{problems}");
    assert!(problems.contains(".claude.json (Claude Code: summonr)"), "{problems}");
    let binaries = body["data"]["binaries"].as_array().unwrap();
    let canon_entry = binaries.iter().find(|b| b["path"] == canon.join("summonr").to_str().unwrap()).unwrap();
    assert_eq!(canon_entry["build"], version_json(&home)["build"], "build read from the bytes: {canon_entry}");
    let stale = binaries.iter().find(|b| b["path"] == cargo.join("summonr").to_str().unwrap()).unwrap();
    assert_eq!(stale["build"], Value::Null);
}

#[test]
fn self_install_refuses_unsafe_bin_dir_and_never_prints_sudo_for_it() {
    let home = CliHome::new("summonr-selfinstall-h1");
    if version_json(&home)["channel"] == "release" || unsafe { libc::geteuid() } == 0 {
        return;
    }
    let bin = home.join("writable-bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o775)).unwrap();
    let out = home
        .cmd()
        .args(["self-install", "--dev", "--force-unknown-schema", "--bin-dir", bin.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    let code = out.status.code().unwrap();
    let body: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(code, 2, "must refuse unsafe 0775 dir instead of printing sudo: {body}");
    assert!(body["error"]["message"].as_str().unwrap().contains("unsafe install directory"), "{body}");
    assert!(!out.stdout.windows(4).any(|w| w == b"sudo"), "must never emit sudo command: {body}");
}

#[test]
fn self_install_repairs_symlink_or_0777_canonical_with_matching_bytes() {
    let home = CliHome::new("summonr-selfinstall-m01");
    if version_json(&home)["channel"] == "release" || unsafe { libc::geteuid() } == 0 {
        return;
    }
    let bin = home.join("canon");
    private_dir(&bin);
    let real_copy = home.join("elsewhere");
    std::fs::copy(env!("CARGO_BIN_EXE_summonr"), &real_copy).unwrap();
    std::fs::set_permissions(&real_copy, std::fs::Permissions::from_mode(0o755)).unwrap();
    // Case 1: canonical is a symlink pointing to identical bytes.
    std::os::unix::fs::symlink(&real_copy, bin.join("summonr")).unwrap();
    let out = home
        .cmd()
        .args(["self-install", "--dev", "--force-unknown-schema", "--bin-dir", bin.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    let code = out.status.code().unwrap();
    let body: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(code == 0 || code == 12, "{body}");
    assert_eq!(body["data"]["canonical"]["current"], false, "symlink must not be treated as current: {body}");
    let meta = std::fs::symlink_metadata(bin.join("summonr")).unwrap();
    assert!(meta.file_type().is_file(), "symlink must be replaced by a regular file");
    assert_eq!(meta.permissions().mode() & 0o7777, 0o755);

    // Case 2: canonical is a regular file with mode 0777 and identical bytes.
    std::fs::set_permissions(bin.join("summonr"), std::fs::Permissions::from_mode(0o777)).unwrap();
    let out = home
        .cmd()
        .args(["self-install", "--dev", "--force-unknown-schema", "--bin-dir", bin.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    let code = out.status.code().unwrap();
    let body: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(code == 0 || code == 12, "{body}");
    assert_eq!(body["data"]["canonical"]["current"], false, "0777 file must not be treated as current: {body}");
    assert_eq!(std::fs::symlink_metadata(bin.join("summonr")).unwrap().permissions().mode() & 0o7777, 0o755);
}

#[test]
fn self_install_link_only_does_not_refuse_on_unreadable_foreign_unit_db() {
    let home = CliHome::new("summonr-selfinstall-m03");
    if version_json(&home)["channel"] == "release" || unsafe { libc::geteuid() } == 0 {
        return;
    }
    let bin = home.join("canon");
    private_dir(&bin);
    // Pre-install canonical with proper type, mode and owner.
    std::fs::copy(env!("CARGO_BIN_EXE_summonr"), bin.join("summonr")).unwrap();
    std::fs::set_permissions(bin.join("summonr"), std::fs::Permissions::from_mode(0o755)).unwrap();
    let other = home.join("service-home");
    sqlite_at_schema(&other.join("state/summonr.db"), 1);
    std::fs::set_permissions(other.join("state/summonr.db"), std::fs::Permissions::from_mode(0o000)).unwrap();
    let units = home.join(".config/systemd/user");
    std::fs::create_dir_all(&units).unwrap();
    std::fs::write(
        units.join("summonr-test.service"),
        format!("[Service]\nEnvironment=SUMMONR_HOME={}\nExecStart={}/summonr core\n", other.display(), bin.display()),
    )
    .unwrap();
    let out = home
        .cmd()
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .args(["self-install", "--dev", "--bin-dir", bin.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    let code = out.status.code().unwrap();
    let body: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(code == 0 || code == 12, "link-only pass must not fail with exit 5 on unreadable unit DB: {body}");
    assert_eq!(body["data"]["canonical"]["current"], true, "{body}");
}

#[test]
fn recovery_marker_blocks_readonly_db_opens_and_client_start_locks() {
    let home = CliHome::new("summonr-n4-marker");
    // Create a real migrated DB first, then stop (none running).
    sqlite_at_schema(&home.join("state/summonr.db"), version_json(&home)["schema"].as_i64().unwrap() as i32);
    let ritual = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/rituals/classify-message.yaml");
    let shm = home.join("state/summonr.db-shm");
    let start_lock = home.join("core.start.lock");
    let core_log = home.join("state/core.log");
    // Plant the recovery-intent marker.
    std::fs::write(home.join(".summonr-recovery-in-progress"), r#"{"phase":"switching"}"#).unwrap();

    // 1. inscribe --check-all must refuse and not create/touch summonr.db-shm.
    let (code, body) = home.run_json(&["inscribe", "--check-all"]);
    assert_ne!(code, 0, "inscribe --check-all must refuse while marker exists: {body}");
    assert!(body["error"]["message"].as_str().unwrap_or("").contains("recovery is in progress"), "{body}");
    assert!(!shm.exists(), "inscribe --check-all must not create summonr.db-shm while marker exists");

    // 2. compile / validate must refuse while marker exists when DB is present.
    let (code, body) = home.run_json(&["compile", ritual.to_str().unwrap()]);
    assert_ne!(code, 0, "compile must refuse while marker exists: {body}");
    assert!(body["error"]["message"].as_str().unwrap_or("").contains("recovery is in progress"), "{body}");

    // 3. client command (list) must refuse BEFORE creating core.start.lock or core.log.
    let (code, body) = home.run_json(&["list"]);
    assert_ne!(code, 0, "list must refuse while marker exists: {body}");
    assert!(body["error"]["message"].as_str().unwrap_or("").contains("recovery is in progress"), "{body}");
    assert!(!start_lock.exists(), "client command must not create core.start.lock while marker exists");
    assert!(!core_log.exists(), "client command must not create core.log while marker exists");
}

#[test]
fn generation_layout_resolves_current_state_and_keeps_backups_and_lock_outside() {
    let home = CliHome::new("summonr-gen-layout");
    let cur_state = home.join("current/state");
    let cur_cfg = home.join("current/config");
    std::fs::create_dir_all(&cur_state).unwrap();
    std::fs::create_dir_all(&cur_cfg).unwrap();
    sqlite_at_schema(&cur_state.join("summonr.db"), i32::MAX);
    // Core migrate resolves current/state/summonr.db and puts core.lock outside current/.
    let (code, body) = home.run_json(&["core", "migrate"]);
    assert_eq!(code, 5, "{body}");
    assert!(home.join("core.lock").exists(), "core.lock must live outside current/");
    assert!(!cur_state.join("core.lock").exists(), "core.lock must not be created inside current/state/");
    // Marker in home root blocks migrate in generation layout too.
    std::fs::write(home.join(".summonr-recovery-in-progress"), r#"{"phase":"switching"}"#).unwrap();
    let (code, body) = home.run_json(&["core", "migrate"]);
    assert_ne!(code, 0, "{body}");
    assert!(body["error"]["message"].as_str().unwrap_or("").contains("recovery is in progress"), "{body}");
}

#[test]
fn ambiguous_or_mid_transition_home_is_refused_without_creating_db_or_key() {
    // 1. Mid-transition marker refuses without creating DB or key.
    let home1 = CliHome::new("summonr-r5-marker");
    std::fs::write(home1.join(".summonr-layout-transition"), r#"{"phase":"building"}"#).unwrap();
    let (code, body) = home1.run_json(&["list"]);
    assert_ne!(code, 0, "{body}");
    assert!(body["error"]["message"].as_str().unwrap_or("").contains("layout transition"), "{body}");
    assert!(!home1.join("state/summonr.db").exists());
    assert!(!home1.join("config/core.key").exists());

    // 2. Mixed home (both current/ and flat state/) refuses without guessing.
    let home2 = CliHome::new("summonr-r5-mixed");
    std::fs::create_dir_all(home2.join("current/state")).unwrap();
    std::fs::create_dir_all(home2.join("state")).unwrap();
    let (code, body) = home2.run_json(&["list"]);
    assert_ne!(code, 0, "{body}");
    assert!(body["error"]["message"].as_str().unwrap_or("").contains("ambiguous home"), "{body}");
    assert!(!home2.join("current/state/summonr.db").exists());

    // 3. Half-migrated home (empty current/ without current/state) refuses without creating DB.
    let home3 = CliHome::new("summonr-r5-half");
    std::fs::create_dir_all(home3.join("current")).unwrap();
    let (code, body) = home3.run_json(&["list"]);
    assert_ne!(code, 0, "{body}");
    assert!(body["error"]["message"].as_str().unwrap_or("").contains("half-migrated home"), "{body}");
    assert!(!home3.join("current/state/summonr.db").exists());

    // 4. M3: current/state without current/config refuses without minting core.key.
    let home4 = CliHome::new("summonr-r6-m3-state-only");
    std::fs::create_dir_all(home4.join("current/state")).unwrap();
    sqlite_at_schema(&home4.join("current/state/summonr.db"), 20);
    let (code, body) = home4.run_json(&["identity"]);
    assert_ne!(code, 0, "{body}");
    assert!(body["error"]["message"].as_str().unwrap_or("").contains("half-migrated home"), "{body}");
    assert!(!home4.join("current/config/core.key").exists(), "must not mint core.key on half-migrated home");

    // 5. M3 reverse: current/config without current/state refuses without creating DB.
    let home5 = CliHome::new("summonr-r6-m3-config-only");
    std::fs::create_dir_all(home5.join("current/config")).unwrap();
    let (code, body) = home5.run_json(&["identity"]);
    assert_ne!(code, 0, "{body}");
    assert!(body["error"]["message"].as_str().unwrap_or("").contains("half-migrated home"), "{body}");
    assert!(!home5.join("current/state/summonr.db").exists());
}
