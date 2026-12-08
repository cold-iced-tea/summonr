//! Petitions bind to the version of the resource a person reviewed.
use super::test_home::Home;
use super::*;

/// Hold the fixture receipt's move and return (home, mail root, petition id).
fn held() -> (Home, crate::store::test_support::TempDir, String) {
    let (h, root) = Home::triage();
    h.run(json!({"target":"inbox-triage","model":"mock/keyword","args":{"count":1,"apply":true,"hold":true}}));
    let list = h.call("petitions", json!({"status":"pending"})).unwrap();
    let id = list[0]["id"].as_str().unwrap().to_string();
    (h, root, id)
}

fn permit(h: &Home, id: &str) -> Value {
    h.call("petition_decide", json!({"permit": true, "ids": [id]})).unwrap()
}

#[test]
fn petition_records_a_digest() {
    let (h, _mail, _) = held();
    let list = h.call("petitions", json!({"status":"pending"})).unwrap();
    assert_eq!(list[0]["digest"].as_str().map(str::len), Some(64), "{list}");
}

#[test]
fn permit_succeeds_when_unchanged() {
    let (h, root, id) = held();
    let mail = root.join("mail");
    let out = permit(&h, &id);
    assert_eq!(out["decided"][0]["status"], "applied", "{out}");
    assert!(mail.join("Receipts/001.eml").exists());
}

#[test]
fn permit_refuses_changed_message() {
    let (h, root, id) = held();
    let mail = root.join("mail");
    std::fs::write(mail.join("Inbox/001.eml"), "From: someone-else@example.com\n\nchanged").unwrap();
    let out = permit(&h, &id);
    assert_eq!(out["decided"][0]["status"], "stale", "{out}");
    assert!(out["decided"][0]["result"]["recorded"].is_string(), "{out}");
    assert!(mail.join("Inbox/001.eml").exists(), "a stale petition must not act");
}

#[test]
fn permit_refuses_message_moved_by_hand() {
    let (h, root, id) = held();
    let mail = root.join("mail");
    std::fs::create_dir_all(mail.join("Elsewhere")).unwrap();
    std::fs::rename(mail.join("Inbox/001.eml"), mail.join("Elsewhere/001.eml")).unwrap();
    let out = permit(&h, &id);
    assert_eq!(out["decided"][0]["status"], "stale", "{out}");
    assert!(mail.join("Elsewhere/001.eml").exists());
}

#[test]
fn permit_refuses_missing_message() {
    let (h, root, id) = held();
    let mail = root.join("mail");
    std::fs::remove_file(mail.join("Inbox/001.eml")).unwrap();
    let out = permit(&h, &id);
    assert_eq!(out["decided"][0]["status"], "stale", "{out}");
    assert!(out["decided"][0]["result"]["now"].is_null(), "{out}");
}

#[test]
fn legacy_petition_requires_unbound_flag() {
    let (h, mail, id) = held();
    h.core
        .db
        .lock()
        .unwrap()
        .execute("UPDATE petitions SET digest = NULL", [])
        .unwrap();
    let denied = h.call("petition_decide", json!({"permit":true,"ids":[id]})).unwrap_err();
    assert_eq!(denied.exit, 5);
    assert!(denied.message.contains("--unbound"), "{denied:?}");
    assert!(mail.join("mail/Inbox/001.eml").exists());
    assert_eq!(h.call("petitions", json!({})).unwrap()[0]["unbound"], true);
    let out = h.call("petition_decide", json!({"permit":true,"ids":[id],"unbound":true})).unwrap();
    assert_eq!(out["decided"][0]["status"], "applied", "{out}");
    assert!(out["decided"][0]["warning"].as_str().unwrap().contains("not bound"), "{out}");
}

fn held_tool(operation: &str, args: Value) -> Value {
    let (reagent, action) = operation.split_once('.').unwrap();
    json!({
        "ritual":"held-tool", "reagents":{(reagent):{"select":[action]}},
        "requires":[{"reagent":reagent,"action":action}],
        "steps":[{"id":"write","operation":operation,"hold":true,"arguments":args}]
    })
}

fn file_tool(home: &Home, def: Value) -> Value {
    let operation = def["steps"][0]["operation"].as_str().unwrap();
    let (reagent, action) = operation.split_once('.').unwrap();
    let grant = json!({"ritual":"held-tool","scopes":[{"reagent":reagent,"select":[action]}]});
    home.inscribe_def(def, false);
    home.call("grant", grant).unwrap();
    let run = home.run(json!({"target":"held-tool"}));
    assert_eq!(run["outcome"], "returned", "{run}");
    home.call("petitions", json!({})).unwrap()[0].clone()
}

