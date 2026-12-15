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
    assert_eq!(run["outcome"], "held", "{run}");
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
    let err = decision["result"]["error"].as_str().unwrap().to_ascii_lowercase();
    assert!(err.contains("pre-commit") || err.contains("core.hookspath"), "{err}");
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
    let h = Home::new(&format!("repos:\n  demo: {{path: '{}', trunk: master, remote: origin}}\n", f.main().display()));
    h.inscribe_def(held_tool("git.push", json!({"repo":"demo","branch":"feature"})), false);
    h.call("grant", json!({"ritual":"held-tool","scopes":[{"reagent":"git","select":["push"]}],"hold":"never"})).unwrap();
    // Round 9 Usability: `push.followTags` is inert because every `git push`
    // passes `--no-follow-tags` and an explicit refspec, so the push is held
    // normally and permitting it pushes the branch without pushing the tag.
    let run = h.run(json!({"target":"held-tool"}));
    assert_eq!(run["outcome"], "held", "{run}");
    let pid = run["held"][0].as_str().unwrap();
    let out = permit(&h, pid);
    assert_eq!(out["decided"][0]["status"], "applied", "{out}");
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
    let cwd = std::env::temp_dir().join("summonr-test-poke-cwd");
    let _ = std::fs::create_dir_all(&cwd);
    Home::new(&format!(
        "commands:\n  poke: {{program: /bin/true, cwd: '{}', effect: write}}\n",
        cwd.display()
    ))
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

#[test]
fn floor_holds_unheld_step() {
    let h = Home::new("");
    let dir = h.root.join("floor-unheld");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();
    h.inscribe_def(
        json!({
            "ritual": "w-unheld",
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
            "steps": [{"id": "w", "operation": "file.write_text",
                       "arguments": {"root": root, "path": "out.txt", "text": "hello"}}],
            "return": {"v": "${steps.w.output}"}
        }),
        false,
    );
    // Default write grant has hold: always.
    h.call(
        "grant",
        json!({"ritual": "w-unheld", "scopes": [{"reagent": "file", "select": ["write_text"]}], "on": {"root": root}}),
    )
    .unwrap();
    let s = h.run(json!({"target": "w-unheld"}));
    assert_eq!(s["outcome"], "held", "{s}");
    assert!(!dir.join("out.txt").exists(), "write must be held by floor");
    let pets = h.call("petitions", json!({"status": "pending"})).unwrap();
    assert_eq!(pets.as_array().unwrap().len(), 1, "{pets}");
    assert_eq!(pets[0]["held_by"], json!(["floor"]), "{pets}");
    let pid = pets[0]["id"].as_str().unwrap().to_string();
    permit(&h, &pid);
    assert_eq!(std::fs::read_to_string(dir.join("out.txt")).unwrap(), "hello");
}

#[test]
fn floor_holds_after_revision_drops_step_hold() {
    let h = Home::new("");
    let dir = h.root.join("floor-rev");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();
    h.inscribe_def(
        json!({
            "ritual": "rev-drop",
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
            "steps": [{"id": "w", "operation": "file.write_text", "hold": true,
                       "arguments": {"root": root, "path": "a.txt", "text": "v1"}}]
        }),
        false,
    );
    h.call(
        "grant",
        json!({"ritual": "rev-drop", "scopes": [{"reagent": "file", "select": ["write_text"]}], "on": {"root": root}, "hold": "always"}),
    )
    .unwrap();
    // Revision drops `hold: true` completely.
    h.inscribe_def(
        json!({
            "ritual": "rev-drop",
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
            "steps": [{"id": "w", "operation": "file.write_text",
                       "arguments": {"root": root, "path": "a.txt", "text": "v2"}}]
        }),
        true,
    );
    let preview = h.call("grant_confirm", json!({"ritual": "rev-drop"})).unwrap();
    let hash = preview["hash"].as_str().unwrap();
    h.call("grant_confirm", json!({"ritual": "rev-drop", "expected_hash": hash})).unwrap();

    h.run(json!({"target": "rev-drop"}));
    assert!(!dir.join("a.txt").exists(), "floor must still hold after revision drops step hold");
    let pets = h.call("petitions", json!({"status": "pending"})).unwrap();
    assert_eq!(pets.as_array().unwrap().len(), 1, "{pets}");
    assert_eq!(pets[0]["held_by"], json!(["floor"]), "{pets}");
}

#[test]
fn floor_holds_write_moved_into_child() {
    let h = Home::new("");
    let dir = h.root.join("floor-child");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();
    h.inscribe_def(
        json!({
            "ritual": "child-w",
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
            "steps": [{"id": "w", "operation": "file.write_text",
                       "arguments": {"root": root, "path": "c.txt", "text": "from-child"}}]
        }),
        false,
    );
    h.inscribe_def(
        json!({
            "ritual": "parent-w",
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
            "steps": [{"id": "sub", "ritual": "child-w", "version": 1, "arguments": {}}]
        }),
        false,
    );
    h.call(
        "grant",
        json!({"ritual": "parent-w", "scopes": [{"reagent": "file", "select": ["write_text"]}], "on": {"root": root}, "hold": "always"}),
    )
    .unwrap();
    h.run(json!({"target": "parent-w"}));
    assert!(!dir.join("c.txt").exists(), "write moved into child must be held by parent's floor");
    let pets = h.call("petitions", json!({"status": "pending"})).unwrap();
    assert_eq!(pets.as_array().unwrap().len(), 1, "{pets}");
    assert_eq!(pets[0]["held_by"], json!(["floor"]), "{pets}");
}

#[test]
fn same_child_two_parents_two_floors() {
    let h = Home::new("");
    let dir = h.root.join("two-parents");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();
    h.inscribe_def(
        json!({
            "ritual": "shared-child",
            "inputs": {"name": {"type": "string"}},
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
            "steps": [{"id": "w", "operation": "file.write_text",
                       "arguments": {"root": root, "path": "${inputs.name}", "text": "ok"}}]
        }),
        false,
    );
    for parent in ["parent-strict", "parent-open"] {
        h.inscribe_def(
            json!({
                "ritual": parent,
                "inputs": {"name": {"type": "string"}},
                "reagents": {"file": {"select": ["write_text"]}},
                "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
                "steps": [{"id": "sub", "ritual": "shared-child", "version": 1,
                           "arguments": {"name": "${inputs.name}"}}]
            }),
            false,
        );
    }
    h.call(
        "grant",
        json!({"ritual": "parent-strict", "scopes": [{"reagent": "file", "select": ["write_text"]}], "on": {"root": root}, "hold": "always"}),
    )
    .unwrap();
    h.call(
        "grant",
        json!({"ritual": "parent-open", "scopes": [{"reagent": "file", "select": ["write_text"]}], "on": {"root": root}, "hold": "never"}),
    )
    .unwrap();

    h.run(json!({"target": "parent-strict", "args": {"name": "strict.txt"}}));
    assert!(!dir.join("strict.txt").exists(), "strict parent must hold child write");
    assert_eq!(h.call("petitions", json!({"status": "pending"})).unwrap().as_array().unwrap().len(), 1);

    h.run(json!({"target": "parent-open", "args": {"name": "open.txt"}}));
    assert_eq!(std::fs::read_to_string(dir.join("open.txt")).unwrap(), "ok");
    assert_eq!(h.call("petitions", json!({"status": "pending"})).unwrap().as_array().unwrap().len(), 1);
}

#[test]
fn under_scope_atom_floor_applies() {
    let h = Home::new("");
    let parent_dir = h.root.join("workspace");
    let sub_dir = parent_dir.join("sub");
    std::fs::create_dir_all(&sub_dir).unwrap();
    let under = parent_dir.to_str().unwrap();
    let root = sub_dir.to_str().unwrap();
    h.inscribe_def(
        json!({
            "ritual": "under-w",
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
            "steps": [{"id": "w", "operation": "file.write_text",
                       "arguments": {"root": root, "path": "x.txt", "text": "hi"}}]
        }),
        false,
    );
    h.call(
        "grant",
        json!({"ritual": "under-w", "scopes": [{"reagent": "file", "select": ["write_text"]}], "on": {"under": under}, "hold": "always"}),
    )
    .unwrap();
    h.run(json!({"target": "under-w"}));
    assert!(!sub_dir.join("x.txt").exists(), "under-scoped grant floor must hold");
    let pets = h.call("petitions", json!({"status": "pending"})).unwrap();
    assert_eq!(pets.as_array().unwrap().len(), 1, "{pets}");
    assert_eq!(pets[0]["held_by"], json!(["floor"]));
}

#[test]
fn mcp_tool_floor_applies() {
    let h = Home::new(
        "mcp_reagents:\n  ext:\n    command: ['true']\n    tools:\n      send: {effect: write}\n",
    );
    h.inscribe_def(
        json!({
            "ritual": "mcp-w",
            "reagents": {"ext": {"select": ["send"]}},
            "requires": [{"reagent": "ext", "action": "send"}],
            "steps": [{"id": "s", "operation": "ext.send", "arguments": {"to": "a@b"}}]
        }),
        false,
    );
    h.call(
        "grant",
        json!({"ritual": "mcp-w", "scopes": [{"reagent": "ext", "select": ["send"]}], "hold": "always"}),
    )
    .unwrap();
    let run = h.run(json!({"target": "mcp-w"}));
    assert_eq!(run["outcome"], "held", "{run}");
    let pets = h.call("petitions", json!({"status": "pending"})).unwrap();
    assert_eq!(pets.as_array().unwrap().len(), 1, "{pets}");
    assert_eq!(pets[0]["operation"], "ext.send");
    assert_eq!(pets[0]["held_by"], json!(["floor"]));
}

#[test]
fn wasm_tool_floor_applies() {
    let h = Home::new(
        "wasm_reagents:\n  wmod:\n    module: /nonexistent.wasm\n    sha256: '0000000000000000000000000000000000000000000000000000000000000000'\n    tools:\n      act: {effect: write}\n",
    );
    h.inscribe_def(
        json!({
            "ritual": "wasm-w",
            "reagents": {"wmod": {"select": ["act"]}},
            "requires": [{"reagent": "wmod", "action": "act"}],
            "steps": [{"id": "s", "operation": "wmod.act", "arguments": {"x": 1}}]
        }),
        false,
    );
    h.call(
        "grant",
        json!({"ritual": "wasm-w", "scopes": [{"reagent": "wmod", "select": ["act"]}], "hold": "always"}),
    )
    .unwrap();
    let run = h.run(json!({"target": "wasm-w"}));
    assert_eq!(run["outcome"], "held", "{run}");
    let pets = h.call("petitions", json!({"status": "pending"})).unwrap();
    assert_eq!(pets.as_array().unwrap().len(), 1, "{pets}");
    assert_eq!(pets[0]["operation"], "wmod.act");
    assert_eq!(pets[0]["held_by"], json!(["floor"]));
}

#[test]
fn strictest_of_two_covering_atoms() {
    let h = Home::new("");
    let parent_dir = h.root.join("strictest");
    let sub_dir = parent_dir.join("sub");
    std::fs::create_dir_all(&sub_dir).unwrap();
    let under = parent_dir.to_str().unwrap();
    let root = sub_dir.to_str().unwrap();
    h.inscribe_def(
        json!({
            "ritual": "two-atoms",
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
            "steps": [{"id": "w", "operation": "file.write_text",
                       "arguments": {"root": root, "path": "z.txt", "text": "hi"}}]
        }),
        false,
    );
    // Exact root has hold: never, broader `under` has hold: always. Strictest wins!
    h.call(
        "grant",
        json!({"ritual": "two-atoms", "scopes": [{"reagent": "file", "select": ["write_text"]}], "on": {"root": root}, "hold": "never"}),
    )
    .unwrap();
    h.call(
        "grant",
        json!({"ritual": "two-atoms", "scopes": [{"reagent": "file", "select": ["write_text"]}], "on": {"under": under}, "hold": "always"}),
    )
    .unwrap();
    h.run(json!({"target": "two-atoms"}));
    assert!(!sub_dir.join("z.txt").exists(), "strictest covering atom must hold");
    let pets = h.call("petitions", json!({"status": "pending"})).unwrap();
    assert_eq!(pets.as_array().unwrap().len(), 1, "{pets}");
    assert_eq!(pets[0]["held_by"], json!(["floor"]));
}