fn staged_git_commit() -> (Home, crate::git_fixture::Fixture, Value) {
    let f = crate::git_fixture::fixture();
    crate::git_fixture::sh(&f.main(), &["config", "commit.gpgsign", "false"]);
    std::fs::write(f.feature().join("reviewed.txt"), "reviewed bytes").unwrap();
    crate::git_fixture::sh(&f.feature(), &["add", "reviewed.txt"]);
    let h = Home::new(&format!("repos:\n  demo: {{path: '{}', trunk: master, remote: origin}}\n", f.main().display()));
    let held = file_tool(&h, held_tool("git.commit", json!({
        "repo":"demo","branch":"feature","message":"Reviewed",
    })));
    (h, f, held)
}

#[test]
fn held_git_commit_refuses_a_changed_head_with_the_same_index() {
    use crate::git_fixture::sh;
    let (h, f, petition) = staged_git_commit();
    let wt = f.feature();
    let head = sh(&wt, &["rev-parse", "HEAD"]);
    let tree = sh(&wt, &["write-tree"]);
    let binding: Value = serde_json::from_str(petition["digest"].as_str().unwrap()).unwrap();
    assert_eq!(binding, json!({"head":head,"tree":tree}));
    let current = sh(&wt, &["commit-tree", &format!("{head}^{{tree}}"), "-p", &head, "-m", "unrelated"]);
    sh(&wt, &["update-ref", "refs/heads/feature", &current, &head]);
    assert_eq!(sh(&wt, &["write-tree"]), tree);
    let decided = permit(&h, petition["id"].as_str().unwrap());
    assert_eq!(decided["decided"][0]["status"], "stale", "{decided}");
    assert_eq!(sh(&wt, &["rev-parse", "HEAD"]), current);
}

#[test]
fn held_git_commit_refuses_a_changed_index_with_the_same_head() {
    use crate::git_fixture::sh;
    let (h, f, petition) = staged_git_commit();
    let wt = f.feature();
    let head = sh(&wt, &["rev-parse", "HEAD"]);
    std::fs::write(wt.join("reviewed.txt"), "different bytes").unwrap();
    sh(&wt, &["add", "reviewed.txt"]);
    let tree = sh(&wt, &["write-tree"]);
    let decided = permit(&h, petition["id"].as_str().unwrap());
    assert_eq!(decided["decided"][0]["status"], "stale", "{decided}");
    assert_eq!(sh(&wt, &["rev-parse", "HEAD"]), head);
    assert_eq!(sh(&wt, &["write-tree"]), tree);
}

#[test]
fn held_git_commit_applies_the_reviewed_tree_without_unstaged_changes() {
    use crate::git_fixture::sh;
    let (h, f, petition) = staged_git_commit();
    let wt = f.feature();
    let head = sh(&wt, &["rev-parse", "HEAD"]);
    let tree = sh(&wt, &["write-tree"]);
    std::fs::write(wt.join("reviewed.txt"), "edited after staging").unwrap();
    std::fs::write(wt.join("untracked.txt"), "not reviewed").unwrap();
    let decided = permit(&h, petition["id"].as_str().unwrap());
    assert_eq!(decided["decided"][0]["status"], "applied", "{decided}");
    assert_eq!(sh(&wt, &["rev-parse", "HEAD^"]), head);
    assert_eq!(sh(&wt, &["rev-parse", "HEAD^{tree}"]), tree);
    assert_eq!(sh(&wt, &["show", "HEAD:reviewed.txt"]), "reviewed bytes");
    assert_eq!(std::fs::read_to_string(wt.join("reviewed.txt")).unwrap(), "edited after staging");
    assert!(sh(&wt, &["ls-tree", "HEAD", "untracked.txt"]).is_empty());
}

#[test]
fn held_git_commit_does_not_bypass_commit_hooks() {
    use crate::git_fixture::sh;
    let (h, f, petition) = staged_git_commit();
    let hooks = f.root.join("hooks");
    std::fs::create_dir(&hooks).unwrap();
    let hook = hooks.join("pre-commit");
    crate::util::write_executable_mode(&hook, "#!/bin/sh\nexit 1\n", "0700");
    sh(&f.main(), &["config", "core.hooksPath", hooks.to_str().unwrap()]);
    let head = sh(&f.feature(), &["rev-parse", "HEAD"]);
    let decided = permit(&h, petition["id"].as_str().unwrap());
    let decision = &decided["decided"][0];
    assert_eq!(decision["status"], "failed", "{decision}");
    assert!(decision["result"]["error"].as_str().unwrap().contains("pre-commit"));
    assert_eq!(sh(&f.feature(), &["rev-parse", "HEAD"]), head);
}

#[test]
fn held_git_commit_checks_staged_paths_even_if_the_file_was_removed_locally() {
    use crate::git_fixture::sh;
    let f = crate::git_fixture::fixture();
    let wt = f.feature();
    let h = Home::new(&format!("repos:\n  demo: {{path: '{}', trunk: master, remote: origin}}\n", f.main().display()));
    std::fs::write(wt.join(".env"), "fixture").unwrap();
    sh(&wt, &["add", "-f", ".env"]);
    let held = file_tool(&h, held_tool("git.commit", json!({
        "repo":"demo","branch":"feature","message":"Reviewed",
    })));
    std::fs::remove_file(wt.join(".env")).unwrap();
    let head = sh(&wt, &["rev-parse", "HEAD"]);
    let decided = permit(&h, held["id"].as_str().unwrap());
    let decision = &decided["decided"][0];
    assert_eq!(decision["status"], "failed", "{decision}");
    assert!(decision["result"]["error"].as_str().unwrap().contains("looks like a secret"));
    assert_eq!(sh(&wt, &["rev-parse", "HEAD"]), head);
}

#[test]
fn held_git_push_binds_head_sha() {
    let f = crate::git_fixture::fixture();
    use crate::git_fixture::{commit, sh};
    let previous = sh(&f.feature(), &["rev-parse", "HEAD"]);
    sh(&f.main(), &["push", "-q", "origin", "feature"]);
    let h = Home::new(&format!("repos:\n  demo: {{path: '{}', trunk: master, remote: origin}}\n", f.main().display()));
    let petition = file_tool(&h, held_tool("git.push", json!({"repo":"demo","branch":"feature"})));
    assert_eq!(petition["digest"], previous);
    commit(&f.feature(), "changed.txt", "later");
    let out = permit(&h, petition["id"].as_str().unwrap());
    assert_eq!(out["decided"][0]["status"], "stale", "{out}");
    assert_eq!(sh(&f.origin(), &["rev-parse", "refs/heads/feature"]), previous);
}

#[test]
fn held_git_push_does_not_follow_annotated_tags() {
    let f = crate::git_fixture::fixture();
    use crate::git_fixture::sh;
    sh(&f.main(), &["config", "push.followTags", "true"]);
    sh(&f.feature(), &["tag", "-a", "unreviewed", "-m", "fixture tag"]);
    let reviewed = sh(&f.feature(), &["rev-parse", "HEAD"]);
    let h = Home::new(&format!("repos:\n  demo: {{path: '{}', trunk: master, remote: origin}}\n", f.main().display()));
    let petition = file_tool(&h, held_tool("git.push", json!({"repo":"demo","branch":"feature"})));
    assert_eq!(permit(&h, petition["id"].as_str().unwrap())["decided"][0]["status"], "applied");
    assert_eq!(sh(&f.origin(), &["rev-parse", "refs/heads/feature"]), reviewed);
    assert!(sh(&f.origin(), &["for-each-ref", "--format=%(refname)", "refs/tags"]).is_empty());
}

#[test]
fn held_git_merge_binds_head_sha() {
    let f = crate::git_fixture::fixture();
    use crate::git_fixture::{commit, sh};
    let trunk = sh(&f.main(), &["rev-parse", "HEAD"]);
    let previous = sh(&f.feature(), &["rev-parse", "HEAD"]);
    let h = Home::new(&format!("repos:\n  demo: {{path: '{}', trunk: master, remote: origin}}\n", f.main().display()));
    let petition = file_tool(&h, held_tool("git.merge_ff", json!({"repo":"demo","branch":"feature"})));
    assert_eq!(petition["digest"], json!({"trunk": trunk, "source": previous}).to_string());
    commit(&f.feature(), "changed.txt", "later");
    assert_eq!(permit(&h, petition["id"].as_str().unwrap())["decided"][0]["status"], "stale");
    assert_eq!(sh(&f.main(), &["rev-parse", "HEAD"]), trunk);
}

/// A fixture whose feature branch is two commits ahead of the trunk's root:
/// returns the home, the fixture, and the root, middle and tip commits.
fn ff_range_home() -> (Home, crate::git_fixture::Fixture, String, String, String) {
    let f = crate::git_fixture::fixture();
    use crate::git_fixture::{commit, sh};
    let root = sh(&f.main(), &["rev-parse", "HEAD"]);
    let middle = sh(&f.feature(), &["rev-parse", "HEAD"]);
    commit(&f.feature(), "c.txt", "three");
    let tip = sh(&f.feature(), &["rev-parse", "HEAD"]);
    let h = Home::new(&format!("repos:\n  demo: {{path: '{}', trunk: master, remote: origin}}\n", f.main().display()));
    (h, f, root, middle, tip)
}