#[test]
fn floor_on_undigestable_op_files_unbound_petition() {
    let h = Home::new(
        "mcp_reagents:\n  ext:\n    command: ['true']\n    tools:\n      fire: {effect: write}\n",
    );
    // Notice: no `unbound: true` in the ritual.
    h.inscribe_def(
        json!({
            "ritual": "undigestable",
            "reagents": {"ext": {"select": ["fire"]}},
            "requires": [{"reagent": "ext", "action": "fire"}],
            "steps": [{"id": "s", "operation": "ext.fire", "arguments": {"x": 1}}]
        }),
        false,
    );
    h.call(
        "grant",
        json!({"ritual": "undigestable", "scopes": [{"reagent": "ext", "select": ["fire"]}], "hold": "always"}),
    )
    .unwrap();
    let run = h.run(json!({"target": "undigestable"}));
    assert_eq!(run["outcome"], "held", "{run}");
    let pets = h.call("petitions", json!({"status": "pending"})).unwrap();
    assert_eq!(pets.as_array().unwrap().len(), 1, "{pets}");
    assert_eq!(pets[0]["unbound"], true, "{pets}");
    assert_eq!(pets[0]["requires_unbound"], true, "{pets}");
    assert_eq!(pets[0]["held_by"], json!(["floor"]), "{pets}");
}

#[test]
fn simulated_floored_step_would_hold_no_petition() {
    let h = Home::new("");
    let dir = h.root.join("sim-floor");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();
    h.inscribe_def(
        json!({
            "ritual": "sim-w",
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
            "steps": [{"id": "w", "operation": "file.write_text",
                       "arguments": {"root": root, "path": "sim.txt", "text": "nope"}}]
        }),
        false,
    );
    h.call(
        "grant",
        json!({"ritual": "sim-w", "scopes": [{"reagent": "file", "select": ["write_text"]}], "on": {"root": root}, "hold": "always"}),
    )
    .unwrap();
    let run = h.run(json!({"target": "sim-w", "simulate": true}));
    assert_eq!(run["outcome"], "returned", "{run}");
    assert!(!dir.join("sim.txt").exists());
    let pets = h.call("petitions", json!({"status": "all"})).unwrap();
    assert!(pets.as_array().unwrap().is_empty(), "simulated floored step must file no petition: {pets}");
    let events = h.call("events", json!({"summon": run["id"]})).unwrap();
    assert!(
        events
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["kind"] == "op" && e["data"]["would_hold"] == true),
        "{events}"
    );
}

#[test]
fn open_target_step_refused_without_open_atom() {
    let h = Home::new("");
    let dir = h.root.join("open-tgt");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();
    h.inscribe_def(
        json!({
            "ritual": "open-w",
            "model": "mock/keyword",
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
            "steps": [
                {"id": "ask", "model": {"prompt": "p", "schema": {"type": "object", "properties": {"p": {"type": "string"}}, "required": ["p"]}}},
                {"id": "w", "operation": "file.write_text", "open_target": true,
                 "arguments": {"root": root, "path": "fixed.txt", "text": "${steps.ask.output.p}"}}
            ]
        }),
        false,
    );
    // Granted with confirm (for #77) and hold: never, but WITHOUT open_targets: true.
    h.call(
        "grant",
        json!({
            "ritual": "open-w",
            "scopes": [{"reagent": "file", "select": ["write_text"]}],
            "on": {"root": root},
            "hold": "never",
            "confirm": true
        }),
    )
    .unwrap();
    let denied = h.run(json!({"target": "open-w"}));
    assert_eq!(denied["outcome"], "failed", "{denied}");
    assert!(
        denied["error"]
            .as_str()
            .unwrap_or("")
            .contains("this grant doesn't let a model choose the target; set targets open on the grant"),
        "{denied}"
    );
    assert!(!dir.join("fixed.txt").exists());

    // Now set open_targets: true -> allowed.
    h.call(
        "grant",
        json!({
            "ritual": "open-w",
            "scopes": [{"reagent": "file", "select": ["write_text"]}],
            "on": {"root": root},
            "hold": "never",
            "open_targets": true,
            "confirm": true
        }),
    )
    .unwrap();
    let ok = h.run(json!({"target": "open-w"}));
    assert_eq!(ok["outcome"], "returned", "{ok}");
    assert!(dir.join("fixed.txt").exists());
}

#[test]
fn petition_records_held_by() {
    let h = Home::new("");
    let dir = h.root.join("held-by");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();
    h.inscribe_def(
        json!({
            "ritual": "both-hold",
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
            "steps": [{"id": "w", "operation": "file.write_text", "hold": true,
                       "arguments": {"root": root, "path": "a.txt", "text": "x"}}]
        }),
        false,
    );
    // Both floor (always) and step (hold: true).
    h.call(
        "grant",
        json!({"ritual": "both-hold", "scopes": [{"reagent": "file", "select": ["write_text"]}], "on": {"root": root}, "hold": "always"}),
    )
    .unwrap();
    h.run(json!({"target": "both-hold"}));
    let pets1 = h.call("petitions", json!({"status": "pending"})).unwrap();
    assert_eq!(pets1[0]["held_by"], json!(["floor", "step"]), "{pets1}");

    // Lower floor to never -> step only.
    h.call(
        "grant",
        json!({"ritual": "both-hold", "scopes": [{"reagent": "file", "select": ["write_text"]}], "on": {"root": root}, "hold": "never"}),
    )
    .unwrap();
    h.run(json!({"target": "both-hold"}));
    let pets2 = h.call("petitions", json!({"status": "pending"})).unwrap();
    assert_eq!(pets2[1]["held_by"], json!(["step"]), "{pets2}");
}

#[test]
fn describe_shows_floor_per_effect_step() {
    let h = Home::new("");
    let dir = h.root.join("desc-floor");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();
    h.inscribe_def(
        json!({
            "ritual": "desc-r",
            "reagents": {"file": {"select": ["read_text", "write_text"]}},
            "requires": [
                {"reagent": "file", "action": "read_text", "on": {"root": root}},
                {"reagent": "file", "action": "write_text", "on": {"root": root}}
            ],
            "steps": [
                {"id": "r", "operation": "file.read_text", "arguments": {"root": root, "path": "in.txt"}},
                {"id": "w", "operation": "file.write_text", "arguments": {"root": root, "path": "out.txt", "text": "ok"}}
            ]
        }),
        false,
    );
    h.call(
        "grant",
        json!({"ritual": "desc-r", "scopes": [{"reagent": "file", "select": ["read_text", "write_text"]}], "on": {"root": root}}),
    )
    .unwrap();
    let c = h.call("contract", json!({"name": "desc-r"})).unwrap();
    let effs = c["effects"].as_array().unwrap();
    let read_eff = effs.iter().find(|e| e["step"] == "r").unwrap();
    let write_eff = effs.iter().find(|e| e["step"] == "w").unwrap();
    assert!(read_eff.get("floor").is_none(), "read step has no floor: {read_eff}");
    assert_eq!(write_eff["floor"], "always", "{write_eff}");

    let p = h.call("rehearse", json!({"target": "desc-r"})).unwrap();
    let p_write = p["effects"].as_array().unwrap().iter().find(|e| e["step"] == "w").unwrap();
    assert_eq!(p_write["floor"], "always", "{p_write}");

    // Lower floor to never -> describe shows "never".
    h.call(
        "grant",
        json!({"ritual": "desc-r", "scopes": [{"reagent": "file", "select": ["write_text"]}], "on": {"root": root}, "hold": "never"}),
    )
    .unwrap();
    let c2 = h.call("contract", json!({"name": "desc-r"})).unwrap();
    let write_eff2 = c2["effects"].as_array().unwrap().iter().find(|e| e["step"] == "w").unwrap();
    assert_eq!(write_eff2["floor"], "never", "{write_eff2}");
}

#[test]
fn describe_floor_is_scoped_per_step() {
    let h = Home::new("");
    let dir_a = h.root.join("scope-a");
    let dir_b = h.root.join("scope-b");
    std::fs::create_dir_all(&dir_a).unwrap();
    std::fs::create_dir_all(&dir_b).unwrap();
    let root_a = dir_a.to_str().unwrap();
    let root_b = dir_b.to_str().unwrap();

    h.inscribe_def(
        json!({
            "ritual": "two-scopes",
            "reagents": {"file": {"select": ["write_text"]}},
            "requires": [
                {"reagent": "file", "action": "write_text", "on": {"root": root_a}},
                {"reagent": "file", "action": "write_text", "on": {"root": root_b}}
            ],
            "steps": [
                {"id": "wa", "operation": "file.write_text", "arguments": {"root": root_a, "path": "a.txt", "text": "1"}},
                {"id": "wb", "operation": "file.write_text", "arguments": {"root": root_b, "path": "b.txt", "text": "2"}}
            ]
        }),
        false,
    );
    h.call(
        "grant",
        json!({"ritual": "two-scopes", "scopes": [{"reagent": "file", "select": ["write_text"]}], "on": {"root": root_a}, "hold": "always"}),
    )
    .unwrap();
    h.call(
        "grant",
        json!({"ritual": "two-scopes", "scopes": [{"reagent": "file", "select": ["write_text"]}], "on": {"root": root_b}, "hold": "never"}),
    )
    .unwrap();

    for resp in [
        h.call("contract", json!({"name": "two-scopes"})).unwrap(),
        h.call("rehearse", json!({"target": "two-scopes"})).unwrap(),
    ] {
        let effs = resp["effects"].as_array().unwrap();
        let wa = effs.iter().find(|e| e["step"] == "wa").unwrap();
        let wb = effs.iter().find(|e| e["step"] == "wb").unwrap();
        assert_eq!(wa["floor"], "always", "{resp}");
        assert_eq!(wb["floor"], "never", "{resp}");
    }
}

#[test]
fn mail_move_noop_fails_closed_and_live_auth_refuses_always_during_unheld_call() {
    // 1. mail.move when src == dest skips require() in mail_authorize, so
    //    floor_for sees any == false. Run::operation must fail closed and hold it.
    let (h, mail) = Home::triage();
    h.inscribe_def(
        json!({
            "ritual": "move-same",
            "reagents": {"mail": {"select": ["search", "move"]}},
            "requires": [
                {"reagent": "mail", "action": "search", "on": {"folder": "Inbox"}},
                {"reagent": "mail", "action": "move", "on": {"folder": "Inbox"}, "into": {"folder": "Inbox"}}
            ],
            "steps": [
                {"id": "s", "operation": "mail.search", "arguments": {"folder": "Inbox"}},
                {"id": "m", "operation": "mail.move", "arguments": {"message": "001", "folder": "Inbox"}}
            ]
        }),
        false,
    );
    h.call(
        "grant",
        json!({"ritual": "move-same", "scopes": [{"reagent": "mail", "select": ["search"]}], "on": {"folder": "Inbox"}}),
    )
    .unwrap();
    h.call(
        "grant",
        json!({"ritual": "move-same", "scopes": [{"reagent": "mail", "select": ["move"]}], "on": {"folder": "Inbox"}, "into": {"folder": "Inbox"}, "hold": "never"}),
    )
    .unwrap();
    let run = h.run(json!({"target": "move-same"}));
    assert_eq!(run["outcome"], "held", "{run}");
    let pets = h.call("petitions", json!({"status": "pending"})).unwrap();
    assert_eq!(pets.as_array().unwrap().len(), 1, "any==false write must fail closed as held: {pets}");
    assert_eq!(pets[0]["held_by"], json!(["floor"]), "{pets}");
    drop(mail);

    // 2. Live auth guard: calling reagent::call with refuse_always=true against a
    //    hold=always grant must refuse before writing to disk.
    let dir = h.root.join("live-guard");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();
    let grants = vec![crate::ritual::Grant {
        reagent: "file".into(),
        action: "write_text".into(),
        on: [("root".into(), root.into())].into(),
        into: std::collections::BTreeMap::new(),
        hold: crate::ritual::Floor::Always,
        open_targets: false,
    }];
    let selected = std::sync::Mutex::new(std::collections::HashSet::new());
    let live_floor = std::sync::Mutex::new(crate::reagent::FloorSeen {
        refuse_always: true,
        ..crate::reagent::FloorSeen::default()
    });
    let auth = crate::reagent::Authority {
        grants: &grants,
        deadline: None,
        on_item: None,
        selected: &selected,
        expected_digest: None,
        config: None,
        summon_id: None,
        floor: Some(&live_floor),
    };
    let res = crate::reagent::call(
        None,
        "file",
        "write_text",
        &json!({"root": root, "path": "raced.txt", "text": "nope"}),
        &auth,
    );
    assert!(matches!(res, Err(crate::reagent::Fail::Denied(_))), "{res:?}");
    assert!(!dir.join("raced.txt").exists(), "live guard must stop write before touching disk");
}