#[test]
fn held_git_merge_refuses_a_rewound_trunk() {
    let (h, f, root, middle, _) = ff_range_home();
    use crate::git_fixture::sh;
    sh(&f.main(), &["merge", "-q", "--ff-only", &middle]);
    let petition = file_tool(&h, held_tool("git.merge_ff", json!({"repo":"demo","branch":"feature"})));
    // Rewound: the fast-forward would now also carry `middle`, unreviewed.
    sh(&f.main(), &["reset", "-q", "--hard", &root]);
    let out = permit(&h, petition["id"].as_str().unwrap());
    assert_eq!(out["decided"][0]["status"], "stale", "{out}");
    assert_eq!(sh(&f.main(), &["rev-parse", "HEAD"]), root);
}

#[test]
fn held_git_merge_refuses_an_advanced_trunk() {
    let (h, f, root, middle, _) = ff_range_home();
    use crate::git_fixture::{commit, sh};
    let petition = file_tool(&h, held_tool("git.merge_ff", json!({"repo":"demo","branch":"feature"})));
    // Still a fast-forward, but over a different range than was reviewed.
    sh(&f.main(), &["merge", "-q", "--ff-only", &middle]);
    let out = permit(&h, petition["id"].as_str().unwrap());
    assert_eq!(out["decided"][0]["status"], "stale", "{out}");
    assert_eq!(sh(&f.main(), &["rev-parse", "HEAD"]), middle);
    // No longer a fast-forward at all.
    sh(&f.main(), &["reset", "-q", "--hard", &root]);
    h.run(json!({"target":"held-tool"}));
    let again = h.call("petitions", json!({"status":"pending"})).unwrap();
    commit(&f.main(), "d.txt", "elsewhere");
    let moved = sh(&f.main(), &["rev-parse", "HEAD"]);
    let out = permit(&h, again[0]["id"].as_str().unwrap());
    assert_eq!(out["decided"][0]["status"], "stale", "{out}");
    assert_eq!(sh(&f.main(), &["rev-parse", "HEAD"]), moved);
}

#[test]
fn held_git_merge_applies_the_reviewed_range() {
    let (h, f, _, _, tip) = ff_range_home();
    use crate::git_fixture::sh;
    let petition = file_tool(&h, held_tool("git.merge_ff", json!({"repo":"demo","branch":"feature"})));
    let out = permit(&h, petition["id"].as_str().unwrap());
    assert_eq!(out["decided"][0]["status"], "applied", "{out}");
    assert_eq!(sh(&f.main(), &["rev-parse", "HEAD"]), tip);
}

#[test]
fn held_git_merge_with_a_source_only_binding_fails_closed() {
    let (h, f, root, _, tip) = ff_range_home();
    use crate::git_fixture::sh;
    let petition = file_tool(&h, held_tool("git.merge_ff", json!({"repo":"demo","branch":"feature"})));
    let id = petition["id"].as_str().unwrap();
    // A petition filed before range binding recorded only the source SHA.
    h.core.db.lock().unwrap()
        .execute("UPDATE petitions SET digest = ?1 WHERE id = ?2", [tip.as_str(), id])
        .unwrap();
    let out = permit(&h, id);
    assert_eq!(out["decided"][0]["status"], "stale", "{out}");
    assert_eq!(sh(&f.main(), &["rev-parse", "HEAD"]), root);
}

fn gh_merge_home() -> (Home, crate::git_fixture::Fixture) {
    let f = crate::git_fixture::fixture();
    let gh = f.root.join("gh-stub");
    std::fs::write(f.main().join("pr-head"), "a".repeat(40)).unwrap();
    std::fs::write(f.main().join("pr-base"), "main").unwrap();
    std::fs::write(f.main().join("pr-base-sha"), "c".repeat(40)).unwrap();
    crate::util::write_executable_mode(&gh, r#"#!/bin/sh
case "$1 $2" in
  'pr view') printf '{"number":7,"state":"OPEN","isCrossRepository":false,"url":"https://github.com/example/repo/pull/7","headRefOid":"%s","baseRefName":"%s","baseRefOid":"%s"}\n' "$(cat pr-head)" "$(cat pr-base)" "$(cat pr-base-sha)" ;;
  'pr merge') printf '%s\n' "$@" > merged ;;
  *) exit 2 ;;
esac
"#, "0700");
    let h = Home::new(&format!("gh: '{}'\nrepos:\n  demo: {{path: '{}', trunk: master, remote: origin}}\n", gh.display(), f.main().display()));
    (h, f)
}

fn gh_merge_ritual() -> Value {
    held_tool("gh.pr_merge", json!({"repo":"demo","number":7}))
}

#[test]
fn held_gh_merge_binds_pr_head() {
    let (h, f) = gh_merge_home();
    let head = f.main().join("pr-head");
    let invoked = f.main().join("merged");
    let sha = "a".repeat(40);
    let petition = file_tool(&h, gh_merge_ritual());
    assert!(petition["digest"].as_str().unwrap().contains(&sha), "{petition}");
    std::fs::write(&head, "b".repeat(40)).unwrap();
    assert_eq!(permit(&h, petition["id"].as_str().unwrap())["decided"][0]["status"], "stale");
    assert!(!invoked.exists());
    std::fs::write(&head, &sha).unwrap();
    h.run(json!({"target":"held-tool"}));
    let same = h.call("petitions", json!({})).unwrap();
    assert_eq!(permit(&h, same[0]["id"].as_str().unwrap())["decided"][0]["status"], "applied");
    let args = std::fs::read_to_string(invoked).unwrap();
    assert!(args.contains(&format!("--match-head-commit\n{sha}")), "{args}");
}

#[test]
fn held_gh_merge_refuses_retargeted_base_even_at_same_sha() {
    let (h, f) = gh_merge_home();
    let petition = file_tool(&h, gh_merge_ritual());
    std::fs::write(f.main().join("pr-base"), "release").unwrap();
    let result = permit(&h, petition["id"].as_str().unwrap());
    assert_eq!(result["decided"][0]["status"], "stale", "{result}");
    assert_ne!(result["decided"][0]["result"]["recorded"], result["decided"][0]["result"]["now"]);
    assert!(!f.main().join("merged").exists());
}

#[test]
fn held_gh_merge_refuses_advanced_base_sha() {
    let (h, f) = gh_merge_home();
    let petition = file_tool(&h, gh_merge_ritual());
    std::fs::write(f.main().join("pr-base-sha"), "d".repeat(40)).unwrap();
    let result = permit(&h, petition["id"].as_str().unwrap());
    assert_eq!(result["decided"][0]["status"], "stale", "{result}");
    assert!(!f.main().join("merged").exists());
}

fn unbound_cmd_home() -> Home {
    Home::new("commands:\n  poke: {program: /bin/true, cwd: /tmp, effect: write}\n")
}

#[test]
fn unbound_hold_refused_at_compile() {
    let h = unbound_cmd_home();
    let err = h.call("compile", json!({
        "definition":held_tool("cmd.write", json!({"command":"poke"}))
    })).unwrap_err();
    assert!(err.message.contains("unbound: true"), "{err:?}");
    assert!(err.message.contains("write"), "{err:?}");
}

#[test]
fn unbound_true_allowed_and_shown_in_petition() {
    let h = unbound_cmd_home();
    let mut def = held_tool("cmd.write", json!({"command":"poke"}));
    def["steps"][0]["unbound"] = json!(true);
    let petition = file_tool(&h, def);
    assert_eq!(petition["unbound"], true);
    assert_eq!(petition["digest"], Value::Null);
    let preview = h.call("rehearse", json!({"target":"held-tool"})).unwrap();
    assert_eq!(preview["effects"][0]["unbound"], true, "{preview}");
    assert_eq!(permit(&h, petition["id"].as_str().unwrap())["decided"][0]["status"], "applied");
}