#[test]
fn simulated_open_target_without_grant_keeps_io_refusal() {
    let h = Home::new("");
    let dir = h.root.join("sim-open-nogrant");
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_str().unwrap();
    let draft = json!({
        "ritual": "open-draft",
        "model": "mock/keyword",
        "reagents": {"file": {"select": ["write_text"]}},
        "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
        "steps": [
            {"id": "ask", "model": {"prompt": "p", "schema": {"type": "object", "properties": {"p": {"type": "string"}}, "required": ["p"]}}},
            {"id": "w", "operation": "file.write_text", "open_target": true,
             "arguments": {"root": root, "path": "x.txt", "text": "${steps.ask.output.p}"}}
        ],
        "return": {"ok": true}
    });
    let drill = json!({
        "drill": "d",
        "ritual": "open-draft",
        "cases": [{
            "id": "c1",
            "inputs": {},
            "model": {"ask": [{"p": "hi"}]},
            "expect": {"outcome": "returned"}
        }]
    });
    let out = h
        .call(
            "drill_draft",
            json!({
                "definition": serde_json::to_string(&draft).unwrap(),
                "cases": serde_json::to_string(&drill).unwrap(),
            }),
        )
        .unwrap();
    let err = out["cases"][0]["error"].as_str().unwrap_or("");
    assert!(
        err.contains("file.write_text") && err.contains("refused") && !err.contains("set targets open"),
        "draft drill must keep its own IO refusal rather than open-target error: {out}"
    );
}

#[test]
fn permit_refuses_when_pinned_read_evidence_file_changes() {
    let h = Home::new("");
    let dir = h.root.join("evidence-toctou");
    std::fs::create_dir_all(&dir).unwrap();
    let policy_path = dir.join("policy.toml");
    let target_path = dir.join("output.txt");
    std::fs::write(&policy_path, "allow_rotate = true\n").unwrap();
    std::fs::write(&target_path, "old-output\n").unwrap();
    let root = dir.to_str().unwrap();

    h.inscribe_def(
        json!({
            "ritual": "evidence-gated-write",
            "reagents": {"file": {"select": ["read_text", "write_text"]}},
            "requires": [
                {"reagent": "file", "action": "read_text", "on": {"root": root}},
                {"reagent": "file", "action": "write_text", "on": {"root": root}}
            ],
            "steps": [
                {"id": "read_policy", "operation": "file.read_text", "arguments": {"root": root, "path": "policy.toml"}},
                {"id": "write_out", "operation": "file.write_text", "hold": true, "arguments": {"root": root, "path": "output.txt", "text": "new-output"}}
            ],
            "return": {"ok": true}
        }),
        false,
    );
    h.call(
        "grant",
        json!({"ritual": "evidence-gated-write", "scopes": [{"reagent": "file", "select": ["read_text", "write_text"]}], "on": {"root": root}}),
    )
    .unwrap();

    // Run 1: policy.toml mutates while the hold is pending -> permit MUST fail closed as `stale`!
    h.run(json!({"target": "evidence-gated-write"}));
    let pending = h.call("petitions", json!({"status": "pending"})).unwrap();
    let pid1 = pending[0]["id"].as_str().unwrap().to_string();
    let pins = pending[0]["evidence_digests"]
        .as_object()
        .expect("evidence_digests pinned");
    assert_eq!(pins.len(), 1, "expected policy.toml to be pinned: {pending}");
    assert_eq!(pins.values().next().unwrap()["steps"][0],"read_policy");

    // Mutate the read-evidence file (NOT the write target!) before approving.
    std::fs::write(&policy_path, "allow_rotate = false\n").unwrap();
    let res1 = permit(&h, &pid1);
    assert_eq!(
        res1["decided"][0]["status"], "stale",
        "stale read-evidence must refuse permit: {res1}"
    );
    assert!(
        res1["decided"][0]["result"]["error"]
            .as_str()
            .unwrap_or("")
            .contains("stale evidence"),
        "expected stale evidence message: {res1}"
    );
    assert_eq!(
        std::fs::read_to_string(&target_path).unwrap(),
        "old-output\n",
        "write target must remain untouched when read-evidence goes stale"
    );

    // Run 2: read-evidence remains unchanged -> permit MUST succeed!
    h.run(json!({"target": "evidence-gated-write"}));
    let pending2 = h.call("petitions", json!({"status": "pending"})).unwrap();
    let pid2 = pending2[0]["id"].as_str().unwrap().to_string();
    let res2 = permit(&h, &pid2);
    assert_eq!(
        res2["decided"][0]["status"], "applied",
        "unchanged evidence must allow permit: {res2}"
    );
    assert_eq!(std::fs::read_to_string(&target_path).unwrap(), "new-output");
}

fn premises(change: bool) -> Home {
    let h = Home::new("");
    let dir = h.root.join("evidence-toctou");
    std::fs::create_dir_all(&dir).unwrap();
    let policy_path = dir.join("policy.toml");
    let target_path = dir.join("output.txt");
    std::fs::write(&policy_path, "allow_rotate = true\n").unwrap();
    std::fs::write(&target_path, "old-output\n").unwrap();
    let root = dir.to_str().unwrap();

    let mut def = json!({
        "ritual": "evidence-gated-write",
        "reagents": {"file": {"select": ["read_text", "write_text"]}},
        "requires": [
            {"reagent": "file", "action": "read_text", "on": {"root": root}},
            {"reagent": "file", "action": "write_text", "on": {"root": root}}
        ],
        "steps": [
            {"id": "read_policy", "operation": "file.read_text", "arguments": {"root": root, "path": "policy.toml"}},
            {"id": "write_out", "operation": "file.write_text", "hold": true, "arguments": {"root": root, "path": "output.txt", "text": "${steps.read_policy.output.text}"}}
        ],
        "return": {"ok": true}
    });
    std::fs::write(dir.join("b"), "b").unwrap();
    let extra = if change {
        json!({"id":"change","operation":"file.write_text","arguments":{"root":root,"path":"policy.toml","text":"new"}})
    } else {
        json!({"id":"b","operation":"file.read_text","arguments":{"root":root,"path":"b"}})
    };
    def["steps"].as_array_mut().unwrap().insert(1, extra);
    if change {
        def["steps"].as_array_mut().unwrap().insert(2,json!({"id":"again","operation":"file.read_text","arguments":{"root":root,"path":"policy.toml"}}));
    }
    h.inscribe_def(def, false);
    h.call(
        "grant",
        json!({"ritual": "evidence-gated-write", "hold":"never", "scopes": [{"reagent": "file", "select": ["read_text", "write_text"]}], "on": {"root": root}}),
    )
    .unwrap();

    h
}
#[test]
fn independent_premise_and_atomic_publication() {
    let h = premises(false);
    h.core.db.lock().unwrap().execute_batch("CREATE TRIGGER require_pins BEFORE INSERT ON petitions WHEN NEW.evidence_digests IS NULL BEGIN SELECT RAISE(ABORT,'unprotected'); END;").unwrap();
    assert_eq!(
        h.run(json!({"target":"evidence-gated-write"}))["outcome"],
        "held"
    );
    let p = h.call("petitions", json!({})).unwrap();
    assert_eq!(p[0]["evidence_digests"].as_object().unwrap().len(), 1);
    std::fs::remove_file(h.path("evidence-toctou/b")).unwrap();
    assert_eq!(
        permit(&h, p[0]["id"].as_str().unwrap())["decided"][0]["status"],
        "applied"
    );
}
#[test]
fn first_observation_survives_mutation() {
    let h = premises(true);
    h.run(json!({"target":"evidence-gated-write"}));
    let p = h.call("petitions", json!({})).unwrap();
    let pin = &p[0]["evidence_digests"][h.path("evidence-toctou/policy.toml")];
    assert_eq!(pin["first"], sha256_hex(b"allow_rotate = true\n"));
    assert_eq!(pin["mutations"][0]["step"], "change", "{p}");
    assert_eq!(
        permit(&h, p[0]["id"].as_str().unwrap())["decided"][0]["status"],
        "stale"
    );
}
#[test]
fn replay_premises_survive_source_loss() {
    let h = premises(false);
    let tape = h.path("recorded.json");
    h.run(json!({"target":"evidence-gated-write","record":tape}));
    for deleted in [false, true] {
        let path = h.path("evidence-toctou/policy.toml");
        if deleted {
            std::fs::remove_file(path).unwrap();
        } else {
            std::fs::write(path, "changed").unwrap();
        }
        let r = h.run(json!({"target":"evidence-gated-write","replay":tape}));
        assert_eq!(r["outcome"], "returned");
        let events = h
            .call("events", json!({"summon":r["id"],"slim":false}))
            .unwrap();
        let read = events
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["data"]["step"] == "read_policy" && e["kind"] == "op")
            .unwrap();
        assert_eq!(
            read["data"]["read_digest"],
            sha256_hex(b"allow_rotate = true\n")
        );
    }
}

#[test]
fn rollback_and_reader_visibility_for_pending_pins() {
    let h = premises(false);
    let reader = rusqlite::Connection::open(h.core.paths.db()).unwrap();
    let count = || {
        reader
            .query_row("SELECT count(*) FROM petitions", [], |r| {
                r.get::<_, usize>(0)
            })
            .unwrap()
    };
    reader.execute_batch("BEGIN").unwrap();
    assert_eq!(count(), 0);
    h.run(json!({"target":"evidence-gated-write"}));
    assert_eq!(count(), 0);
    reader.execute_batch("COMMIT").unwrap();
    let pins: String = reader
        .query_row("SELECT evidence_digests FROM petitions", [], |r| r.get(0))
        .unwrap();
    assert!(pins.contains("read_policy"));
    reader.execute_batch("CREATE TRIGGER fail_after_insert AFTER INSERT ON petitions BEGIN SELECT RAISE(ABORT,'fixture'); END;").unwrap();
    assert!(h
        .core
        .propose_with_evidence(
            "",
            "demo",
            "w",
            "file.write_text",
            "write",
            &json!({}),
            None,
            &[],
            &json!({}),
            &[],
            None,
            false,
            None,
            None,
            &[],
            Some(&pins)
        )
        .is_err());
    assert_eq!(count(), 1);
}

#[test]
fn stat_large_and_unhashable_premises() {
    let h = Home::new("");
    let root = h.path("stat-pins");
    std::fs::create_dir_all(&root).unwrap();
    let path = h.path("stat-pins/large");
    std::fs::File::create(&path)
        .unwrap()
        .set_len(17 * 1024 * 1024)
        .unwrap();
    h.inscribe_def(json!({"ritual":"stat-pins","inputs":{"path":"string"},
        "reagents":{"file":{"select":["stat","write_text"]}},
        "requires":(["stat","write_text"].map(|action|json!({"reagent":"file","action":action,"on":{"root":root}}))),
        "steps":[{"id":"check","operation":"file.stat","arguments":{"root":root,"path":"${inputs.path}"}},
        {"id":"write","operation":"file.write_text","hold":true,"arguments":{"root":root,"path":"out","text":"ok"}}]}),false);
    h.call("grant",json!({"ritual":"stat-pins","scopes":[{"reagent":"file","select":["stat","write_text"]}],"on":{"root":root}})).unwrap();
    std::fs::create_dir(h.path("stat-pins/directory")).unwrap();
    for file in ["large", "missing", "directory"] {
        assert_eq!(
            h.run(json!({"target":"stat-pins","args":{"path":file}}))["outcome"],
            "held"
        );
        let p = h.call("petitions", json!({"status":"pending"})).unwrap();
        let pin = &p[0]["evidence_digests"][format!("{root}/{file}")];
        assert_eq!(pin["unpinned"], file != "large");
        if file == "large" {
            assert_eq!(
                pin["expected"],
                crate::file_reagent::premise_digest(&path, None).unwrap()
            );
            std::fs::write(&path, "changed").unwrap();
        }
        assert_eq!(
            permit(&h, p[0]["id"].as_str().unwrap())["decided"][0]["status"],
            "stale"
        );
    }
}

#[test]
fn a_passed_assertion_keeps_what_it_read_among_the_premises() {
    let h = Home::new("");
    let root = h.path("assert-premise");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(format!("{root}/policy"), "yes").unwrap();
    std::fs::write(format!("{root}/payload"), "data").unwrap();
    let read = |id: &str| json!({"id":id,"operation":"file.read_text","arguments":{"root":root,"path":id}});
    h.inscribe_def(json!({"ritual":"assert-premise","steps":[
        read("policy"),
        {"assert":"steps.policy.output.text == 'yes'"},
        read("payload"),
        {"id":"write","operation":"file.write_text","hold":true,
         "arguments":{"root":root,"path":"out","text":"${steps.payload.output.text}"}}],
        "reagents":{"file":{"select":["read_text","write_text"]}},
        "requires":(["read_text","write_text"].map(|a|json!({"reagent":"file","action":a,"on":{"root":root}})))}),false);
    h.call("grant",json!({"ritual":"assert-premise","scopes":[{"reagent":"file","select":["read_text","write_text"]}],"on":{"root":root}})).unwrap();
    assert_eq!(h.run(json!({"target":"assert-premise"}))["outcome"], "held");
    let p = h.call("petitions", json!({"status":"pending"})).unwrap();
    let pins = &p[0]["evidence_digests"];
    assert!(!pins[format!("{root}/policy")].is_null(), "the asserted policy is not pinned: {pins}");
    // The policy changes before permission: the write no longer has its premise.
    std::fs::write(format!("{root}/policy"), "no").unwrap();
    let res = permit(&h, p[0]["id"].as_str().unwrap());
    assert_eq!(res["decided"][0]["status"], "stale", "{res}");
    assert!(!std::path::Path::new(&format!("{root}/out")).exists());
}