#[test]
fn permit_authorizes_before_probing_and_probes_once() {
    for revoke in [false, true] {
        let (h, dir) = cmd_home("sh", r#"["-c","echo probe >> probes; cat state.txt"]"#, "{}");
        h.run(json!({"target":"poke"}));
        let held = h.call("petitions", json!({})).unwrap();
        if revoke {
            h.call("revoke", json!({"ritual":"poke","scopes":[{"reagent":"cmd","select":["write"]}]})).unwrap();
        }
        let out = permit(&h, held[0]["id"].as_str().unwrap());
        assert_eq!(out["decided"][0]["status"], if revoke { "failed" } else { "applied" }, "{out}");
        let probes = std::fs::read_to_string(dir.join("probes")).unwrap();
        assert_eq!(probes.lines().count(), if revoke { 1 } else { 2 });
    }
}

/// A home whose `write-state` command is held, with `read-state` (or the
/// given program) as its digest command, and a ritual `poke` granted it.
fn cmd_home(digest_program: &str, digest_args: &str, mana: &str) -> (Home, crate::store::test_support::TempDir) {
    let dir = crate::store::test_support::TempDir::new("summonr-held-cmd");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("state.txt"), "old").unwrap();
    let d = dir.display();
    let h = Home::new(&format!(
        "commands:\n  read-state: {{program: {digest_program}, args: {digest_args}, cwd: \"{d}\", effect: read}}\n  \
         write-state: {{program: sh, args: [\"-c\", \"echo new > state.txt\"], cwd: \"{d}\", effect: write, digest_command: read-state}}\n"
    ));
    h.inscribe_def(
        json!({"ritual": "poke", "reagents": {"cmd": {"select": ["write"]}}, "requires": [{"reagent": "cmd", "action": "write", "on": {"command": "write-state"}}], "mana": serde_yaml::from_str::<Value>(mana).unwrap(),
               "steps": [{"id": "w", "operation": "cmd.write", "hold": true,
                          "arguments": {"command": "write-state", "params": {}}}],
               "return": {"v": "${steps.w.output}"}}),
        false,
    );
    h.call("grant", json!({"ritual": "poke", "scopes": [{"reagent": "cmd", "select": ["write"]}],
                           "on": {"command": "write-state"}})).unwrap();
    (h, dir)
}

#[test]
fn a_held_write_on_an_ungranted_target_is_refused_before_any_probe() {
    let dir = crate::store::test_support::TempDir::new("summonr-held-file");
    std::fs::create_dir_all(dir.join("granted")).unwrap();
    std::fs::create_dir_all(dir.join("other")).unwrap();
    let h = Home::new("");
    h.inscribe_def(
        json!({"ritual": "w", "reagents": {"file": {"select": ["write_text"]}},
               "requires": [{"reagent": "file", "action": "write_text", "on": {"root": dir.join("granted").to_str().unwrap()}}],
               "steps": [{"id": "w", "operation": "file.write_text", "hold": true,
                          "arguments": {"root": dir.join("other").to_str().unwrap(), "path": "x.txt", "text": "hi"}}],
               "return": {"v": "${steps.w.output}"}}),
        false,
    );
    h.call("grant", json!({"ritual": "w", "scopes": [{"reagent": "file", "select": ["write_text"]}],
                           "on": {"root": dir.join("granted").to_str().unwrap()}})).unwrap();
    let out = h.run(json!({"target": "w"}));
    assert_ne!(out["outcome"], "returned", "{out}");
    assert_eq!(h.petitions(), 0, "no petition for a write no grant covers");
}

#[test]
fn a_held_write_whose_target_cannot_be_digested_is_not_held() {
    let (h, _dir) = cmd_home("\"false\"", "[]", "{}");
    let out = h.run(json!({"target": "poke"}));
    assert_ne!(out["outcome"], "returned", "{out}");
    assert_eq!(h.petitions(), 0, "an unbound petition would let approval write whatever is there now");
}

#[test]
fn a_digest_command_keeps_to_the_run_time_limit() {
    let (h, _dir) = cmd_home("sleep", "[\"5\"]", "{time: 1s}");
    let started = std::time::Instant::now();
    let out = h.run(json!({"target": "poke"}));
    assert!(started.elapsed() < std::time::Duration::from_secs(4), "{out}");
    assert_ne!(out["outcome"], "returned", "{out}");
    assert_eq!(h.petitions(), 0);
}

#[test]
fn a_held_write_on_a_large_file_is_bound_to_its_digest() {
    let dir = crate::store::test_support::TempDir::new("summonr-held-big");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("big.txt"), vec![b'a'; 1_100_000]).unwrap();
    let h = Home::new("");
    h.inscribe_def(
        json!({"ritual": "w", "reagents": {"file": {"select": ["write_text"]}},
               "requires": [{"reagent": "file", "action": "write_text", "on": {"root": dir.to_str().unwrap()}}],
               "steps": [{"id": "w", "operation": "file.write_text", "hold": true,
                          "arguments": {"root": dir.to_str().unwrap(), "path": "big.txt", "text": "replaced"}}],
               "return": {"v": "${steps.w.output}"}}),
        false,
    );
    h.call("grant", json!({"ritual": "w", "scopes": [{"reagent": "file", "select": ["write_text"]}],
                           "on": {"root": dir.to_str().unwrap()}})).unwrap();
    h.run(json!({"target": "w"}));
    let list = h.call("petitions", json!({"status": "pending"})).unwrap();
    assert!(list[0]["digest"].as_str().is_some_and(|d| d.starts_with("sha256:")), "{list}");
    std::fs::write(dir.join("big.txt"), "changed by hand").unwrap();
    let out = permit(&h, list[0]["id"].as_str().unwrap());
    assert_eq!(out["decided"][0]["status"], "stale", "{out}");
    assert_eq!(std::fs::read_to_string(dir.join("big.txt")).unwrap(), "changed by hand");
}