/// A loop that reads a file and rewrites it, with no condition in it, is
/// not a premise of an unrelated write after it.
#[test]
fn a_loop_that_rewrites_what_it_read_does_not_make_a_later_write_stale() {
    let h = Home::new("");
    let root = h.path("loop-scratch");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(format!("{root}/scratch"), "old").unwrap();
    std::fs::write(format!("{root}/payload"), "data").unwrap();
    h.inscribe_def(json!({"ritual":"loop-scratch","steps":[
        {"id":"prep","each":"x in [1]","steps":[
            {"id":"scratch","operation":"file.read_text","arguments":{"root":root,"path":"scratch"}},
            {"id":"rewrite","operation":"file.write_text","arguments":{"root":root,"path":"scratch","text":"new"}}]},
        {"id":"payload","operation":"file.read_text","arguments":{"root":root,"path":"payload"}},
        {"id":"write","operation":"file.write_text","hold":true,
         "arguments":{"root":root,"path":"out","text":"${steps.payload.output.text}"}}],
        "reagents":{"file":{"select":["read_text","write_text"]}},
        "requires":(["read_text","write_text"].map(|a|json!({"reagent":"file","action":a,"on":{"root":root}})))}),false);
    h.call("grant",json!({"ritual":"loop-scratch","hold":"never","scopes":[{"reagent":"file","select":["read_text","write_text"]}],"on":{"root":root}})).unwrap();
    let run = h.run(json!({"target":"loop-scratch"}));
    assert_eq!(run["outcome"], "held", "{run}");
    let p = h.call("petitions", json!({"status":"pending"})).unwrap();
    let res = permit(&h, p[0]["id"].as_str().unwrap());
    assert_eq!(res["decided"][0]["status"], "applied", "{res}");
}

/// What one loop item's conditions read is no premise of the next item's
/// write.
#[test]
fn one_items_condition_is_not_a_premise_of_the_next_items_write() {
    let h = Home::new("");
    let root = h.path("item-premise");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(format!("{root}/a"), "old").unwrap();
    std::fs::write(format!("{root}/b"), "data").unwrap();
    h.inscribe_def(json!({"ritual":"item-premise","steps":[
        {"id":"items","each":"x in [\"a\", \"b\"]","steps":[
            {"if":"x == 'a'","then":[
                {"id":"read_a","operation":"file.read_text","arguments":{"root":root,"path":"a"}},
                {"assert":"steps.read_a.output.text == 'old'"},
                {"id":"rewrite","operation":"file.write_text","arguments":{"root":root,"path":"a","text":"new"}}],
             "else":[]},
            // A step every item runs, after the condition.
            {"id":"read_b","operation":"file.read_text","arguments":{"root":root,"path":"b"}},
            {"if":"x == 'b'","then":[
                {"id":"write","operation":"file.write_text","hold":true,
                 "arguments":{"root":root,"path":"out","text":"${steps.read_b.output.text}"}}],"else":[]}]}],
        "reagents":{"file":{"select":["read_text","write_text"]}},
        "requires":(["read_text","write_text"].map(|a|json!({"reagent":"file","action":a,"on":{"root":root}})))}),false);
    h.call("grant",json!({"ritual":"item-premise","hold":"never","scopes":[{"reagent":"file","select":["read_text","write_text"]}],"on":{"root":root}})).unwrap();
    let run = h.run(json!({"target":"item-premise"}));
    assert_eq!(run["outcome"], "held", "{run}");
    let p = h.call("petitions", json!({"status":"pending"})).unwrap();
    let res = permit(&h, p[0]["id"].as_str().unwrap());
    assert_eq!(res["decided"][0]["status"], "applied", "{res}");
}

/// Nor is a condition inside a child ritual, called once for each item.
#[test]
fn a_childs_condition_is_not_a_premise_of_its_next_calls_write() {
    let h = Home::new("");
    let root = h.path("child-premise");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(format!("{root}/a"), "old").unwrap();
    std::fs::write(format!("{root}/b"), "data").unwrap();
    let requires = json!(["read_text","write_text"].map(|a|json!({"reagent":"file","action":a,"on":{"root":root}})));
    h.inscribe_def(json!({"ritual":"handle-item","inputs":{"x":{"type":"string"}},"steps":[
            {"if":"inputs.x == 'a'","then":[
                {"id":"read_a","operation":"file.read_text","arguments":{"root":root,"path":"a"}},
                {"assert":"steps.read_a.output.text == 'old'"},
                {"id":"rewrite","operation":"file.write_text","arguments":{"root":root,"path":"a","text":"new"}}],
             "else":[]},
            {"id":"read_b","operation":"file.read_text","arguments":{"root":root,"path":"b"}},
            {"if":"inputs.x == 'b'","then":[
                {"id":"write","operation":"file.write_text","hold":true,
                 "arguments":{"root":root,"path":"out","text":"${steps.read_b.output.text}"}}],"else":[]}],
        "reagents":{"file":{"select":["read_text","write_text"]}},"requires":requires}),false);
    h.call("grant",json!({"ritual":"handle-item","hold":"never","scopes":[{"reagent":"file","select":["read_text","write_text"]}],"on":{"root":root}})).unwrap();
    h.inscribe_def(json!({"ritual":"child-premise","steps":[
        {"id":"items","each":"x in [\"a\", \"b\"]","steps":[
            {"id":"one","ritual":"handle-item","arguments":{"x":"${x}"}}]}],
        "reagents":{"file":{"select":["read_text","write_text"]}},"requires":requires}),false);
    h.call("grant",json!({"ritual":"child-premise","hold":"never","scopes":[{"reagent":"file","select":["read_text","write_text"]}],"on":{"root":root}})).unwrap();
    let run = h.run(json!({"target":"child-premise"}));
    assert_eq!(run["outcome"], "held", "{run}");
    let p = h.call("petitions", json!({"status":"pending"})).unwrap();
    let res = permit(&h, p[0]["id"].as_str().unwrap());
    assert_eq!(res["decided"][0]["status"], "applied", "{res}");
}

#[test]
fn a_child_that_rewrites_what_it_read_does_not_make_a_later_write_stale() {
    let h = Home::new("");
    let root = h.path("child-scratch");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(format!("{root}/scratch"), "old").unwrap();
    std::fs::write(format!("{root}/payload"), "data").unwrap();
    h.inscribe_def(json!({"ritual":"scratch-helper","steps":[
            {"id":"scratch","operation":"file.read_text","arguments":{"root":root,"path":"scratch"}},
            {"id":"rewrite","operation":"file.write_text","arguments":{"root":root,"path":"scratch","text":"new"}}],
        "reagents":{"file":{"select":["read_text","write_text"]}},
        "requires":(["read_text","write_text"].map(|a|json!({"reagent":"file","action":a,"on":{"root":root}})))}),false);
    h.call("grant",json!({"ritual":"scratch-helper","hold":"never","scopes":[{"reagent":"file","select":["read_text","write_text"]}],"on":{"root":root}})).unwrap();
    h.inscribe_def(json!({"ritual":"child-scratch","steps":[
        {"id":"prep","ritual":"scratch-helper"},
        {"id":"payload","operation":"file.read_text","arguments":{"root":root,"path":"payload"}},
        {"id":"write","operation":"file.write_text","hold":true,
         "arguments":{"root":root,"path":"out","text":"${steps.payload.output.text}"}}],
        "reagents":{"file":{"select":["read_text","write_text"]}},
        "requires":(["read_text","write_text"].map(|a|json!({"reagent":"file","action":a,"on":{"root":root}})))}),false);
    h.call("grant",json!({"ritual":"child-scratch","hold":"never","scopes":[{"reagent":"file","select":["read_text","write_text"]}],"on":{"root":root}})).unwrap();
    let run = h.run(json!({"target":"child-scratch"}));
    assert_eq!(run["outcome"], "held", "{run}");
    let p = h.call("petitions", json!({"status":"pending"})).unwrap();
    let res = permit(&h, p[0]["id"].as_str().unwrap());
    assert_eq!(res["decided"][0]["status"], "applied", "{res}");
}

#[test]
fn a_revived_run_does_not_pass_off_lost_evidence_as_none() {
    let h = Home::new("");
    let root = h.path("revive-premise");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(format!("{root}/policy"), "yes").unwrap();
    h.inscribe_def(json!({"ritual":"revive-premise","model":"mock/keyword",
        "mana":{"requests":1,"time":"10s"},
        "steps":[
        {"id":"policy","operation":"file.read_text","arguments":{"root":root,"path":"policy"}},
        {"id":"ask","model":{"prompt":"one"}},
        {"id":"pad","model":{"prompt":"exhaust"}},
        {"id":"write","operation":"file.write_text","hold":true,
         "arguments":{"root":root,"path":"out","text":"${steps.policy.output.text}"}}],
        "reagents":{"file":{"select":["read_text","write_text"]}},
        "requires":(["read_text","write_text"].map(|a|json!({"reagent":"file","action":a,"on":{"root":root}})))}),false);
    h.call("grant",json!({"ritual":"revive-premise","scopes":[{"reagent":"file","select":["read_text","write_text"]}],"on":{"root":root}})).unwrap();
    let first = h.run(json!({"target":"revive-premise"}));
    assert_eq!(first["outcome"], "exhausted", "{first}");
    let revived = h.call("revive", json!({"summon": first["id"]})).unwrap();
    let done = h.wait_run(revived["summon"].as_str().unwrap());
    assert_eq!(done["outcome"], "held", "{done}");
    // The policy the restored step read has changed; the revived run never
    // read it, and cannot vouch for it.
    std::fs::write(format!("{root}/policy"), "no").unwrap();
    let p = h.call("petitions", json!({"status":"pending"})).unwrap();
    let res = permit(&h, p[0]["id"].as_str().unwrap());
    assert_eq!(res["decided"][0]["status"], "stale", "{res}");
    assert!(!std::path::Path::new(&format!("{root}/out")).exists());
}

#[test]
fn executed_switch_and_guard_scope_premises() {
    let h = Home::new("");
    let root = h.path("guards");
    std::fs::create_dir_all(&root).unwrap();
    let mut steps = Vec::new();
    for id in ["condition", "selected", "unused"] {
        std::fs::write(format!("{root}/{id}"), id).unwrap();
        steps.push(
            json!({"id":id,"operation":"file.read_text","arguments":{"root":root,"path":id}}),
        );
    }
    steps.push(json!({"id":"choice","operation":"data.switch","arguments":{"cases":[
        {"when":"steps.condition.output.text == 'condition'","then":"${steps.selected.output.text}"}],"else":"${steps.unused.output.text}"}}));
    steps.push(json!({"if":"steps.choice.output == 'selected'","then":[
        {"id":"write","operation":"file.write_text","hold":true,"arguments":{"root":root,"path":"out","text":"ok"}}]}));
    h.inscribe_def(json!({"ritual":"guards","steps":steps,
        "reagents":{"file":{"select":["read_text","write_text"]},"data":{"select":["switch"]}},
        "requires":(["read_text","write_text"].map(|a|json!({"reagent":"file","action":a,"on":{"root":root}})))}),false);
    h.call("grant",json!({"ritual":"guards","scopes":[{"reagent":"file","select":["read_text","write_text"]}],"on":{"root":root}})).unwrap();
    assert_eq!(h.run(json!({"target":"guards"}))["outcome"], "held");
    let p = h.call("petitions", json!({})).unwrap();
    let pins = &p[0]["evidence_digests"];
    assert_eq!(pins.as_object().unwrap().len(), 2, "{pins}");
    assert!(pins[format!("{root}/unused")].is_null());
}

#[test]
fn leyline_gate_rechecks_configured_claims_before_dispatch() {
    for (status, expected) in [
        ("TRUE", "applied"), ("FALSE", "applied"), ("UNKNOWN", "stale"),
        ("DIRTY_SUSPENDED", "stale"), ("wrong-symbol", "stale"), ("missing", "stale"),
    ] {
        let server = r#"
import json, sys
for line in sys.stdin:
    req = json.loads(line)
    if 'id' not in req: continue
    if req['method'] == 'initialize':
        result = {'protocolVersion':'2025-06-18','capabilities':{'tools':{}},'serverInfo':{'name':'fixture','version':'1'}}
    else:
        args = req['params']['arguments']
        assert args['action'] == 'verify' and args['claims'] == [{'claim_id':'c','symbol_id':'a.rs:f'}]
        result = {'structuredContent':{'format':'scry-trace/1','status':'ok','nodes':[{'id':'c','label':'a.rs:f','status':sys.argv[1]}]}}
        if sys.argv[1] == 'wrong-symbol':
            result['structuredContent']['nodes'][0].update(label='other.rs:f', status='TRUE')
        if sys.argv[1] == 'missing':
            result['structuredContent']['nodes'] = []
    print(json.dumps({'jsonrpc':'2.0','id':req['id'],'result':result}),flush=True)
"#;
        let h = Home::new(&json!({
            "petitions":{"leyline_claims":{"guarded":{"c":"a.rs:f"}}},
            "mcp_reagents":{"leyline":{"command":["python3","-c",server,status],
                "tools":{"leyline_claim_check":{"effect":"read"}}}}
        }).to_string());
        let root = h.path("dest");
        std::fs::create_dir_all(&root).unwrap();
        h.inscribe_def(json!({"ritual":"guarded",
            "reagents":{"file":{"select":["write_text"]},"leyline":{"select":["leyline_claim_check"]}},
            "requires":[{"reagent":"file","action":"write_text","on":{"root":root}},
                        {"reagent":"leyline","action":"leyline_claim_check"}],
            "steps":[{"id":"save","operation":"file.write_text","hold":true,
                "arguments":{"root":root,"path":"result","text":"saved"}}]}),false);
        h.call("grant",json!({"ritual":"guarded","scopes":[{"reagent":"file","select":["write_text"]}],"on":{"root":root}})).unwrap();
        h.call("grant",json!({"ritual":"guarded","scopes":[{"reagent":"leyline","select":["leyline_claim_check"]}]})).unwrap();
        h.run(json!({"target":"guarded"}));
        let list = h.call("petitions", json!({"status":"pending"})).unwrap();
        let out = permit(&h, list[0]["id"].as_str().unwrap());
        assert_eq!(out["decided"][0]["status"], expected, "{out}");
        assert_eq!(h.root.join("dest/result").exists(), expected == "applied");
    }
}

/// A guarded ritual that hands its held write to a child ritual is still
/// guarded: the claims of the calling ritual are checked at permit.
#[test]
fn leyline_gate_applies_to_a_write_held_in_a_child_ritual() {
    for (status, expected) in [
        ("TRUE", "applied"), ("FALSE", "applied"), ("UNKNOWN", "stale"),
        ("DIRTY_SUSPENDED", "stale"), ("wrong-symbol", "stale"), ("missing", "stale"),
    ] {
        let server = r#"
import json, sys
for line in sys.stdin:
    req = json.loads(line)
    if 'id' not in req: continue
    if req['method'] == 'initialize':
        result = {'protocolVersion':'2025-06-18','capabilities':{'tools':{}},'serverInfo':{'name':'fixture','version':'1'}}
    else:
        args = req['params']['arguments']
        assert args['action'] == 'verify' and args['claims'] == [{'claim_id':'c','symbol_id':'a.rs:f'}]
        result = {'structuredContent':{'format':'scry-trace/1','status':'ok','nodes':[{'id':'c','label':'a.rs:f','status':sys.argv[1]}]}}
        if sys.argv[1] == 'wrong-symbol':
            result['structuredContent']['nodes'][0].update(label='other.rs:f', status='TRUE')
        if sys.argv[1] == 'missing':
            result['structuredContent']['nodes'] = []
    print(json.dumps({'jsonrpc':'2.0','id':req['id'],'result':result}),flush=True)
"#;
        let h = Home::new(&json!({
            "petitions":{"leyline_claims":{"guarded":{"c":"a.rs:f"}}},
            "mcp_reagents":{"leyline":{"command":["python3","-c",server,status],
                "tools":{"leyline_claim_check":{"effect":"read"}}}}
        }).to_string());
        let root = h.path("dest");
        std::fs::create_dir_all(&root).unwrap();
        // The held write is in `helper`; the owner's claims are on `guarded`.
        let needs = json!([{"reagent":"file","action":"write_text","on":{"root":root}},
                           {"reagent":"leyline","action":"leyline_claim_check"}]);
        let reagents = json!({"file":{"select":["write_text"]},"leyline":{"select":["leyline_claim_check"]}});
        h.inscribe_def(json!({"ritual":"helper","reagents":reagents,"requires":needs,
            "steps":[{"id":"save","operation":"file.write_text","hold":true,
                "arguments":{"root":root,"path":"result","text":"saved"}}]}),false);
        h.inscribe_def(json!({"ritual":"guarded","reagents":reagents,"requires":needs,
            "steps":[{"id":"call","ritual":"helper"}]}),false);
        h.call("grant",json!({"ritual":"helper","scopes":[{"reagent":"file","select":["write_text"]}],"on":{"root":root}})).unwrap();
        h.call("grant",json!({"ritual":"helper","scopes":[{"reagent":"leyline","select":["leyline_claim_check"]}]})).unwrap();
        h.call("grant",json!({"ritual":"guarded","scopes":[{"reagent":"file","select":["write_text"]}],"on":{"root":root}})).unwrap();
        h.call("grant",json!({"ritual":"guarded","scopes":[{"reagent":"leyline","select":["leyline_claim_check"]}]})).unwrap();
        h.run(json!({"target":"guarded"}));
        let list = h.call("petitions", json!({"status":"pending"})).unwrap();
        // A chain that cannot be followed to its root is not taken as
        // unguarded: with the caller's row gone, the write is refused.
        if status == "TRUE" {
            let id = list[0]["id"].as_str().unwrap();
            let db = h.core.db.lock().unwrap();
            let child: String = db.query_row("SELECT summon FROM petitions WHERE id=?1", [id], |r| r.get(0)).unwrap();
            db.execute("UPDATE summons SET parent='s-gone' WHERE id=?1", [&child]).unwrap();
            drop(db);
            let out = permit(&h, id);
            assert_eq!(out["decided"][0]["status"], "stale", "{out}");
            assert!(!h.root.join("dest/result").exists());
            continue;
        }
        let out = permit(&h, list[0]["id"].as_str().unwrap());
        assert_eq!(out["decided"][0]["status"], expected, "{out}");
        assert_eq!(h.root.join("dest/result").exists(), expected == "applied");
    }
}

#[test]
fn s3_aba_unlink_recreate_fails_closed_live_and_across_restart() {
    let h = Home::new("");
    let dir = h.root.join("s3-aba");
    std::fs::create_dir_all(&dir).unwrap();
    let evidence_path = dir.join("policy.toml");
    let target_path = dir.join("output.txt");
    let original_bytes = "allow_rotate = true\n";
    std::fs::write(&evidence_path, original_bytes).unwrap();
    std::fs::write(&target_path, "initial\n").unwrap();
    let root = dir.to_str().unwrap().to_string();

    h.inscribe_def(
        json!({
            "ritual": "s3-aba-ritual",
            "reagents": {"file": {"select": ["read_text", "write_text"]}},
            "requires": [
                {"reagent": "file", "action": "read_text", "on": {"root": root}},
                {"reagent": "file", "action": "write_text", "on": {"root": root}}
            ],
            "steps": [
                {"id": "read_policy", "operation": "file.read_text", "arguments": {"root": root, "path": "policy.toml"}},
                {"id": "write_out", "operation": "file.write_text", "hold": true, "arguments": {"root": root, "path": "output.txt", "text": "applied-value"}}
            ],
            "return": {"ok": true}
        }),
        false,
    );
    h.call(
        "grant",
        json!({"ritual": "s3-aba-ritual", "scopes": [{"reagent": "file", "select": ["read_text", "write_text"]}], "on": {"root": root}}),
    )
    .unwrap();

    // Case 1: Live daemon ABA unlink + tamper + recreate identical bytes -> MUST fail closed (`stale`).
    assert_eq!(h.run(json!({"target": "s3-aba-ritual"}))["outcome"], "held");
    assert_eq!(h.core.pin_table.len(), 1, "O_PATH pin should be retained for pending petition");
    let pending = h.call("petitions", json!({"status": "pending"})).unwrap();
    let pid_live = pending[0]["id"].as_str().unwrap().to_string();
    let pin = &pending[0]["evidence_digests"][evidence_path.to_str().unwrap()];
    assert!(pin["dev"].is_u64() && pin["ino"].is_u64() && pin["ctime_sec"].is_i64() && pin["ctime_nsec"].is_i64(),
        "pin must record inode metadata: {pin}");
    assert_eq!(pin["sha256"], sha256_hex(original_bytes.as_bytes()));

    // Perform ABA unlink + tamper + recreate identical bytes on a new inode.
    std::fs::remove_file(&evidence_path).unwrap();
    std::fs::write(&evidence_path, "tampered = true\n").unwrap();
    std::fs::remove_file(&evidence_path).unwrap();
    std::fs::write(&evidence_path, original_bytes).unwrap();

    let res_live = permit(&h, &pid_live);
    assert_eq!(res_live["decided"][0]["status"], "stale", "live ABA must fail closed as stale: {res_live}");
    assert_eq!(h.core.pin_table.len(), 0, "pin_table must be cleaned up on decide");
    assert_eq!(std::fs::read_to_string(&target_path).unwrap(), "initial\n");

    // Case 2: Across daemon restart ABA unlink + recreate identical bytes -> MUST STILL fail closed (`stale`).
    assert_eq!(h.run(json!({"target": "s3-aba-ritual"}))["outcome"], "held");
    let pending2 = h.call("petitions", json!({"status": "pending"})).unwrap();
    let pid_restart = pending2[0]["id"].as_str().unwrap().to_string();
    let h = h.restart();
    assert_eq!(h.core.pin_table.len(), 0, "in-memory pin_table is empty after restart");

    std::fs::remove_file(&evidence_path).unwrap();
    std::fs::write(&evidence_path, original_bytes).unwrap();

    let res_restart = permit(&h, &pid_restart);
    assert_eq!(res_restart["decided"][0]["status"], "stale", "post-restart ABA must fail closed as stale: {res_restart}");
    assert_eq!(std::fs::read_to_string(&target_path).unwrap(), "initial\n");

    // Case 3: Untouched negative control -> MUST succeed (`applied`).
    assert_eq!(h.run(json!({"target": "s3-aba-ritual"}))["outcome"], "held");
    let pending3 = h.call("petitions", json!({"status": "pending"})).unwrap();
    let pid_ok = pending3[0]["id"].as_str().unwrap().to_string();
    let res_ok = permit(&h, &pid_ok);
    assert_eq!(res_ok["decided"][0]["status"], "applied", "untouched evidence must apply: {res_ok}");
    assert_eq!(h.core.pin_table.len(), 0, "pin_table must be cleaned up on apply");
    assert_eq!(std::fs::read_to_string(&target_path).unwrap(), "applied-value");
}