/// The redact-document shape: one held write. Permitting the ritual's
/// authority petition grants a scope and writes nothing; permitting one held
/// write performs that write only.
#[test]
fn a_permitted_grant_writes_nothing_and_one_permitted_write_leaves_the_other_pending() {
    let h = Home::new("");
    let out = h.root.join("out");
    std::fs::create_dir_all(&out).unwrap();
    let root = out.to_str().unwrap();
    h.inscribe_def(
        json!({"ritual": "redact", "inputs": {"path": {"type": "string"}},
               "reagents": {"file": {"select": ["write_text"]}},
               "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
               "steps": [{"id": "write_out", "operation": "file.write_text", "hold": true,
                          "arguments": {"root": root, "path": "${inputs.path}", "text": "[REDACTED]"}}],
               "return": {"v": "${steps.write_out.output}"}}),
        false,
    );
    let asked = h.call("petition_request", json!({"ritual": "redact"})).unwrap();
    let grant_id = asked["petitions"][0].as_str().unwrap().to_string();
    assert_eq!(asked["petitions"].as_array().unwrap().len(), 1, "{asked}");
    let granted = permit(&h, &grant_id);
    assert_eq!(granted["decided"][0]["operation"], "authority.grant", "{granted}");
    assert_eq!(granted["decided"][0]["status"], "applied", "{granted}");
    assert_eq!(std::fs::read_dir(&out).unwrap().count(), 0, "a permitted grant writes no file");

    let runs: Vec<String> = ["a.txt", "b.txt"]
        .iter()
        .map(|path| h.run(json!({"target": "redact", "args": {"path": path}}))["id"].as_str().unwrap().to_string())
        .collect();
    let pending = h.call("petitions", json!({"status": "pending"})).unwrap();
    let held = |path: &str| {
        let p = pending.as_array().unwrap().iter().find(|p| p["arguments"]["path"] == path).unwrap_or_else(|| panic!("{path}: {pending}"));
        (p["id"].as_str().unwrap().to_string(), p["summon"].as_str().unwrap().to_string())
    };
    let ((a, a_run), (b, b_run)) = (held("a.txt"), held("b.txt"));
    assert_eq!((a_run, b_run), (runs[0].clone(), runs[1].clone()), "each held write belongs to its own run");

    let decided = permit(&h, &a);
    assert_eq!(decided["decided"].as_array().unwrap().len(), 1, "{decided}");
    assert_eq!((decided["decided"][0]["id"].as_str(), decided["decided"][0]["status"].as_str()), (Some(a.as_str()), Some("applied")));
    assert_eq!(std::fs::read_to_string(out.join("a.txt")).unwrap(), "[REDACTED]");
    assert!(!out.join("b.txt").exists(), "permitting a.txt does not write b.txt");
    let still = h.call("petitions", json!({"status": "pending"})).unwrap();
    assert_eq!(still.as_array().unwrap().iter().map(|p| p["id"].as_str().unwrap()).collect::<Vec<_>>(), [b.as_str()]);
}