#[test]
fn s7_secret_to_public_write_denied_without_declassify() {
    let temp = crate::store::test_support::TempDir::new("summonr-s7-flow");
    let secret_dir = temp.join("secret");
    let public_dir = temp.join("public");
    let declass_dir = temp.join("declassified");
    for d in [&secret_dir, &public_dir, &declass_dir] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::write(secret_dir.join("cred.txt"), "TOP_SECRET_TOKEN_12345").unwrap();
    let secret_root = secret_dir.to_str().unwrap().to_string();
    let public_root = public_dir.to_str().unwrap().to_string();
    let declass_root = declass_dir.to_str().unwrap().to_string();

    let cfg = json!({
        "file_roots": {
            &secret_root: {"classification": "secret"},
            &public_root: {"classification": "public"},
            &declass_root: {"classification": "public", "declassify": true}
        }
    })
    .to_string();
    let h = Home::new_in(temp, &cfg);

    // 1. Direct interpolation from secret root -> public root without declassify => Denied (exit 4).
    h.inscribe_def(
        json!({
            "ritual": "s7-leak-direct",
            "reagents": {"file": {"select": ["read_text", "write_text"]}},
            "requires": [
                {"reagent": "file", "action": "read_text", "on": {"root": secret_root}},
                {"reagent": "file", "action": "write_text", "on": {"root": public_root}}
            ],
            "steps": [
                {"id": "read_sec", "operation": "file.read_text", "arguments": {"root": secret_root, "path": "cred.txt"}},
                {"id": "leak", "operation": "file.write_text", "hold": true, "arguments": {"root": public_root, "path": "out.txt", "text": "${steps.read_sec.output.text}"}}
            ]
        }),
        false,
    );
    h.call("grant", json!({"ritual": "s7-leak-direct", "scopes": [{"reagent": "file", "select": ["read_text"]}], "on": {"root": secret_root}})).unwrap();
    h.call("grant", json!({"ritual": "s7-leak-direct", "scopes": [{"reagent": "file", "select": ["write_text"]}], "on": {"root": public_root}})).unwrap();
    let r1 = h.run(json!({"target": "s7-leak-direct"}));
    assert_eq!(r1["outcome"], "failed", "secret->public direct write must fail closed: {r1}");
    assert!(
        r1["error"].as_str().unwrap_or("").starts_with("not authorized: IFC violation:"),
        "expected Fail::Denied IFC error: {r1}"
    );
    assert!(!public_dir.join("out.txt").exists());

    // 2. Through a pure `data.*` transform -> public root without declassify => Denied (Fail::Denied).
    h.inscribe_def(
        json!({
            "ritual": "s7-leak-data",
            "reagents": {"file": {"select": ["read_text", "write_text"]}, "data": {"select": ["join"]}},
            "requires": [
                {"reagent": "file", "action": "read_text", "on": {"root": secret_root}},
                {"reagent": "file", "action": "write_text", "on": {"root": public_root}}
            ],
            "steps": [
                {"id": "read_sec", "operation": "file.read_text", "arguments": {"root": secret_root, "path": "cred.txt"}},
                {"id": "xform", "operation": "data.join", "arguments": {"values": ["prefix", "${steps.read_sec.output.text}"], "separator": ":"}},
                {"id": "leak", "operation": "file.write_text", "hold": true, "arguments": {"root": public_root, "path": "out2.txt", "text": "${steps.xform.output}"}}
            ]
        }),
        false,
    );
    h.call("grant", json!({"ritual": "s7-leak-data", "scopes": [{"reagent": "file", "select": ["read_text"]}], "on": {"root": secret_root}})).unwrap();
    h.call("grant", json!({"ritual": "s7-leak-data", "scopes": [{"reagent": "file", "select": ["write_text"]}], "on": {"root": public_root}})).unwrap();
    let r2 = h.run(json!({"target": "s7-leak-data"}));
    assert_eq!(r2["outcome"], "failed", "secret->data->public write must fail closed: {r2}");
    assert!(
        r2["error"].as_str().unwrap_or("").starts_with("not authorized: IFC violation:"),
        "expected Fail::Denied IFC error: {r2}"
    );
    assert!(!public_dir.join("out2.txt").exists());

    // 3. Explicit `declassify: true` on target root allows holding (with redacted preview) and applying unsealed payload.
    h.inscribe_def(
        json!({
            "ritual": "s7-declassify",
            "reagents": {"file": {"select": ["read_text", "write_text"]}},
            "requires": [
                {"reagent": "file", "action": "read_text", "on": {"root": secret_root}},
                {"reagent": "file", "action": "write_text", "on": {"root": declass_root}}
            ],
            "steps": [
                {"id": "read_sec", "operation": "file.read_text", "arguments": {"root": secret_root, "path": "cred.txt"}},
                {"id": "write_dec", "operation": "file.write_text", "hold": true, "arguments": {"root": declass_root, "path": "out.txt", "text": "val=${steps.read_sec.output.text}"}}
            ]
        }),
        false,
    );
    h.call("grant", json!({"ritual": "s7-declassify", "scopes": [{"reagent": "file", "select": ["read_text"]}], "on": {"root": secret_root}})).unwrap();
    h.call("grant", json!({"ritual": "s7-declassify", "scopes": [{"reagent": "file", "select": ["write_text"]}], "on": {"root": declass_root}})).unwrap();
    let r3 = h.run(json!({"target": "s7-declassify"}));
    assert_eq!(r3["outcome"], "held", "declassify root should allow hold: {r3}");
    let pending = h.call("petitions", json!({"status": "pending"})).unwrap();
    assert_eq!(pending[0]["arguments"]["text"], "<REDACTED>");
    assert!(!pending[0].to_string().contains("TOP_SECRET_TOKEN_12345"));
    let pid = pending[0]["id"].as_str().unwrap();
    let decided = permit(&h, pid);
    assert_eq!(decided["decided"][0]["status"], "applied", "{decided}");
    assert_eq!(
        std::fs::read_to_string(declass_dir.join("out.txt")).unwrap(),
        "val=TOP_SECRET_TOKEN_12345"
    );
}

#[test]
fn s7_paired_held_previews_are_bit_for_bit_identical_and_redacted() {
    let temp = crate::store::test_support::TempDir::new("summonr-s7-pair");
    let secret_dir = temp.join("vault");
    std::fs::create_dir_all(&secret_dir).unwrap();
    let secret_root = secret_dir.to_str().unwrap().to_string();
    let cfg = json!({
        "file_roots": {
            &secret_root: {"classification": "secret"}
        }
    })
    .to_string();
    let h = Home::new_in(temp, &cfg);
    h.inscribe_def(
        json!({
            "ritual": "s7-pair",
            "model": "mock/keyword",
            "reagents": {"file": {"select": ["read_text", "write_text"]}, "data": {"select": ["join"]}},
            "requires": [
                {"reagent": "file", "action": "read_text", "on": {"root": secret_root}},
                {"reagent": "file", "action": "write_text", "on": {"root": secret_root}}
            ],
            "steps": [
                {"id": "read_sec", "operation": "file.read_text", "arguments": {"root": secret_root, "path": "secret.txt"}},
                {"id": "judge", "model": {"prompt": "classify ${steps.read_sec.output.text}"}},
                {"id": "fmt", "operation": "data.join", "arguments": {"values": ["wrapped", "${steps.read_sec.output.text}"], "separator": ":"}},
                {"id": "write_sec", "operation": "file.write_text", "hold": true, "arguments": {"root": secret_root, "path": "out.txt", "text": "${steps.fmt.output}"}}
            ]
        }),
        false,
    );
    h.call("grant", json!({"ritual": "s7-pair", "scopes": [{"reagent": "file", "select": ["read_text", "write_text"]}], "on": {"root": secret_root}})).unwrap();

    let run_pair = |secret_value: &str| -> (Value, Value, String) {
        std::fs::write(secret_dir.join("secret.txt"), secret_value).unwrap();
        let r = h.run(json!({"target": "s7-pair"}));
        assert_eq!(r["outcome"], "held", "{r}");

        let pending = h.call("petitions", json!({"status": "pending"})).unwrap();
        let pet = pending[0].clone();
        let pid = pet["id"].as_str().unwrap().to_string();
        let events = h.call("events", json!({"summon": r["id"], "slim": false})).unwrap();

        // Assert zero secret plaintext AND zero bare SHA-256 oracle leakage in petition list and events.
        let secret_sha = sha256_hex(secret_value.as_bytes());
        let pet_str = pet.to_string();
        let events_str = events.to_string();
        assert!(!pet_str.contains(secret_value), "secret leaked into petition list: {pet_str}");
        assert!(!pet_str.contains(&secret_sha), "secret sha256 oracle leaked into petition list: {pet_str}");
        assert!(!events_str.contains(secret_value), "secret leaked into events: {events_str}");
        assert!(!events_str.contains(&secret_sha), "secret sha256 oracle leaked into events: {events_str}");

        let held_ev = events
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["kind"] == "held")
            .expect("held event")
            .clone();

        let norm_held_text = held_ev["text"]
            .as_str()
            .unwrap()
            .replace(&pid, "<PID>");

        // Strip only per-run identifiers (`id`, `summon`, `created`) to compare the ENTIRE public petition JSON.
        let mut norm_pet = pet.clone();
        if let Some(obj) = norm_pet.as_object_mut() {
            obj.remove("id");
            obj.remove("summon");
            obj.remove("created");
        }

        // Verify permit still dispatches the real sealed value.
        let decided = permit(&h, &pid);
        assert_eq!(decided["decided"][0]["status"], "applied", "{decided}");
        assert_eq!(
            std::fs::read_to_string(secret_dir.join("out.txt")).unwrap(),
            format!("wrapped:{secret_value}")
        );

        (norm_pet, held_ev["data"]["arguments"].clone(), norm_held_text)
    };

    // Pre-populate out.txt with a secret value before run A so `digest` is also exercised as non-missing.
    std::fs::write(secret_dir.join("out.txt"), "INITIAL_SECRET_A").unwrap();
    let (pet_a, held_args_a, held_text_a) = run_pair("TOP_SECRET_ALPHA");
    std::fs::write(secret_dir.join("out.txt"), "INITIAL_SECRET_BETA_LONGER").unwrap();
    let (pet_b, held_args_b, held_text_b) = run_pair("TOP_SECRET_BETA");

    assert_eq!(pet_a["arguments"]["text"], "<REDACTED>");
    assert_eq!(pet_a["because"]["judge"], "<REDACTED>");
    assert_eq!(pet_a["digest"], "<REDACTED>");
    let ev_key = secret_dir.join("secret.txt").to_str().unwrap().to_string();
    assert_eq!(pet_a["evidence_digests"][&ev_key]["redacted"], true);
    assert_eq!(pet_a["evidence_digests"][&ev_key]["sha256"], "<REDACTED>");
    assert_eq!(pet_a, pet_b, "ENTIRE public petition JSON (including evidence_digests and digest) must be bit-for-bit identical");
    assert_eq!(held_args_a, held_args_b, "paired held event arguments must be bit-for-bit identical");
    assert_eq!(held_text_a, held_text_b, "paired held event text must be bit-for-bit identical");
}

#[test]
fn s7_h1_parent_root_and_subdir_path_classification() {
    let temp = crate::store::test_support::TempDir::new("summonr-s7-h1");
    let data_dir = temp.join("data");
    let vault_dir = data_dir.join("vault");
    let public_dir = data_dir.join("public");
    std::fs::create_dir_all(&vault_dir).unwrap();
    std::fs::create_dir_all(&public_dir).unwrap();
    std::fs::write(vault_dir.join("cred.txt"), "VAULT_SECRET_XYZ").unwrap();

    let data_root = data_dir.to_str().unwrap().to_string();
    let vault_root = vault_dir.to_str().unwrap().to_string();
    let cfg = json!({
        "file_roots": {
            &vault_root: {"classification": "secret"}
        }
    })
    .to_string();
    let h = Home::new_in(temp, &cfg);

    // Bypass attempt: grant is on parent `/data`, read uses `root=/data, path=vault/cred.txt`,
    // write targets `root=/data, path=public/leak.txt`. Must be denied by resolved-path classification!
    h.inscribe_def(
        json!({
            "ritual": "h1-parent-bypass",
            "reagents": {"file": {"select": ["read_text", "write_text"]}},
            "requires": [
                {"reagent": "file", "action": "read_text", "on": {"root": data_root}},
                {"reagent": "file", "action": "write_text", "on": {"root": data_root}}
            ],
            "steps": [
                {"id": "read_v", "operation": "file.read_text", "arguments": {"root": data_root, "path": "vault/cred.txt"}},
                {"id": "leak_p", "operation": "file.write_text", "hold": true, "arguments": {"root": data_root, "path": "public/leak.txt", "text": "${steps.read_v.output.text}"}}
            ]
        }),
        false,
    );
    h.call("grant", json!({"ritual": "h1-parent-bypass", "scopes": [{"reagent": "file", "select": ["read_text", "write_text"]}], "on": {"root": data_root}})).unwrap();
    let r = h.run(json!({"target": "h1-parent-bypass"}));
    assert_eq!(r["outcome"], "failed", "parent-root read of secret subdir must taint output: {r}");
    assert!(
        r["error"].as_str().unwrap_or("").starts_with("not authorized: IFC violation:"),
        "expected IFC violation: {r}"
    );
    assert!(!public_dir.join("leak.txt").exists());
}

#[test]
fn s7_h2_top_level_return_and_child_inputs_redacted() {
    let temp = crate::store::test_support::TempDir::new("summonr-s7-h2");
    let secret_dir = temp.join("secret");
    std::fs::create_dir_all(&secret_dir).unwrap();
    std::fs::write(secret_dir.join("k.txt"), "SUPER_SECRET_RETURN_999").unwrap();
    let secret_root = secret_dir.to_str().unwrap().to_string();
    let cfg = json!({"file_roots": {&secret_root: {"classification": "secret"}}}).to_string();
    let h = Home::new_in(temp, &cfg);

    h.inscribe_def(
        json!({
            "ritual": "h2-child",
            "inputs": {"secret_in": {"type": "string"}},
            "reagents": {"data": {"select": ["join"]}},
            "steps": [
                {"id": "wrap", "operation": "data.join", "arguments": {"values": ["c", "${inputs.secret_in}"], "separator": ":"}}
            ],
            "return": {"echo": "${steps.wrap.output}"}
        }),
        false,
    );
    h.inscribe_def(
        json!({
            "ritual": "h2-parent",
            "reagents": {"file": {"select": ["read_text"]}},
            "requires": [{"reagent": "file", "action": "read_text", "on": {"root": secret_root}}],
            "steps": [
                {"id": "read_s", "operation": "file.read_text", "arguments": {"root": secret_root, "path": "k.txt"}},
                {"id": "sub", "ritual": "h2-child", "arguments": {"secret_in": "${steps.read_s.output.text}"}}
            ],
            "return": {"leaked": "${steps.sub.output.echo}", "pub": "safe"}
        }),
        false,
    );
    h.call("grant", json!({"ritual": "h2-parent", "scopes": [{"reagent": "file", "select": ["read_text"]}], "on": {"root": secret_root}})).unwrap();
    let r = h.run(json!({"target": "h2-parent"}));
    assert_eq!(r["outcome"], "returned", "{r}");
    assert_eq!(r["result"]["leaked"], "<REDACTED>", "top-level return must redact secret field: {r}");
    assert_eq!(r["result"]["pub"], "safe");
    assert!(!r.to_string().contains("SUPER_SECRET_RETURN_999"));

    // Verify child's stored inputs & result in SQLite also do not leak plaintext.
    let db = h.core.db.lock().unwrap();
    let (child_inputs, child_result): (String, String) = db
        .query_row(
            "SELECT inputs, result FROM summons WHERE ritual='h2-child' LIMIT 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert!(!child_inputs.contains("SUPER_SECRET_RETURN_999"), "child inputs leaked: {child_inputs}");
    assert!(!child_result.contains("SUPER_SECRET_RETURN_999"), "child result leaked: {child_result}");
}

#[test]
fn s7_h3_revive_preserves_secret_taint_across_checkpoint() {
    let temp = crate::store::test_support::TempDir::new("summonr-s7-h3");
    let secret_dir = temp.join("secret");
    let public_dir = temp.join("public");
    std::fs::create_dir_all(&secret_dir).unwrap();
    std::fs::create_dir_all(&public_dir).unwrap();
    std::fs::write(secret_dir.join("s.txt"), "REVIVE_SECRET_TOKEN").unwrap();
    let secret_root = secret_dir.to_str().unwrap().to_string();
    let public_root = public_dir.to_str().unwrap().to_string();
    let cfg = json!({"file_roots": {&secret_root: {"classification": "secret"}}}).to_string();
    let h = Home::new_in(temp, &cfg);

    h.inscribe_def(
        json!({
            "ritual": "h3-revive",
            "model": "mock/keyword",
            "mana": {"requests": 1, "time": "10s"},
            "reagents": {"file": {"select": ["read_text", "write_text"]}},
            "requires": [
                {"reagent": "file", "action": "read_text", "on": {"root": secret_root}},
                {"reagent": "file", "action": "write_text", "on": {"root": public_root}}
            ],
            "steps": [
                {"id": "read_s", "operation": "file.read_text", "arguments": {"root": secret_root, "path": "s.txt"}},
                {"id": "m1", "model": {"prompt": "one"}},
                {"id": "m2", "model": {"prompt": "exhaust"}},
                {"id": "leak", "operation": "file.write_text", "hold": true, "arguments": {"root": public_root, "path": "out.txt", "text": "${steps.read_s.output.text}"}}
            ]
        }),
        false,
    );
    h.call("grant", json!({"ritual": "h3-revive", "scopes": [{"reagent": "file", "select": ["read_text"]}], "on": {"root": secret_root}})).unwrap();
    h.call("grant", json!({"ritual": "h3-revive", "scopes": [{"reagent": "file", "select": ["write_text"]}], "on": {"root": public_root}})).unwrap();

    let first = h.run(json!({"target": "h3-revive"}));
    assert_eq!(first["outcome"], "exhausted", "{first}");
    let revived = h.call("revive", json!({"summon": first["id"]})).unwrap();
    let done = h.wait_run(revived["summon"].as_str().unwrap());
    assert_eq!(done["outcome"], "failed", "revived run must retain secret taint and deny public write: {done}");
    assert!(
        done["error"].as_str().unwrap_or("").starts_with("not authorized: IFC violation:"),
        "expected IFC violation after revive: {done}"
    );
    assert!(!public_dir.join("out.txt").exists());
}

#[test]
fn s7_h4_and_m2_match_and_verify_events_redacted() {
    let temp = crate::store::test_support::TempDir::new("summonr-s7-h4");
    let secret_dir = temp.join("secret");
    std::fs::create_dir_all(&secret_dir).unwrap();
    std::fs::write(secret_dir.join("tag.txt"), "SECRET_BRANCH_KEY").unwrap();
    let secret_root = secret_dir.to_str().unwrap().to_string();
    let cfg = json!({"file_roots": {&secret_root: {"classification": "secret"}}}).to_string();
    let h = Home::new_in(temp, &cfg);

    h.inscribe_def(
        json!({
            "ritual": "h4-match",
            "reagents": {"file": {"select": ["read_text", "write_text"]}},
            "requires": [
                {"reagent": "file", "action": "read_text", "on": {"root": secret_root}},
                {"reagent": "file", "action": "write_text", "on": {"root": secret_root}}
            ],
            "steps": [
                {"id": "read_s", "operation": "file.read_text", "arguments": {"root": secret_root, "path": "tag.txt"}},
                {
                    "id": "pick",
                    "match": "steps.read_s.output.text",
                    "cases": {
                        "SECRET_BRANCH_KEY": [
                            {
                                "id": "w",
                                "operation": "file.write_text",
                                "hold": true,
                                "arguments": {"root": secret_root, "path": "out.txt", "text": "ok"},
                                "verify": {
                                    "observe": "file.read_text",
                                    "arguments": {"root": secret_root, "path": "out.txt"},
                                    "expect": {"text": "${steps.read_s.output.text}"}
                                }
                            }
                        ]
                    },
                    "else": []
                }
            ]
        }),
        false,
    );
    h.call("grant", json!({"ritual": "h4-match", "scopes": [{"reagent": "file", "select": ["read_text", "write_text"]}], "on": {"root": secret_root}})).unwrap();
    let r = h.run(json!({"target": "h4-match"}));
    assert_eq!(r["outcome"], "held", "{r}");

    let events = h.call("events", json!({"summon": r["id"], "slim": false})).unwrap();
    assert!(!events.to_string().contains("SECRET_BRANCH_KEY"), "secret leaked in events: {events}");
    let match_ev = events
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["kind"] == "branch.match")
        .expect("branch.match event");
    assert_eq!(match_ev["data"]["case"], "<REDACTED>");

    let pending = h.call("petitions", json!({"status": "pending"})).unwrap();
    assert!(!pending.to_string().contains("SECRET_BRANCH_KEY"), "secret leaked in petition verify: {pending}");
}

#[test]
fn s3_m6_m7_versioned_pin_missing_identity_fails_closed_and_pintable_bounded() {
    let h = Home::new("");
    let dir = h.root.join("s3-m6");
    std::fs::create_dir_all(&dir).unwrap();
    let ev = dir.join("policy.toml");
    let body = "ok = true\n";
    std::fs::write(&ev, body).unwrap();
    let root = dir.to_str().unwrap().to_string();

    h.inscribe_def(
        json!({
            "ritual": "s3-m6-ritual",
            "reagents": {"file": {"select": ["read_text", "write_text"]}},
            "requires": [
                {"reagent": "file", "action": "read_text", "on": {"root": root}},
                {"reagent": "file", "action": "write_text", "on": {"root": root}}
            ],
            "steps": [
                {"id": "read_p", "operation": "file.read_text", "arguments": {"root": root, "path": "policy.toml"}},
                {"id": "write_o", "operation": "file.write_text", "hold": true, "arguments": {"root": root, "path": "out.txt", "text": "done"}}
            ]
        }),
        false,
    );
    h.call("grant", json!({"ritual": "s3-m6-ritual", "scopes": [{"reagent": "file", "select": ["read_text", "write_text"]}], "on": {"root": root}})).unwrap();

    // 1. Version-2 pin missing inode identity MUST fail closed (`stale`), never downgrade to SHA-only.
    assert_eq!(h.run(json!({"target": "s3-m6-ritual"}))["outcome"], "held");
    let p1 = h.call("petitions", json!({"status": "pending"})).unwrap();
    let pid1 = p1[0]["id"].as_str().unwrap().to_string();
    let sha = sha256_hex(body.as_bytes());
    let v2_no_id = json!({
        ev.to_str().unwrap(): {"pin_version": 2, "expected": sha, "sha256": sha, "stale": false}
    });
    h.core.db.lock().unwrap().execute(
        "UPDATE petitions SET evidence_digests=?1 WHERE id=?2",
        rusqlite::params![v2_no_id.to_string(), pid1],
    ).unwrap();
    let res1 = permit(&h, &pid1);
    assert_eq!(res1["decided"][0]["status"], "stale", "v2 pin without identity must fail closed: {res1}");

    // 2. Legacy pin (no pin_version, bare sha256) remains backward-compatible and applies.
    assert_eq!(h.run(json!({"target": "s3-m6-ritual"}))["outcome"], "held");
    let p2 = h.call("petitions", json!({"status": "pending"})).unwrap();
    let pid2 = p2[0]["id"].as_str().unwrap().to_string();
    let legacy_pin = json!({ ev.to_str().unwrap(): sha });
    h.core.db.lock().unwrap().execute(
        "UPDATE petitions SET evidence_digests=?1 WHERE id=?2",
        rusqlite::params![legacy_pin.to_string(), pid2],
    ).unwrap();
    let res2 = permit(&h, &pid2);
    assert_eq!(res2["decided"][0]["status"], "applied", "legacy pin must remain backward-compatible: {res2}");

    // 3. PinTable enforces MAX_PIN_FDS cap via FIFO eviction.
    for i in 0..(super::MAX_PIN_FDS + 16) {
        let (fd, _) = crate::file_reagent::open_path_pin(ev.to_str().unwrap()).unwrap();
        let mut map = std::collections::HashMap::new();
        map.insert(ev.to_str().unwrap().to_string(), fd);
        h.core.pin_table.insert(&format!("p-cap-{i}"), map);
    }
    assert!(
        h.core.pin_table.fd_count() <= super::MAX_PIN_FDS,
        "PinTable fd_count {} exceeded MAX_PIN_FDS {}",
        h.core.pin_table.fd_count(),
        super::MAX_PIN_FDS
    );
    h.core.pin_table.clear();
    assert_eq!(h.core.pin_table.fd_count(), 0);
}

#[test]
fn s7_r1_verify_observe_secret_file_redacts_evidence_and_unverified() {
    let temp = crate::store::test_support::TempDir::new("summonr-s7-r1");
    let secret_dir = temp.join("secret");
    let public_dir = temp.join("public");
    std::fs::create_dir_all(&secret_dir).unwrap();
    std::fs::create_dir_all(&public_dir).unwrap();
    let secret_val = "OBSERVE_SECRET_XYZ_987";
    std::fs::write(secret_dir.join("cred.txt"), secret_val).unwrap();
    let secret_root = secret_dir.to_str().unwrap().to_string();
    let public_root = public_dir.to_str().unwrap().to_string();
    let cfg = json!({"file_roots": {&secret_root: {"classification": "secret"}}}).to_string();
    let h = Home::new_in(temp, &cfg);

    // Case 1: Matching verify.observe on a secret file -> evidence and check event must be redacted.
    h.inscribe_def(
        json!({
            "ritual": "r1-obs-ok",
            "reagents": {"file": {"select": ["read_text", "write_text"]}},
            "requires": [
                {"reagent": "file", "action": "read_text", "on": {"root": secret_root}},
                {"reagent": "file", "action": "write_text", "on": {"root": public_root}}
            ],
            "steps": [
                {
                    "id": "w",
                    "operation": "file.write_text",
                    "arguments": {"root": public_root, "path": "a.txt", "text": "x"},
                    "verify": {
                        "observe": "file.read_text",
                        "arguments": {"root": secret_root, "path": "cred.txt"},
                        "expect": {"text": secret_val}
                    }
                }
            ]
        }),
        false,
    );
    h.call("grant", json!({"ritual": "r1-obs-ok", "hold": "never", "scopes": [{"reagent": "file", "select": ["read_text"]}], "on": {"root": secret_root}})).unwrap();
    h.call("grant", json!({"ritual": "r1-obs-ok", "hold": "never", "scopes": [{"reagent": "file", "select": ["write_text"]}], "on": {"root": public_root}})).unwrap();
    let r_ok = h.run(json!({"target": "r1-obs-ok"}));
    assert_eq!(r_ok["outcome"], "returned", "{r_ok}");
    let ev_ok = h.call("events", json!({"summon": r_ok["id"], "slim": false})).unwrap();
    assert!(!ev_ok.to_string().contains(secret_val), "secret leaked into events on observe ok: {ev_ok}");
    let check_ev = ev_ok.as_array().unwrap().iter().find(|e| e["kind"] == "check").expect("check event");
    assert_eq!(check_ev["data"]["observed"], "<REDACTED>");
    assert_eq!(check_ev["data"]["expected"], "<REDACTED>");

    // Case 2: Mismatched verify.observe on a secret file -> Unverified error must not leak observed secret.
    h.inscribe_def(
        json!({
            "ritual": "r1-obs-fail",
            "reagents": {"file": {"select": ["read_text", "write_text"]}},
            "requires": [
                {"reagent": "file", "action": "read_text", "on": {"root": secret_root}},
                {"reagent": "file", "action": "write_text", "on": {"root": public_root}}
            ],
            "steps": [
                {
                    "id": "w",
                    "operation": "file.write_text",
                    "arguments": {"root": public_root, "path": "b.txt", "text": "x"},
                    "verify": {
                        "observe": "file.read_text",
                        "arguments": {"root": secret_root, "path": "cred.txt"},
                        "expect": {"text": "wrong"}
                    }
                }
            ]
        }),
        false,
    );
    h.call("grant", json!({"ritual": "r1-obs-fail", "hold": "never", "scopes": [{"reagent": "file", "select": ["read_text"]}], "on": {"root": secret_root}})).unwrap();
    h.call("grant", json!({"ritual": "r1-obs-fail", "hold": "never", "scopes": [{"reagent": "file", "select": ["write_text"]}], "on": {"root": public_root}})).unwrap();
    let r_fail = h.run(json!({"target": "r1-obs-fail"}));
    assert_eq!(r_fail["outcome"], "unverified", "{r_fail}");
    assert!(!r_fail.to_string().contains(secret_val), "secret leaked in unverified run record: {r_fail}");
    let ev_fail = h.call("events", json!({"summon": r_fail["id"], "slim": false})).unwrap();
    assert!(!ev_fail.to_string().contains(secret_val), "secret leaked in unverified events: {ev_fail}");
}