#[test]
fn petition_decision_records_approver_in_row_epitaph_and_audit_log() {
    let h = Home::new("");
    let out = h.root.join("out");
    std::fs::create_dir_all(&out).unwrap();
    let root = out.to_str().unwrap();
    h.inscribe_def(
        json!({"ritual": "w", "inputs": {"path": {"type": "string"}},
               "reagents": {"file": {"select": ["write_text"]}},
               "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
               "steps": [{"id": "w", "operation": "file.write_text", "hold": true,
                          "arguments": {"root": root, "path": "${inputs.path}", "text": "ok"}}],
               "return": {"v": "${steps.w.output}"}}),
        false,
    );
    h.call("grant", json!({"ritual": "w", "scopes": [{"reagent": "file", "select": ["write_text"]}], "on": {"root": root}})).unwrap();
    h.run(json!({"target": "w", "args": {"path": "one.txt"}}));
    h.run(json!({"target": "w", "args": {"path": "two.txt"}}));
    let pending = h.call("petitions", json!({"status": "pending"})).unwrap();
    let p1 = pending[0]["id"].as_str().unwrap().to_string();
    let p2 = pending[1]["id"].as_str().unwrap().to_string();

    // 1. Unsigned decision -> recorded as "owner"
    let d1 = permit(&h, &p1);
    assert_eq!(d1["decided"][0]["decided_by"], "owner", "{d1}");

    // 2. Signed operator decision -> recorded as caller identity
    {
        let _guard = crate::core::audit::ActorGuard::enter("operator:alice(approver)".into());
        let d2 = h.call("petition_decide", json!({"permit": false, "ids": [p2]})).unwrap();
        assert_eq!(d2["decided"][0]["decided_by"], "operator:alice(approver)", "{d2}");
    }

    let db = h.core.db.lock().unwrap();
    for (pid, expected) in [(&p1, "owner"), (&p2, "operator:alice(approver)")] {
        let row_by: Option<String> = db
            .query_row("SELECT decided_by FROM petitions WHERE id=?1", [pid], |r| r.get(0))
            .unwrap();
        assert_eq!(row_by.as_deref(), Some(expected), "petitions.decided_by for {pid}");

        let body_str: String = db
            .query_row("SELECT body FROM epitaphs WHERE run=?1", [format!("petition:{pid}")], |r| r.get(0))
            .unwrap();
        let body: serde_json::Value = serde_json::from_str(&body_str).unwrap();
        assert_eq!(body["decided_by"].as_str(), Some(expected), "epitaph body for {pid}: {body}");

        let (audit_actor, detail_str): (String, String) = db
            .query_row(
                "SELECT actor, detail FROM audit_log WHERE action='petition.decide' AND target=?1",
                [pid],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        let detail: serde_json::Value = serde_json::from_str(&detail_str).unwrap();
        assert_eq!(audit_actor, expected, "audit_log.actor for {pid}");
        assert_eq!(detail["decided_by"].as_str(), Some(expected), "audit_log.detail for {pid}");
    }
}

#[test]
fn permit_all_requires_snapshot_and_refuses_newer_petitions() {
    let h = Home::new("");
    let dir = h.root.join("snap-files");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();
    h.inscribe_def(
        json!({"language_version": 1, "ritual": "w", "inputs": {"path": {"type": "string"}},
               "reagents": {"file": {"select": ["write_text"]}},
               "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
               "mana": {"requests": 0, "time": "1m"},
               "steps": [{"id": "w", "operation": "file.write_text", "hold": true,
                          "arguments": {"root": root, "path": "${inputs.path}", "text": "ok"}}],
               "return": {"v": "${steps.w.output}"}}),
        false,
    );
    h.call(
        "grant",
        json!({"ritual": "w", "scopes": [{"reagent": "file", "select": ["write_text"]}], "on": {"root": root}}),
    )
    .unwrap();

    // 1. Owner lists pending petitions and sees only p1.
    h.run(json!({"target": "w", "args": {"path": "one.txt"}}));
    let listed = h.call("petitions", json!({"status": "pending"})).unwrap();
    assert_eq!(listed.as_array().unwrap().len(), 1);
    let p1 = listed[0]["id"].as_str().unwrap().to_string();

    // Bare `permit all` without a snapshot must be refused.
    let bare = h.call("petition_decide", json!({"permit": true, "all": true})).unwrap_err();
    assert!(bare.message.contains("through"), "expected snapshot hint: {bare:?}");

    // 2. A second petition p2 is filed AFTER the owner listed p1 (PoC p4 race).
    h.run(json!({"target": "w", "args": {"path": "two.txt"}}));
    let after_race = h.call("petitions", json!({"status": "pending"})).unwrap();
    assert_eq!(after_race.as_array().unwrap().len(), 2);
    let p2 = after_race[1]["id"].as_str().unwrap().to_string();

    // Permitting all with the stale snapshot `through: p1` must be refused,
    // and p2 (and p1) must stay pending.
    let raced = h
        .call("petition_decide", json!({"permit": true, "all": true, "through": p1}))
        .unwrap_err();
    assert_eq!(raced.exit, 5, "expected conflict on newer petitions: {raced:?}");
    let still_pending = h.call("petitions", json!({"status": "pending"})).unwrap();
    let still_ids: Vec<&str> = still_pending
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|p| p["id"].as_str())
        .collect();
    assert_eq!(still_ids, vec![p1.as_str(), p2.as_str()], "neither petition should have been decided");
    assert!(!dir.join("two.txt").exists(), "p2 must not have been applied");

    // 3. After re-listing and passing the current snapshot `through: p2`, both apply.
    let ok = h
        .call("petition_decide", json!({"permit": true, "all": true, "through": p2}))
        .unwrap();
    assert_eq!(ok["decided"].as_array().unwrap().len(), 2);
    assert!(dir.join("one.txt").exists());
    assert!(dir.join("two.txt").exists());
}