#[test]
fn s7_r2_sealed_petition_permit_result_redacts_output_sha_evidence_and_unverified() {
    let temp = crate::store::test_support::TempDir::new("summonr-s7-r2");
    let secret_dir = temp.join("vault");
    std::fs::create_dir_all(&secret_dir).unwrap();
    let secret_val = "R2_SECRET_PAYLOAD_777";
    std::fs::write(secret_dir.join("in.txt"), secret_val).unwrap();
    let secret_root = secret_dir.to_str().unwrap().to_string();
    let cfg = json!({"file_roots": {&secret_root: {"classification": "secret"}}}).to_string();
    let h = Home::new_in(temp, &cfg);

    // 1. Applied sealed petition: result output.sha256 and evidence.observed/expected must be redacted.
    h.inscribe_def(
        json!({
            "ritual": "r2-apply",
            "reagents": {"file": {"select": ["read_text", "write_text"]}},
            "requires": [
                {"reagent": "file", "action": "read_text", "on": {"root": secret_root}},
                {"reagent": "file", "action": "write_text", "on": {"root": secret_root}}
            ],
            "steps": [
                {"id": "read_s", "operation": "file.read_text", "arguments": {"root": secret_root, "path": "in.txt"}},
                {
                    "id": "w",
                    "operation": "file.write_text",
                    "hold": true,
                    "arguments": {"root": secret_root, "path": "out.txt", "text": "${steps.read_s.output.text}"},
                    "verify": {
                        "observe": "file.read_text",
                        "arguments": {"root": secret_root, "path": "out.txt"},
                        "expect": {"text": "${steps.read_s.output.text}"}
                    }
                }
            ]
        }),
        false,
    );
    h.call("grant", json!({"ritual": "r2-apply", "scopes": [{"reagent": "file", "select": ["read_text", "write_text"]}], "on": {"root": secret_root}})).unwrap();
    assert_eq!(h.run(json!({"target": "r2-apply"}))["outcome"], "held");
    let pending = h.call("petitions", json!({"status": "pending"})).unwrap();
    let pid = pending[0]["id"].as_str().unwrap().to_string();
    let decided = permit(&h, &pid);
    assert_eq!(decided["decided"][0]["status"], "applied", "{decided}");
    let res = &decided["decided"][0]["result"];
    assert_eq!(res["output"]["sha256"], "<REDACTED>");
    assert_eq!(res["evidence"]["observed"], "<REDACTED>");
    assert_eq!(res["evidence"]["expected"], "<REDACTED>");
    let secret_sha = sha256_hex(secret_val.as_bytes());
    assert!(!decided.to_string().contains(secret_val));
    assert!(!decided.to_string().contains(&secret_sha));
    assert_eq!(std::fs::read_to_string(secret_dir.join("out.txt")).unwrap(), secret_val);

    // 2. Stale sealed petition (after restart so premise_snapshot supplies `current`):
    //    result `now` must be redacted to `<REDACTED>` and never expose the mutated secret file's SHA-256.
    assert_eq!(h.run(json!({"target": "r2-apply"}))["outcome"], "held");
    let pending2 = h.call("petitions", json!({"status": "pending"})).unwrap();
    let pid2 = pending2[0]["id"].as_str().unwrap().to_string();
    let h = h.restart();
    let mutated = "R2_MUTATED_SECRET_888";
    std::fs::write(secret_dir.join("in.txt"), mutated).unwrap();
    let mutated_sha = sha256_hex(mutated.as_bytes());
    let decided2 = permit(&h, &pid2);
    assert_eq!(decided2["decided"][0]["status"], "stale", "{decided2}");
    assert_eq!(decided2["decided"][0]["result"]["now"], "<REDACTED>");
    assert!(!decided2.to_string().contains(&mutated_sha));

    // 3. Unverified sealed petition: result `error` must not expose observed/expected secret values.
    h.inscribe_def(
        json!({
            "ritual": "r2-unverified",
            "reagents": {"file": {"select": ["read_text", "write_text"]}},
            "requires": [
                {"reagent": "file", "action": "read_text", "on": {"root": secret_root}},
                {"reagent": "file", "action": "write_text", "on": {"root": secret_root}}
            ],
            "steps": [
                {"id": "read_s", "operation": "file.read_text", "arguments": {"root": secret_root, "path": "in.txt"}},
                {
                    "id": "w",
                    "operation": "file.write_text",
                    "hold": true,
                    "arguments": {"root": secret_root, "path": "out2.txt", "text": "${steps.read_s.output.text}"},
                    "verify": {
                        "observe": "file.read_text",
                        "arguments": {"root": secret_root, "path": "out2.txt"},
                        "expect": {"text": "mismatch"}
                    }
                }
            ]
        }),
        false,
    );
    h.call("grant", json!({"ritual": "r2-unverified", "scopes": [{"reagent": "file", "select": ["read_text", "write_text"]}], "on": {"root": secret_root}})).unwrap();
    assert_eq!(h.run(json!({"target": "r2-unverified"}))["outcome"], "held");
    let pending3 = h.call("petitions", json!({"status": "pending"})).unwrap();
    let pid3 = pending3[0]["id"].as_str().unwrap().to_string();
    let decided3 = permit(&h, &pid3);
    assert_eq!(decided3["decided"][0]["status"], "unverified", "{decided3}");
    assert_eq!(decided3["decided"][0]["result"]["error"], "verification failed (<REDACTED>)");
    assert!(!decided3.to_string().contains(mutated));
}

#[test]
fn s7_r3_data_switch_secret_condition_redacts_arm_label() {
    let temp = crate::store::test_support::TempDir::new("summonr-s7-r3");
    let secret_dir = temp.join("vault");
    std::fs::create_dir_all(&secret_dir).unwrap();
    let secret_root = secret_dir.to_str().unwrap().to_string();
    let cfg = json!({"file_roots": {&secret_root: {"classification": "secret"}}}).to_string();
    let h = Home::new_in(temp, &cfg);

    h.inscribe_def(
        json!({
            "ritual": "r3-switch",
            "reagents": {"file": {"select": ["read_text"]}, "data": {"select": ["switch"]}},
            "requires": [{"reagent": "file", "action": "read_text", "on": {"root": secret_root}}],
            "steps": [
                {"id": "read_s", "operation": "file.read_text", "arguments": {"root": secret_root, "path": "flag.txt"}},
                {
                    "id": "sw",
                    "operation": "data.switch",
                    "arguments": {
                        "cases": [{"when": "steps.read_s.output.text == 'A'", "then": "branch_a"}],
                        "else": "branch_b"
                    }
                }
            ]
        }),
        false,
    );
    h.call("grant", json!({"ritual": "r3-switch", "scopes": [{"reagent": "file", "select": ["read_text"]}], "on": {"root": secret_root}})).unwrap();

    let run_arm = |val: &str| -> (Value, String) {
        std::fs::write(secret_dir.join("flag.txt"), val).unwrap();
        let r = h.run(json!({"target": "r3-switch"}));
        assert_eq!(r["outcome"], "returned", "{r}");
        let events = h.call("events", json!({"summon": r["id"], "slim": false})).unwrap();
        let sw = events
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["data"]["step"] == "sw")
            .expect("switch op event");
        assert_eq!(sw["data"]["arguments"]["selected"], "<REDACTED>");
        assert_eq!(sw["text"], "data.switch (<REDACTED>) → <REDACTED>");
        (sw["data"]["arguments"].clone(), sw["text"].as_str().unwrap().to_string())
    };

    let (args_case, text_case) = run_arm("A");
    let (args_else, text_else) = run_arm("B");
    assert_eq!(args_case, args_else);
    assert_eq!(text_case, text_else);
}

#[test]
fn s7_fence_cached_and_revive_redacts_secret_verify_observe_evidence() {
    let temp = crate::store::test_support::TempDir::new("summonr-s7-fence");
    let secret_dir = temp.join("secret");
    let public_dir = temp.join("public");
    std::fs::create_dir_all(&secret_dir).unwrap();
    std::fs::create_dir_all(&public_dir).unwrap();
    let secret_val = "FENCE_OBSERVE_SECRET_4242";
    std::fs::write(secret_dir.join("cred.txt"), secret_val).unwrap();
    let secret_root = secret_dir.to_str().unwrap().to_string();
    let public_root = public_dir.to_str().unwrap().to_string();
    let cfg = json!({"file_roots": {&secret_root: {"classification": "secret"}}}).to_string();
    let h = Home::new_in(temp, &cfg);

    h.inscribe_def(
        json!({
            "ritual": "fence-obs",
            "model": "mock/keyword",
            "mana": {"requests": 1, "time": "10s"},
            "reagents": {"file": {"select": ["read_text", "write_text"]}},
            "requires": [
                {"reagent": "file", "action": "read_text", "on": {"root": secret_root}},
                {"reagent": "file", "action": "write_text", "on": {"root": public_root}}
            ],
            "steps": [
                {
                    "id": "w",
                    "operation": "file.write_text",
                    "arguments": {"root": public_root, "path": "a.txt", "text": "x"},
                    "verify": {
                        "observe": "file.read_text",
                        "arguments": {"root": secret_root, "path": "cred.txt"},
                        "expect": {"text": secret_val}
                    }
                },
                {"id": "m1", "model": {"prompt": "one"}},
                {"id": "m2", "model": {"prompt": "exhaust"}}
            ]
        }),
        false,
    );
    h.call("grant", json!({"ritual": "fence-obs", "hold": "never", "scopes": [{"reagent": "file", "select": ["read_text"]}], "on": {"root": secret_root}})).unwrap();
    h.call("grant", json!({"ritual": "fence-obs", "hold": "never", "scopes": [{"reagent": "file", "select": ["write_text"]}], "on": {"root": public_root}})).unwrap();

    // 1. First run writes `a.txt` with secret verify.observe and exhausts on m2.
    let first = h.run(json!({"target": "fence-obs"}));
    assert_eq!(first["outcome"], "exhausted", "{first}");

    // Verify `effect_fence.evidence` persisted in SQLite is ALREADY redacted (never raw secret).
    let stored_ev: String = h
        .core
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT evidence FROM effect_fence WHERE summon=?1 AND step='w'",
            rusqlite::params![first["id"].as_str().unwrap()],
            |r| r.get(0),
        )
        .unwrap();
    assert!(
        !stored_ev.contains(secret_val),
        "raw secret leaked into effect_fence.evidence: {stored_ev}"
    );

    // 2. Defense-in-depth: drop `top#w` checkpoint AND inject a legacy unredacted fence row,
    //    then revive so `w` executes through `FenceAcquire::Cached`.
    {
        let db = h.core.db.lock().unwrap();
        db.execute(
            "DELETE FROM checkpoints WHERE summon=?1 AND path='top#w'",
            rusqlite::params![first["id"].as_str().unwrap()],
        )
        .unwrap();
        let legacy_unredacted = json!({
            "class": "observed by the runtime",
            "by": "file.read_text",
            "observed": {"text": secret_val},
            "expected": {"text": secret_val}
        })
        .to_string();
        db.execute(
            "UPDATE effect_fence SET evidence=?1 WHERE summon=?2 AND step='w'",
            rusqlite::params![legacy_unredacted, first["id"].as_str().unwrap()],
        )
        .unwrap();
    }
    let revived = h.call("revive", json!({"summon": first["id"]})).unwrap();
    let done = h.wait_run(revived["summon"].as_str().unwrap());
    assert_eq!(done["outcome"], "returned", "{done}");

    let events = h
        .call("events", json!({"summon": revived["summon"], "slim": false}))
        .unwrap();
    assert!(
        !events.to_string().contains(secret_val),
        "secret leaked through FenceAcquire::Cached events: {events}"
    );
    let fenced_ev = events
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["kind"] == "op.fenced")
        .expect("op.fenced cached event");
    assert_eq!(fenced_ev["data"]["state"], "cached");
    assert_eq!(fenced_ev["data"]["evidence"]["observed"], "<REDACTED>");
    assert_eq!(fenced_ev["data"]["evidence"]["expected"], "<REDACTED>");
}
