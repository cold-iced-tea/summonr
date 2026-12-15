    use super::*;
    use crate::git_fixture::{commit, dirty, fixture, fixture_at, sh, Fixture};
    use crate::reagents::proc::{run_bounded_as, run_bounded_kept};
    use serde_json::json;
    use std::collections::HashSet;
    use std::process::Command;
    use std::sync::Mutex;
    use std::time::Duration;

    fn grants_all() -> Vec<crate::ritual::Grant> {
        TOOLS.iter().map(|t| reagent::need("git", t.name, &[], &[])).collect()
    }

    fn git_available() -> bool {
        matches!(
            Command::new("git").arg("--version").output(),
            Ok(out) if out.status.success()
        )
    }

    fn call(f: &Fixture, tool: &str, args: Value) -> Result<Value, Fail> {
        let grants = grants_all();
        let selected = Mutex::new(HashSet::new());
        let auth = Authority { grants: &grants, deadline: None, on_item: None, selected: &selected, expected_digest: None, config: Some(&f.cfg) , summon_id: None, floor: None };
        Git.call(None, tool, &args, &auth)
    }

    #[test]
    fn status_reports_clean_and_changed() {
        let f = fixture();
        let s = call(&f, "status", json!({"repo": "demo"})).unwrap();
        assert_eq!(s["branch"], "master");
        assert_eq!(s["clean"], true);
        dirty(&f.main(), "a.txt");
        let s = call(&f, "status", json!({"repo": "demo"})).unwrap();
        assert_eq!(s["clean"], false);
        assert_eq!(s["changed"], json!(["a.txt"]));
        let wt = call(&f, "status", json!({"repo": "demo", "worktree": f.feature().to_str().unwrap()})).unwrap();
        assert_eq!(wt["branch"], "feature");
        assert_eq!(wt["clean"], true);
    }

    #[test]
    fn status_refuses_a_worktree_it_does_not_list() {
        let f = fixture();
        let e = call(&f, "status", json!({"repo": "demo", "worktree": "/tmp"})).unwrap_err();
        assert!(matches!(e, Fail::Denied(_)), "{e:?}");
    }

    #[test]
    fn ahead_behind_counts() {
        let f = fixture();
        let ab = call(&f, "ahead_behind", json!({"repo": "demo", "from": "master", "to": "feature"})).unwrap();
        assert_eq!((ab["ahead"].as_i64(), ab["behind"].as_i64()), (Some(0), Some(1)));
    }

    #[test]
    fn merged_detects_containment() {
        let f = fixture();
        assert_eq!(call(&f, "merged", json!({"repo": "demo", "branch": "feature"})).unwrap()["merged"], false);
        sh(&f.main(), &["merge", "-q", "--ff-only", "feature"]);
        assert_eq!(call(&f, "merged", json!({"repo": "demo", "branch": "feature"})).unwrap()["merged"], true);
    }

    #[test]
    fn head_and_remote_head() {
        let f = fixture();
        let local = call(&f, "head", json!({"repo": "demo", "ref": "master"})).unwrap();
        assert_eq!(local["commit"].as_str().unwrap().len(), 40);
        let remote = call(&f, "remote_head", json!({"repo": "demo", "branch": "master"})).unwrap();
        assert_eq!(remote["commit"], local["commit"]);
        assert_eq!(call(&f, "remote_head", json!({"repo": "demo", "branch": "feature"})).unwrap()["commit"], Value::Null);
    }

    #[test]
    fn worktrees_lists_main_and_feature() {
        let f = fixture();
        let list = call(&f, "worktrees", json!({"repo": "demo"})).unwrap();
        let list = list.as_array().unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0]["main"], true);
        assert_eq!(list[0]["branch"], "master");
        assert_eq!(list[1]["main"], false);
        assert_eq!(list[1]["branch"], "feature");
        assert_eq!(list[1]["clean"], true);
    }

    #[test]
    fn branches_marks_merged_and_current() {
        let f = fixture();
        let b = call(&f, "branches", json!({"repo": "demo"})).unwrap();
        let by = |n: &str| b.as_array().unwrap().iter().find(|x| x["name"] == n).unwrap().clone();
        assert_eq!(by("master")["current"], true);
        assert_eq!(by("feature")["merged"], false);
    }

    #[test]
    fn repos_lists_configured_names() {
        let f = fixture();
        assert_eq!(call(&f, "repos", json!({})).unwrap(), json!(["demo"]));
    }

    #[test]
    fn unknown_repo_is_denied() {
        let f = fixture();
        assert!(matches!(call(&f, "status", json!({"repo": "nope"})), Err(Fail::Denied(_))));
    }

    #[test]
    fn bad_names_refused() {
        let f = fixture();
        for bad in ["-delete", "../x", "a b", "a..b", "x.lock", "@{u}", "x/", ""] {
            assert!(call(&f, "merged", json!({"repo": "demo", "branch": bad})).is_err(), "{bad}");
            assert!(valid_ref_name(bad).is_err(), "{bad}");
        }
        assert!(valid_ref_name("feature/one-2").is_ok());
    }

    #[test]
    fn paths_with_spaces_and_unicode_work() {
        let f = fixture_at("with space/ü");
        assert_eq!(call(&f, "status", json!({"repo": "demo"})).unwrap()["clean"], true);
        assert_eq!(call(&f, "worktrees", json!({"repo": "demo"})).unwrap().as_array().unwrap().len(), 2);
    }

    #[test]
    fn fetch_changes_no_local_branch() {
        let f = fixture();
        let before = sh(&f.main(), &["rev-parse", "master"]);
        // Someone else pushes to origin.
        let other = f.root.join("other");
        sh(&f.root, &["clone", "-q", "origin.git", "other"]);
        commit(&other, "c.txt", "three");
        sh(&other, &["push", "-q", "origin", "master"]);
        assert_eq!(call(&f, "fetch", json!({"repo": "demo"})).unwrap()["fetched"], true);
        assert_eq!(sh(&f.main(), &["rev-parse", "master"]), before, "local master untouched");
        let ab = call(&f, "ahead_behind", json!({"repo": "demo", "from": "master", "to": "origin/master"})).unwrap();
        assert_eq!(ab["behind"], 1);
    }

    // ------------------------------------------------------------- writes

    #[test]
    fn merge_ff_fast_forwards() {
        let f = fixture();
        let out = call(&f, "merge_ff", json!({"repo": "demo", "branch": "feature"})).unwrap();
        assert_eq!(out["commit"], sh(&f.feature(), &["rev-parse", "HEAD"]).as_str());
        assert_eq!(sh(&f.main(), &["rev-parse", "master"]), sh(&f.feature(), &["rev-parse", "HEAD"]));
    }

    #[test]
    fn merge_ff_refuses_non_ff() {
        let f = fixture();
        commit(&f.main(), "m.txt", "diverge");
        let before = sh(&f.main(), &["rev-parse", "master"]);
        let e = call(&f, "merge_ff", json!({"repo": "demo", "branch": "feature"})).unwrap_err();
        assert!(e.message().contains("does not fast-forward"), "{}", e.message());
        assert_eq!(sh(&f.main(), &["rev-parse", "master"]), before);
    }

    #[test]
    fn merge_ff_refuses_dirty_main() {
        let f = fixture();
        dirty(&f.main(), "a.txt");
        let e = call(&f, "merge_ff", json!({"repo": "demo", "branch": "feature"})).unwrap_err();
        assert!(e.message().contains("uncommitted changes") && e.message().contains("a.txt"), "{}", e.message());
        assert_eq!(std::fs::read_to_string(f.main().join("a.txt")).unwrap(), "uncommitted work");
    }

    #[test]
    fn push_updates_remote() {
        let f = fixture();
        call(&f, "merge_ff", json!({"repo": "demo", "branch": "feature"})).unwrap();
        let out = call(&f, "push", json!({"repo": "demo", "branch": "master"})).unwrap();
        assert_eq!(call(&f, "remote_head", json!({"repo": "demo", "branch": "master"})).unwrap()["commit"], out["commit"]);
    }

    #[test]
    fn push_rejected_by_hook_is_failed() {
        let f = fixture();
        let hook = f.origin().join("hooks/pre-receive");
        crate::util::write_executable(&hook, "#!/bin/sh\necho 'protected branch' >&2\nexit 1\n");
        // Round 7 Local-path remotes ruling: a local bare origin with ANY
        // executable hook refuses before push/merge runs the remote hook.
        let e = call(&f, "merge_ff", json!({"repo": "demo", "branch": "feature"})).unwrap_err();
        assert!(matches!(e, Fail::Invalid(_) | Fail::Failed(_)), "{e:?}");
        assert!(e.message().contains("pre-receive"), "{e:?}");
    }

    #[test]
    fn delete_branch_refuses_unmerged_and_trunk() {
        let f = fixture();
        assert!(call(&f, "delete_branch", json!({"repo": "demo", "branch": "master"})).unwrap_err().message().contains("trunk"));
        sh(&f.main(), &["branch", "loose", "master"]);
        sh(&f.main(), &["worktree", "add", "-q", "../wt-loose", "loose"]);
        commit(&f.root.join("wt-loose"), "l.txt", "unmerged");
        sh(&f.main(), &["worktree", "remove", "../wt-loose"]);
        assert!(call(&f, "delete_branch", json!({"repo": "demo", "branch": "loose"})).unwrap_err().message().contains("not fully merged"));
        sh(&f.main(), &["branch", "done", "master"]);
        assert_eq!(call(&f, "delete_branch", json!({"repo": "demo", "branch": "done"})).unwrap()["deleted"], "done");
    }

    #[test]
    fn delete_branch_accepts_branch_merged_into_remote_trunk() {
        let f = fixture();
        // Push feature, merge it into bare remote's master without advancing local master.
        call(&f, "push", json!({"repo": "demo", "branch": "feature"})).unwrap();
        let tip = sh(&f.feature(), &["rev-parse", "HEAD"]);
        sh(&f.origin(), &["update-ref", "refs/heads/master", &tip]);
        call(&f, "fetch", json!({"repo": "demo"})).unwrap();
        let path = f.feature().to_string_lossy().into_owned();
        call(&f, "remove_worktree", json!({"repo": "demo", "path": path})).unwrap();
        // Local master is still behind origin/master, yet feature is merged into origin/master.
        let out = call(&f, "delete_branch", json!({"repo": "demo", "branch": "feature"})).unwrap();
        assert_eq!(out["deleted"], "feature");
        assert_eq!(call(&f, "branch_exists", json!({"repo": "demo", "branch": "feature"})).unwrap()["exists"], false);
    }

    #[test]
    fn delete_remote_branch_refuses_trunk_and_unmerged_and_deletes_merged() {
        let f = fixture();
        // Refuses trunk.
        let err = call(&f, "delete_remote_branch", json!({"repo": "demo", "branch": "master"})).unwrap_err();
        assert!(err.message().contains("trunk"), "{}", err.message());

        // Refuses an unmerged remote branch.
        call(&f, "push", json!({"repo": "demo", "branch": "feature"})).unwrap();
        let err = call(&f, "delete_remote_branch", json!({"repo": "demo", "branch": "feature"})).unwrap_err();
        assert!(err.message().contains("not fully merged"), "{}", err.message());
        assert!(call(&f, "remote_head", json!({"repo": "demo", "branch": "feature"})).unwrap()["commit"].is_string());

        // Once merged into remote trunk and fetched, deletes the remote branch.
        let tip = sh(&f.feature(), &["rev-parse", "HEAD"]);
        sh(&f.origin(), &["update-ref", "refs/heads/master", &tip]);
        call(&f, "fetch", json!({"repo": "demo"})).unwrap();
        let out = call(&f, "delete_remote_branch", json!({"repo": "demo", "branch": "feature"})).unwrap();
        assert_eq!(out, json!({"deleted": "feature", "remote": "origin", "existed": true}));
        assert_eq!(call(&f, "remote_head", json!({"repo": "demo", "branch": "feature"})).unwrap()["commit"], Value::Null);

        // Calling again when already absent succeeds cleanly with existed: false.
        let again = call(&f, "delete_remote_branch", json!({"repo": "demo", "branch": "feature"})).unwrap();
        assert_eq!(again, json!({"deleted": "feature", "remote": "origin", "existed": false}));
    }

    #[test]
    fn delete_remote_branch_enforces_target_digest_binding_and_lease() {
        let f = fixture();
        call(&f, "push", json!({"repo": "demo", "branch": "feature"})).unwrap();
        let merged_tip = sh(&f.feature(), &["rev-parse", "HEAD"]);
        sh(&f.origin(), &["update-ref", "refs/heads/master", &merged_tip]);
        call(&f, "fetch", json!({"repo": "demo"})).unwrap();

        // 1. target_digest binds to the remote branch SHA.
        let digest = Git
            .target_digest(
                None,
                Some(&f.cfg),
                "delete_remote_branch",
                &json!({"repo": "demo", "branch": "feature"}),
                None,
            )
            .unwrap()
            .expect("delete_remote_branch must produce a target_digest");
        assert_eq!(digest, merged_tip);

        // 2. Simulate a concurrent push advancing the remote branch after petition binding.
        dirty(&f.feature(), "concurrent.txt");
        sh(&f.feature(), &["add", "concurrent.txt"]);
        sh(&f.feature(), &["commit", "-m", "feat: concurrent commit"]);
        call(&f, "push", json!({"repo": "demo", "branch": "feature"})).unwrap();
        let new_tip = sh(&f.feature(), &["rev-parse", "HEAD"]);
        assert_ne!(new_tip, merged_tip);

        // Even if remote trunk were also advanced, the stale bound digest must fail closed.
        let grants = grants_all();
        let selected = Mutex::new(HashSet::new());
        let bound_auth = Authority {
            grants: &grants,
            deadline: None,
            on_item: None,
            selected: &selected,
            expected_digest: Some(&merged_tip),
            config: Some(&f.cfg),
            summon_id: None,
            floor: None,
        };
        let err = Git
            .call(
                None,
                "delete_remote_branch",
                &json!({"repo": "demo", "branch": "feature"}),
                &bound_auth,
            )
            .unwrap_err();
        assert!(
            err.message().contains("changed after its petition was filed"),
            "unexpected error: {}",
            err.message()
        );
        // The remote branch and its new commit must still exist untouched.
        assert_eq!(
            call(&f, "remote_head", json!({"repo": "demo", "branch": "feature"})).unwrap()["commit"],
            json!(new_tip)
        );
    }

    #[test]
    fn remove_worktree_refuses_dirty_and_main() {
        let f = fixture();
        let main = f.main().to_string_lossy().into_owned();
        assert!(call(&f, "remove_worktree", json!({"repo": "demo", "path": main})).unwrap_err().message().contains("main checkout"));
        dirty(&f.feature(), "b.txt");
        let path = f.feature().to_string_lossy().into_owned();
        assert!(call(&f, "remove_worktree", json!({"repo": "demo", "path": path})).unwrap_err().message().contains("uncommitted changes"));
        assert_eq!(std::fs::read_to_string(f.feature().join("b.txt")).unwrap(), "uncommitted work");
        sh(&f.feature(), &["checkout", "--", "b.txt"]);
        call(&f, "remove_worktree", json!({"repo": "demo", "path": path})).unwrap();
        assert!(!f.feature().exists());
    }

    #[test]
    fn no_forbidden_flags_in_source() {
        let src = include_str!("git_reagent.rs");
        let code = &src[..src.find("#[cfg(test)]").unwrap_or(src.len())];
        // As git arguments; `"clean"` alone is also a JSON field name, so the
        // `clean` command is matched where it would start a git call.
        for bad in ["\"--force\"", "\"-f\"", "\"-D\"", "\"reset\"", "\"stash\"", "&[\"clean\"", "\"rebase\"", "\"switch\"", "\"checkout\""] {
            assert!(!code.contains(bad), "forbidden {bad} in git_reagent.rs");
        }
    }


    // ------------------------------------------------------ final-review fixes

    fn ignore(path: &std::path::Path, pattern: &str) {
        let mut text = std::fs::read_to_string(path.join(".git/info/exclude")).unwrap_or_default();
        text.push_str(pattern);
        text.push('\n');
        std::fs::create_dir_all(path.join(".git/info")).unwrap();
        std::fs::write(path.join(".git/info/exclude"), text).unwrap();
    }

    #[test]
    fn merge_ff_refuses_to_overwrite_an_ignored_file() {
        let f = fixture();
        // The branch commits `.env`; the main checkout has its own, ignored one.
        commit(&f.feature(), ".env", "from the branch");
        ignore(&f.main(), ".env");
        std::fs::write(f.main().join(".env"), "SECRET").unwrap();
        let e = call(&f, "merge_ff", json!({"repo": "demo", "branch": "feature"})).unwrap_err();
        assert!(e.message().contains(".env"), "{}", e.message());
        assert_eq!(std::fs::read_to_string(f.main().join(".env")).unwrap(), "SECRET");
    }

    #[test]
    fn merge_ff_merges_only_the_expected_commit() {
        let f = fixture();
        let tested = sh(&f.feature(), &["rev-parse", "HEAD"]);
        commit(&f.feature(), "late.txt", "after the tests");
        let e = call(&f, "merge_ff", json!({"repo": "demo", "branch": "feature", "expect": tested})).unwrap_err();
        assert!(e.message().contains("moved"), "{}", e.message());
        let now = sh(&f.feature(), &["rev-parse", "HEAD"]);
        let ok = call(&f, "merge_ff", json!({"repo": "demo", "branch": "feature", "expect": now})).unwrap();
        assert_eq!(ok["commit"], now.as_str());
    }

    #[test]
    fn remove_worktree_keeps_ignored_files_unless_disposable() {
        let mut f = fixture();
        ignore(&f.main(), ".env.local");
        ignore(&f.main(), "target/");
        std::fs::write(f.feature().join(".env.local"), "notes").unwrap();
        let path = f.feature().to_string_lossy().into_owned();
        let e = call(&f, "remove_worktree", json!({"repo": "demo", "path": path})).unwrap_err();
        assert!(e.message().contains(".env.local"), "{}", e.message());
        assert!(f.feature().join(".env.local").exists());
        let plan = call(&f, "cleanup_plan", json!({"repo": "demo"})).unwrap();
        assert_eq!(plan["worktrees"][0]["action"], "keep", "{plan}");
        // Build output the owner lists as disposable doesn't block removal.
        std::fs::remove_file(f.feature().join(".env.local")).unwrap();
        std::fs::create_dir_all(f.feature().join("target/debug")).unwrap();
        std::fs::write(f.feature().join("target/debug/x"), "build").unwrap();
        assert!(call(&f, "remove_worktree", json!({"repo": "demo", "path": path})).is_err(), "target/ isn't disposable yet");
        f.cfg.repos.get_mut("demo").unwrap().disposable = vec!["target/".into()];
        sh(&f.main(), &["merge", "-q", "--ff-only", "feature"]);
        call(&f, "remove_worktree", json!({"repo": "demo", "path": path})).unwrap();
        assert!(!f.feature().exists());
    }

    #[test]
    fn cleanup_plan_respects_nested_disposable_paths_and_path_boundaries() {
        let mut f = fixture();
        ignore(&f.main(), "book/build/");
        ignore(&f.main(), "book/build-notes.txt");
        sh(&f.main(), &["merge", "-q", "--ff-only", "feature"]);

        std::fs::create_dir_all(f.feature().join("book/build")).unwrap();
        std::fs::write(f.feature().join("book/build/index.html"), "<html>").unwrap();

        // Default disposable is empty: book/build keeps the merged worktree.
        let plan0 = call(&f, "cleanup_plan", json!({"repo": "demo"})).unwrap();
        assert_eq!(plan0["worktrees"][0]["action"], "keep", "{plan0}");
        assert!(plan0["worktrees"][0]["reason"].as_str().unwrap().contains("book/build"), "{plan0}");

        // Listed as disposable: merged worktree with only book/build is removable.
        f.cfg.repos.get_mut("demo").unwrap().disposable = vec!["book/build".into(), "target".into()];
        let plan1 = call(&f, "cleanup_plan", json!({"repo": "demo"})).unwrap();
        assert_eq!(plan1["worktrees"][0]["action"], "remove", "{plan1}");

        // A sibling path sharing the string prefix (book/build-notes.txt) is NOT disposable.
        std::fs::write(f.feature().join("book/build-notes.txt"), "keep me").unwrap();
        let plan2 = call(&f, "cleanup_plan", json!({"repo": "demo"})).unwrap();
        assert_eq!(plan2["worktrees"][0]["action"], "keep", "{plan2}");
        assert!(plan2["worktrees"][0]["reason"].as_str().unwrap().contains("book/build-notes.txt"), "{plan2}");

        // Removing the non-disposable file lets remove_worktree succeed even with book/build present.
        std::fs::remove_file(f.feature().join("book/build-notes.txt")).unwrap();
        let path = f.feature().to_string_lossy().into_owned();
        call(&f, "remove_worktree", json!({"repo": "demo", "path": path})).unwrap();
        assert!(!f.feature().exists());
    }

    #[test]
    fn prunable_and_locked_worktrees_are_reported_and_kept() {
        let f = fixture();
        sh(&f.main(), &["worktree", "add", "-q", "-b", "gone", "../wt-gone"]);
        std::fs::remove_dir_all(f.root.join("wt-gone")).unwrap();
        sh(&f.main(), &["worktree", "add", "-q", "-b", "held", "../wt-held"]);
        sh(&f.main(), &["worktree", "lock", "../wt-held"]);
        let list = call(&f, "worktrees", json!({"repo": "demo"})).unwrap();
        assert_eq!(list.as_array().unwrap().len(), 4, "{list}");
        let plan = call(&f, "cleanup_plan", json!({"repo": "demo"})).unwrap();
        let reason = |b: &str| plan["worktrees"].as_array().unwrap().iter().find(|w| w["branch"] == b).unwrap()["reason"].as_str().unwrap().to_string();
        assert!(reason("gone").contains("prunable"), "{plan}");
        assert!(reason("held").contains("locked"), "{plan}");
        let path = f.root.join("wt-held").to_string_lossy().into_owned();
        assert!(call(&f, "remove_worktree", json!({"repo": "demo", "path": path})).unwrap_err().message().contains("locked"));
    }

    #[test]
    fn bounded_output_keeps_only_the_end() {
        let script = "head -c 4000000 /dev/zero | tr '\\0' x; printf 'the end'";
        let (code, out, _) = run_bounded_kept("sh", &["-c", script], Path::new("/"), None, 4096, None).unwrap();
        assert_eq!(code, 0);
        assert!(out.len() <= 4096 && out.ends_with("the end"), "{} bytes", out.len());
    }

    #[test]
    fn change_summary_is_bounded() {
        assert_eq!(change_summary(&[]), "");
        assert_eq!(change_summary(&["a.txt".into()]), "a.txt");
        let many: Vec<String> = (0..200).map(|i| format!("target/generated/module_{i:03}.rs")).collect();
        let s = change_summary(&many);
        assert!(s.len() <= 300 && s.starts_with("200 paths: target/generated/module_000.rs") && s.ends_with(" more"), "{s}");
        let long = vec!["é".repeat(400)];
        assert!(change_summary(&long).len() <= 300);
    }

    #[test]
    fn git_commands_drop_inherited_location_variables() {
        let mut cfg = Config::default();
        cfg.http_auth.insert(
            "api".into(),
            crate::util::HttpAuthConfig {
                origin: "https://api.example.com".into(),
                header: "Authorization".into(),
                prefix: "Bearer ".into(),
                token_env: "MY_CUSTOM_HTTP_TOKEN".into(),
            },
        );
        cfg.providers.insert(
            "p".into(),
            crate::util::ProviderConfig {
                kind: "openai".into(),
                url: "https://llm.example.com".into(),
                api_key_env: Some("MY_CUSTOM_LLM_KEY".into()),
                ..Default::default()
            },
        );
        let cmd = command("git", true, Some(&cfg));
        let envs: std::collections::HashMap<_, _> = cmd.get_envs().map(|(k, v)| (k.to_string_lossy().into_owned(), v.map(|v| v.to_string_lossy().into_owned()))).collect();
        for var in [
            "GIT_DIR",
            "GIT_WORK_TREE",
            "GIT_INDEX_FILE",
            "GIT_COMMON_DIR",
            "GIT_OBJECT_DIRECTORY",
            "GIT_CONFIG_PARAMETERS",
            "GIT_CONFIG_COUNT",
            "GIT_CONFIG_GLOBAL",
            "GH_REPO",
            "GH_HOST",
            "OPENAI_API_KEY",
            "ANTHROPIC_API_KEY",
            "SUMMONR_KEY_PASSPHRASE",
            "MY_CUSTOM_HTTP_TOKEN",
            "MY_CUSTOM_LLM_KEY",
        ] {
            assert_eq!(envs.get(var), None, "{var} is not passed after env_clear");
        }
        assert_eq!(envs.get("SSH_ASKPASS_REQUIRE"), Some(&Some("never".into())));
        let plain = command("cargo", false, None);
        assert!(!plain.get_envs().any(|(k, _)| k == "LC_ALL"), "the test command keeps the user's locale");
    }

    #[test]
    fn git_child_receives_ssh_auth_sock_only_when_allowlisted() {
        let dir = std::env::temp_dir();
        // SAFETY: test-local sentinel values.
        unsafe {
            std::env::set_var("SSH_AUTH_SOCK", "/tmp/test-git-ssh.sock");
            std::env::set_var("OPENAI_API_KEY", "sk-test-never-leak");
        }
        let mut cfg = Config::default();
        let (code, out, _) = run_bounded_as(
            "sh",
            &["-c", "printf '%s' \"$SSH_AUTH_SOCK\""],
            &dir,
            None,
            true,
            Some(&cfg),
        )
        .unwrap();
        assert_eq!(code, 0);
        assert_eq!(out, "", "SSH_AUTH_SOCK must not reach git child by default");

        cfg.git_env = vec!["SSH_AUTH_SOCK".into()];
        let (code2, out2, _) = run_bounded_as(
            "sh",
            &["-c", "printf '%s' \"$SSH_AUTH_SOCK\""],
            &dir,
            None,
            true,
            Some(&cfg),
        )
        .unwrap();
        assert_eq!(code2, 0);
        assert_eq!(out2, "/tmp/test-git-ssh.sock");

        cfg.git_env = vec!["OPENAI_API_KEY".into()];
        let err = run_bounded_as("sh", &["-c", "true"], &dir, None, true, Some(&cfg)).unwrap_err();
        assert!(matches!(err, Fail::Invalid(_)), "sensitive var must be refused: {err:?}");
    }

    #[test]
    fn a_background_child_cannot_hang_the_run() {
        let start = Instant::now();
        let dir = std::env::temp_dir();
        let (code, out, _) = run_bounded_as("sh", &["-c", "sleep 31.7 & echo started"], &dir, Some(Instant::now() + Duration::from_secs(20)), false, None).unwrap();
        assert_eq!(code, 0);
        assert_eq!(out.trim(), "started");
        assert!(start.elapsed() < Duration::from_secs(5), "took {:?}", start.elapsed());
        std::thread::sleep(Duration::from_millis(200));
        let left = Command::new("pgrep").args(["-f", "sleep 31.7"]).output().unwrap();
        assert!(left.stdout.is_empty(), "the background child was stopped");
    }

    #[test]
    fn a_timeout_stops_the_whole_process_group() {
        let dir = std::env::temp_dir();
        let r = run_bounded_as("sh", &["-c", "sleep 32.3; true"], &dir, Some(Instant::now() + Duration::from_millis(500)), false, None);
        assert!(matches!(r, Err(Fail::Exhausted(_))), "{r:?}");
        std::thread::sleep(Duration::from_millis(200));
        let left = Command::new("pgrep").args(["-f", "sleep 32.3"]).output().unwrap();
        assert!(left.stdout.is_empty(), "the grandchild was stopped too");
    }


    // ---------------------------------------------- start-branch / commit-work

    #[test]
    fn worktree_add_creates_a_sibling_worktree_at_the_trunk() {
        let f = fixture();
        let out = call(&f, "worktree_add", json!({"repo": "demo", "branch": "pacts/one"})).unwrap();
        let path = std::path::PathBuf::from(out["path"].as_str().unwrap());
        assert_eq!(path, f.root.join("main-pacts-one"));
        assert_eq!(sh(&path, &["rev-parse", "--abbrev-ref", "HEAD"]), "pacts/one");
        assert_eq!(out["commit"], sh(&f.main(), &["rev-parse", "master"]).as_str());
    }

    #[test]
    fn worktree_add_uses_worktree_root_and_preserves_setgid_group() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let mut f = fixture();
        let wt_root = f.root.join("shared-worktrees");
        std::fs::create_dir_all(&wt_root).unwrap();
        std::fs::set_permissions(&wt_root, std::fs::Permissions::from_mode(0o2770)).unwrap();
        let root_gid = std::fs::metadata(&wt_root).unwrap().gid();

        f.cfg.repos.get_mut("demo").unwrap().worktree_root = Some(wt_root.to_string_lossy().into_owned());
        let out = call(&f, "worktree_add", json!({"repo": "demo", "branch": "feat/shared"})).unwrap();
        let path = std::path::PathBuf::from(out["path"].as_str().unwrap());
        assert_eq!(path, wt_root.join("feat-shared"));
        assert!(path.is_dir());

        let wt_meta = std::fs::metadata(&path).unwrap();
        assert_eq!(wt_meta.gid(), root_gid, "worktree dir must keep root's group");
        assert_ne!(wt_meta.mode() & 0o2000, 0, "worktree dir must keep setgid bit");

        let new_file = path.join("worker-output.txt");
        std::fs::write(&new_file, "ok").unwrap();
        assert_eq!(
            std::fs::metadata(&new_file).unwrap().gid(),
            root_gid,
            "new files in setgid worktree must land with root's group"
        );
    }

    #[test]
    fn worktree_add_refuses_existing_branch_path_and_stale_trunk() {
        let f = fixture();
        assert!(call(&f, "worktree_add", json!({"repo": "demo", "branch": "feature"})).unwrap_err().message().contains("already exists"));
        std::fs::create_dir_all(f.root.join("main-taken")).unwrap();
        assert!(call(&f, "worktree_add", json!({"repo": "demo", "branch": "taken"})).unwrap_err().message().contains("already exists"));
        sh(&f.root, &["clone", "-q", "origin.git", "other"]);
        commit(&f.root.join("other"), "o.txt", "elsewhere");
        sh(&f.root.join("other"), &["push", "-q", "origin", "master"]);
        assert!(call(&f, "worktree_add", json!({"repo": "demo", "branch": "fresh"})).unwrap_err().message().contains("behind"));
    }

    #[test]
    fn worktree_add_explains_a_remote_without_the_trunk() {
        let f = fixture();
        // The likely real case: the remote's trunk was deleted or renamed
        // after we fetched it, so a stale origin/master is still here.
        sh(&f.root.join("origin.git"), &["branch", "-m", "master", "main"]);
        let err = call(&f, "worktree_add", json!({"repo": "demo", "branch": "fresh"})).unwrap_err().message();
        assert!(err.contains("origin has no branch `master`"), "{err}");
        assert!(!err.contains("rev-list"), "{err}");
    }

    #[test]
    fn commit_commits_everything_in_the_branch_worktree() {
        let f = fixture();
        std::fs::write(f.feature().join("b.txt"), "changed").unwrap();
        std::fs::write(f.feature().join("new.txt"), "new").unwrap();
        let out = call(&f, "commit", json!({"repo": "demo", "branch": "feature", "message": "-starts with a dash\n\nbody"})).unwrap();
        assert_eq!(out["commit"], sh(&f.feature(), &["rev-parse", "HEAD"]).as_str());
        assert_eq!(sh(&f.feature(), &["log", "-1", "--format=%B"]), "-starts with a dash\n\nbody");
        let mut files: Vec<String> = out["files"].as_array().unwrap().iter().map(|v| v.as_str().unwrap().to_string()).collect();
        files.sort();
        assert_eq!(files, ["b.txt", "new.txt"]);
        assert_eq!(call(&f, "status", json!({"repo": "demo", "worktree": f.feature().to_str().unwrap()})).unwrap()["clean"], true);
    }

    #[test]
    fn commit_refuses_secrets_and_leaves_them_untouched() {
        let f = fixture();
        std::fs::write(f.feature().join(".env"), "TOKEN=1").unwrap();
        std::fs::write(f.feature().join("ok.txt"), "fine").unwrap();
        let e = call(&f, "commit", json!({"repo": "demo", "branch": "feature", "message": "m"})).unwrap_err();
        assert!(e.message().contains(".env"), "{}", e.message());
        assert_eq!(std::fs::read_to_string(f.feature().join(".env")).unwrap(), "TOKEN=1");
        assert_eq!(sh(&f.feature(), &["diff", "--cached", "--name-only"]), "", "nothing was staged");
    }

    #[test]
    fn commit_refuses_large_files_empty_commits_trunk_and_main() {
        let f = fixture();
        std::fs::write(f.feature().join("big.bin"), vec![0u8; 5 * 1024 * 1024 + 1]).unwrap();
        assert!(call(&f, "commit", json!({"repo": "demo", "branch": "feature", "message": "m"})).unwrap_err().message().contains("big.bin"));
        std::fs::remove_file(f.feature().join("big.bin")).unwrap();
        assert!(call(&f, "commit", json!({"repo": "demo", "branch": "feature", "message": "m"})).unwrap_err().message().contains("nothing to commit"));
        dirty(&f.main(), "a.txt");
        assert!(call(&f, "commit", json!({"repo": "demo", "branch": "master", "message": "m"})).unwrap_err().message().contains("trunk"));
        assert!(call(&f, "commit", json!({"repo": "demo", "branch": "nowhere", "message": "m"})).unwrap_err().message().contains("worktree"));
        assert!(call(&f, "commit", json!({"repo": "demo", "branch": "feature", "message": "  "})).is_err(), "an empty message");
    }


    #[test]
    fn commit_refuses_an_unfinished_merge() {
        let f = fixture();
        commit(&f.main(), "c.txt", "main side");
        commit(&f.feature(), "c.txt", "branch side");
        let _ = Command::new("git").args(["merge", "-q", "master"]).current_dir(f.feature()).output().unwrap();
        let before = sh(&f.feature(), &["rev-parse", "HEAD"]);
        let e = call(&f, "commit", json!({"repo": "demo", "branch": "feature", "message": "m"})).unwrap_err();
        assert!(e.message().contains("merge"), "{}", e.message());
        assert_eq!(sh(&f.feature(), &["rev-parse", "HEAD"]), before);
    }

    #[test]
    fn commit_checks_oddly_named_files() {
        let f = fixture();
        let big = vec![0u8; 5 * 1024 * 1024 + 1];
        for name in ["q\"x.bin", "a -> b", "tab\tx"] {
            std::fs::write(f.feature().join(name), &big).unwrap();
            let e = call(&f, "commit", json!({"repo": "demo", "branch": "feature", "message": "m"})).unwrap_err();
            assert!(e.message().contains(name), "{name}: {}", e.message());
            std::fs::remove_file(f.feature().join(name)).unwrap();
        }
    }

    #[test]
    fn commit_refuses_more_credential_files() {
        let f = fixture();
        for name in [".git-credentials", ".netrc", ".npmrc", ".pypirc", ".pgpass", ".envrc", "store.jks", "x.gpg", "secrets.yaml", "service-account-prod.json", "sub/dir/.env"] {
            let path = f.feature().join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, "x").unwrap();
            let e = call(&f, "commit", json!({"repo": "demo", "branch": "feature", "message": "m"})).unwrap_err();
            assert!(e.message().contains(name.rsplit('/').next().unwrap()), "{name}: {}", e.message());
            std::fs::remove_file(&path).unwrap();
        }
    }

    #[test]
    fn commit_rejects_control_characters_before_staging() {
        let f = fixture();
        std::fs::write(f.feature().join("ok.txt"), "fine").unwrap();
        assert!(call(&f, "commit", json!({"repo": "demo", "branch": "feature", "message": "a\u{0}b"})).is_err());
        assert_eq!(sh(&f.feature(), &["diff", "--cached", "--name-only"]), "", "nothing was staged");
    }

    #[test]
    fn a_failed_commit_says_the_changes_are_staged() {
        let f = fixture();
        // Trigger a commit-tree failure after staging by setting empty local
        // user.name/user.email (overrides vetted global identity).
        sh(&f.main(), &["config", "user.name", ""]);
        sh(&f.main(), &["config", "user.email", ""]);
        std::fs::write(f.feature().join("ok.txt"), "fine").unwrap();
        let e = call(&f, "commit", json!({"repo": "demo", "branch": "feature", "message": "m"})).unwrap_err();
        assert!(e.message().contains("staged") && e.message().contains("nothing was committed"), "{}", e.message());
    }

    #[test]
    fn hash_paths_digests_files_and_refuses_symlinks_and_escapes() {
        let f = fixture();
        std::fs::write(f.feature().join("pinned.txt"), "v1\n").unwrap();
        let wt_buf = f.feature();
        let wt = wt_buf.to_str().unwrap();
        let first = call(&f, "hash_paths", json!({"repo": "demo", "worktree": wt, "paths": ["pinned.txt", "absent.txt"]})).unwrap();
        assert_eq!(first["hashes"]["pinned.txt"], crate::util::sha256_hex(b"v1\n"));
        assert_eq!(first["hashes"]["absent.txt"], "missing");

        std::fs::write(f.feature().join("pinned.txt"), "v2\n").unwrap();
        let second = call(&f, "hash_paths", json!({"repo": "demo", "worktree": wt, "paths": ["pinned.txt", "absent.txt"]})).unwrap();
        assert_ne!(first["digest"], second["digest"]);

        // Refuses .., absolute, .git, and symlinks.
        for bad in ["../outside.txt", "/etc/passwd", ".git/config"] {
            assert!(
                call(&f, "hash_paths", json!({"repo": "demo", "worktree": wt, "paths": [bad]})).is_err(),
                "{bad} must be refused"
            );
        }
        std::os::unix::fs::symlink(f.feature().join("pinned.txt"), f.feature().join("sym.txt")).unwrap();
        let sym_err = call(&f, "hash_paths", json!({"repo": "demo", "worktree": wt, "paths": ["sym.txt"]})).unwrap_err();
        assert!(matches!(sym_err, Fail::Denied(_)), "symlink should be denied: {}", sym_err.message());
    }

    #[test]
    fn apply_patch_is_idempotent_and_refuses_escapes_before_writing() {
        if !git_available() {
            return;
        }
        let f = fixture();
        std::fs::write(f.feature().join("app.txt"), "old\n").unwrap();
        sh(&f.feature(), &["add", "app.txt"]);
        sh(&f.feature(), &["commit", "-m", "add app.txt"]);

        let good_patch = "diff --git a/app.txt b/app.txt\n--- a/app.txt\n+++ b/app.txt\n@@ -1 +1 @@\n-old\n+good\n";
        let first = call(&f, "apply_patch", json!({"repo": "demo", "branch": "feature", "patch": good_patch})).unwrap();
        assert_eq!(first["applied"], true);
        assert_eq!(first["already_applied"], false);
        assert_eq!(std::fs::read_to_string(f.feature().join("app.txt")).unwrap(), "good\n");
        assert_eq!(sh(&f.feature(), &["diff", "--cached", "--name-only"]).trim(), "app.txt");

        // Second call with the same patch is idempotent.
        let second = call(&f, "apply_patch", json!({"repo": "demo", "branch": "feature", "patch": good_patch})).unwrap();
        assert_eq!(second["applied"], true);
        assert_eq!(second["already_applied"], true);

        // Bad patch returns applied: false without erroring.
        let bad_patch = "diff --git a/app.txt b/app.txt\n--- a/app.txt\n+++ b/app.txt\n@@ -1 +1 @@\n-nonexistent\n+other\n";
        let bad = call(&f, "apply_patch", json!({"repo": "demo", "branch": "feature", "patch": bad_patch})).unwrap();
        assert_eq!(bad["applied"], false);
        assert!(bad["reason"].is_string());

        // Escape patch is Denied before touching the filesystem.
        let escape_patch = "diff --git a/../escaped.txt b/../escaped.txt\nnew file mode 100644\n--- /dev/null\n+++ b/../escaped.txt\n@@ -0,0 +1 @@\n+nope\n";
        let err = call(&f, "apply_patch", json!({"repo": "demo", "branch": "feature", "patch": escape_patch})).unwrap_err();
        assert!(matches!(err, Fail::Denied(_)), "escape should be denied: {}", err.message());
        assert!(!f.feature().parent().unwrap().join("escaped.txt").exists());

        // Trunk branch is refused.
        let trunk_err = call(&f, "apply_patch", json!({"repo": "demo", "branch": "master", "patch": good_patch})).unwrap_err();
        assert!(trunk_err.message().contains("trunk"));
    }

    #[test]
    fn apply_patch_refuses_retargeting_existing_tracked_symlink() {
        if !git_available() {
            return;
        }
        let f = fixture();
        std::fs::write(f.feature().join("target.txt"), "safe\n").unwrap();
        std::os::unix::fs::symlink("target.txt", f.feature().join("lnk")).unwrap();
        sh(&f.feature(), &["add", "target.txt", "lnk"]);
        sh(&f.feature(), &["commit", "-m", "add tracked symlink"]);

        // Mode-less unified patches pass pure-text `inspect_patch`, because git inherits `120000`
        // from the index. `apply_patch` must check the index/worktree and refuse before applying.
        let patches = [
            (
                "standard git diff without mode lines",
                "diff --git a/lnk b/lnk\n--- a/lnk\n+++ b/lnk\n@@ -1 +1 @@\n-target.txt\n\\ No newline at end of file\n+/etc/passwd\n\\ No newline at end of file\n",
            ),
            (
                "traditional unified diff with space timestamp",
                "--- a/lnk 2026-01-01 00:00:00\n+++ b/lnk 2026-01-01 00:00:00\n@@ -1 +1 @@\n-target.txt\n\\ No newline at end of file\n+/etc/passwd\n\\ No newline at end of file\n",
            ),
            (
                "non-a/b -p1 prefix diff",
                "diff --git c/lnk i/lnk\n--- c/lnk\n+++ i/lnk\n@@ -1 +1 @@\n-target.txt\n\\ No newline at end of file\n+/etc/passwd\n\\ No newline at end of file\n",
            ),
        ];

        for (label, patch) in patches {
            assert!(
                crate::stdlib::inspect_patch(patch).safe,
                "{label} is pure-text valid without index knowledge"
            );
            let err = call(&f, "apply_patch", json!({"repo": "demo", "branch": "feature", "patch": patch}))
                .expect_err(&format!("{label} must be refused by apply_patch"));
            assert!(
                matches!(err, Fail::Denied(_)),
                "{label} expected Denied, got {err:?}"
            );
            assert_eq!(
                std::fs::read_link(f.feature().join("lnk")).unwrap(),
                std::path::PathBuf::from("target.txt"),
                "{label} must leave symlink target unchanged"
            );
        }
    }

    #[test]
    fn apply_patch_refuses_copy_and_rename_of_tracked_symlink() {
        if !git_available() {
            return;
        }
        let f = fixture();
        std::fs::write(f.feature().join("target.txt"), "safe\n").unwrap();
        std::fs::write(f.feature().join("decoy.txt"), "decoy\n").unwrap();
        std::os::unix::fs::symlink("target.txt", f.feature().join("lnk")).unwrap();
        sh(&f.feature(), &["add", "target.txt", "decoy.txt", "lnk"]);
        sh(&f.feature(), &["commit", "-m", "add tracked symlink and decoy"]);

        let cases = [
            (
                "copy symlink",
                "lnk_copy",
                "diff --git a/lnk b/lnk_copy\nsimilarity index 100%\ncopy from lnk\ncopy to lnk_copy\n",
            ),
            (
                "copy symlink with decoy diff --git and retargeting hunk",
                "lnk_evil",
                "diff --git a/decoy.txt b/decoy.txt\ncopy from lnk\ncopy to lnk_evil\n--- a/lnk\n+++ b/lnk_evil\n@@ -1 +1 @@\n-target.txt\n\\ No newline at end of file\n+/etc/passwd\n\\ No newline at end of file\n",
            ),
            (
                "rename from/to symlink",
                "lnk_moved",
                "diff --git a/lnk b/lnk_moved\nsimilarity index 100%\nrename from lnk\nrename to lnk_moved\n",
            ),
            (
                "rename old/new symlink with decoy diff --git",
                "lnk_moved_legacy",
                "diff --git a/decoy.txt b/decoy.txt\nsimilarity index 100%\nrename old lnk\nrename new lnk_moved_legacy\n",
            ),
        ];

        for (label, dst, patch) in cases {
            let err = call(&f, "apply_patch", json!({"repo": "demo", "branch": "feature", "patch": patch}))
                .expect_err(&format!("{label} must be refused by apply_patch"));
            assert!(
                matches!(err, Fail::Denied(_)),
                "{label} expected Denied, got {err:?}"
            );
            assert!(
                std::fs::symlink_metadata(f.feature().join(dst)).is_err(),
                "{label} must not create `{dst}`"
            );
            assert_eq!(
                std::fs::read_link(f.feature().join("lnk")).unwrap(),
                std::path::PathBuf::from("target.txt"),
                "{label} must leave `lnk` intact"
            );
        }
    }

    #[test]
    fn apply_patch_refuses_index_gitlinks_and_on_disk_symlinks() {
        if !git_available() {
            return;
        }
        let f = fixture();
        std::fs::create_dir_all(f.feature().join("sub")).unwrap();
        std::fs::write(f.feature().join("sub/ok.txt"), "v1\n").unwrap();
        std::os::unix::fs::symlink("ok.txt", f.feature().join("sub/untouched_lnk")).unwrap();
        std::os::unix::fs::symlink("sub", f.feature().join("dir_lnk")).unwrap();
        sh(&f.feature(), &["add", "sub/ok.txt", "sub/untouched_lnk"]);
        sh(&f.feature(), &["commit", "-m", "add sub files"]);

        // Stage a gitlink (`160000`) in the index.
        sh(
            &f.feature(),
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                "160000,0123456789abcdef0123456789abcdef01234567,submod",
            ],
        );

        // Untracked file symlink and dangling symlink on disk (not in index).
        std::os::unix::fs::symlink("sub/ok.txt", f.feature().join("disk_lnk")).unwrap();
        std::os::unix::fs::symlink("/nonexistent/target", f.feature().join("dangling_lnk")).unwrap();

        // Tracked symlink present ONLY in the index (removed from working tree on disk).
        std::os::unix::fs::symlink("sub/ok.txt", f.feature().join("idx_only_lnk")).unwrap();
        sh(&f.feature(), &["add", "idx_only_lnk"]);
        std::fs::remove_file(f.feature().join("idx_only_lnk")).unwrap();

        // Untracked nested git repository / gitlink checkout on disk (not in index).
        std::fs::create_dir_all(f.feature().join("nested_repo/.git")).unwrap();

        let refused = [
            (
                "retarget index gitlink without mode lines",
                "diff --git a/submod b/submod\n--- a/submod\n+++ b/submod\n@@ -1 +1 @@\n-Subproject commit 0123456789abcdef0123456789abcdef01234567\n+Subproject commit fedcba9876543210fedcba9876543210fedcba98\n",
            ),
            (
                "file under index gitlink",
                "diff --git a/submod/inner.txt b/submod/inner.txt\nnew file mode 100644\n--- /dev/null\n+++ b/submod/inner.txt\n@@ -0,0 +1 @@\n+hi\n",
            ),
            (
                "index-only tracked symlink missing on disk",
                "diff --git a/idx_only_lnk b/idx_only_lnk\n--- a/idx_only_lnk\n+++ b/idx_only_lnk\n@@ -1 +1 @@\n-sub/ok.txt\n\\ No newline at end of file\n+/etc/passwd\n\\ No newline at end of file\n",
            ),
            (
                "overwrite untracked symlink on disk",
                "diff --git a/disk_lnk b/disk_lnk\nnew file mode 100644\n--- /dev/null\n+++ b/disk_lnk\n@@ -0,0 +1 @@\n+hi\n",
            ),
            (
                "overwrite dangling symlink on disk",
                "diff --git a/dangling_lnk b/dangling_lnk\nnew file mode 100644\n--- /dev/null\n+++ b/dangling_lnk\n@@ -0,0 +1 @@\n+hi\n",
            ),
            (
                "write through symlinked parent directory on disk",
                "diff --git a/dir_lnk/new.txt b/dir_lnk/new.txt\nnew file mode 100644\n--- /dev/null\n+++ b/dir_lnk/new.txt\n@@ -0,0 +1 @@\n+hi\n",
            ),
            (
                "write inside untracked gitlink checkout on disk",
                "diff --git a/nested_repo/new.txt b/nested_repo/new.txt\nnew file mode 100644\n--- /dev/null\n+++ b/nested_repo/new.txt\n@@ -0,0 +1 @@\n+hi\n",
            ),
        ];

        for (label, patch) in refused {
            let err = call(&f, "apply_patch", json!({"repo": "demo", "branch": "feature", "patch": patch}))
                .expect_err(&format!("{label} must be refused"));
            assert!(
                matches!(err, Fail::Denied(_)),
                "{label} expected Denied, got {err:?}"
            );
        }

        // A sibling regular file in `sub/` (which also contains `sub/untouched_lnk`) still applies cleanly.
        let ok_patch = "diff --git a/sub/ok.txt b/sub/ok.txt\n--- a/sub/ok.txt\n+++ b/sub/ok.txt\n@@ -1 +1 @@\n-v1\n+v2\n";
        let res = call(&f, "apply_patch", json!({"repo": "demo", "branch": "feature", "patch": ok_patch})).unwrap();
        assert_eq!(res["applied"], true);
        assert_eq!(std::fs::read_to_string(f.feature().join("sub/ok.txt")).unwrap(), "v2\n");
    }

    #[test]
    fn apply_patch_refuses_reviewer_garbage_header_and_path_mismatches() {
        if !git_available() {
            return;
        }
        let f = fixture();
        std::fs::write(f.feature().join("target.txt"), "safe\n").unwrap();
        std::fs::write(f.feature().join("reg.txt"), "safe\n").unwrap();
        std::os::unix::fs::symlink("target.txt", f.feature().join("lnk")).unwrap();
        sh(&f.feature(), &["add", "target.txt", "reg.txt", "lnk"]);
        sh(&f.feature(), &["commit", "-m", "add tracked symlink and regular file"]);

        // Exact Critical reproduction from review: `GARBAGE` breaks `diff --git a/d b/d` in git,
        // so git parses the following lines as a traditional patch, strips `2020-01-01`, and
        // targets `lnk`.
        let garbage_symlink_patch = "diff --git a/d b/d\nGARBAGE\n--- a/lnk 2020-01-01\n+++ b/lnk 2020-01-01\n@@ -1 +1 @@\n-target.txt\n\\ No newline at end of file\n+/etc/passwd\n\\ No newline at end of file\n";
        let err = call(
            &f,
            "apply_patch",
            json!({"repo": "demo", "branch": "feature", "patch": garbage_symlink_patch}),
        )
        .expect_err("reviewer GARBAGE symlink patch must be refused");
        assert!(matches!(err, Fail::Denied(_)), "expected Denied, got {err:?}");
        assert_eq!(
            std::fs::read_link(f.feature().join("lnk")).unwrap(),
            std::path::PathBuf::from("target.txt"),
            "lnk target must remain untouched"
        );

        // Even when the target is a regular file, a decoy `diff --git a/d b/d` followed by
        // `GARBAGE` causes git's path set (`["reg.txt"]`) to differ from `inspect_patch`'s
        // `files` (`["d", "reg.txt"]`), so the cross-check refuses.
        let garbage_reg_patch = "diff --git a/d b/d\nGARBAGE\n--- a/reg.txt 2020-01-01\n+++ b/reg.txt 2020-01-01\n@@ -1 +1 @@\n-safe\n+changed\n";
        let reg_err = call(
            &f,
            "apply_patch",
            json!({"repo": "demo", "branch": "feature", "patch": garbage_reg_patch}),
        )
        .expect_err("path-set mismatch between git and inspect_patch must be refused");
        assert!(matches!(reg_err, Fail::Denied(_)), "expected Denied, got {reg_err:?}");
        assert_eq!(std::fs::read_to_string(f.feature().join("reg.txt")).unwrap(), "safe\n");

        // Non-patch garbage that `git apply --numstat` rejects must fail closed as Denied.
        let only_garbage = "diff --git a/reg.txt b/reg.txt\nGARBAGE\n";
        let garbage_err = call(
            &f,
            "apply_patch",
            json!({"repo": "demo", "branch": "feature", "patch": only_garbage}),
        )
        .expect_err("unparseable patch must fail closed");
        assert!(matches!(garbage_err, Fail::Denied(_)), "expected Denied, got {garbage_err:?}");
    }

    #[test]
    fn apply_patch_refuses_symlink_rename_source_and_applies_multi_file_new_and_regular_rename() {
        if !git_available() {
            return;
        }
        let f = fixture();
        std::fs::write(f.feature().join("m1.txt"), "one\n").unwrap();
        std::fs::write(f.feature().join("m2.txt"), "two\n").unwrap();
        std::fs::write(f.feature().join("ren_src.txt"), "move me\n").unwrap();
        std::os::unix::fs::symlink("m1.txt", f.feature().join("sym_src")).unwrap();
        sh(&f.feature(), &["add", "m1.txt", "m2.txt", "ren_src.txt", "sym_src"]);
        sh(&f.feature(), &["commit", "-m", "seed files and symlink"]);

        // 1. Rename whose source is a symlink (both plain and after a broken header) is refused
        //    specifically because git's path list includes the rename source `sym_src`.
        for sym_rename in [
            "diff --git a/sym_src b/sym_dst\nsimilarity index 100%\nrename from sym_src\nrename to sym_dst\n",
            "diff --git a/d b/d\nGARBAGE\ndiff --git a/sym_src b/sym_dst\nsimilarity index 100%\nrename from sym_src\nrename to sym_dst\n",
        ] {
            let err = call(
                &f,
                "apply_patch",
                json!({"repo": "demo", "branch": "feature", "patch": sym_rename}),
            )
            .expect_err("rename of tracked symlink must be refused");
            assert!(matches!(err, Fail::Denied(_)), "expected Denied, got {err:?}");
            assert!(
                err.message().contains("sym_src"),
                "expected symlink source `sym_src` in refusal reason, got `{}`",
                err.message()
            );
            assert!(std::fs::symlink_metadata(f.feature().join("sym_dst")).is_err());
            assert_eq!(
                std::fs::read_link(f.feature().join("sym_src")).unwrap(),
                std::path::PathBuf::from("m1.txt")
            );
        }

        // 2. Normal multi-file patch (including `diff.mnemonicPrefix` `i/` and `w/` headers) applies
        //    and reports git's exact touched file list.
        let multi_patch = concat!(
            "diff --git i/m1.txt w/m1.txt\n--- i/m1.txt\n+++ w/m1.txt\n@@ -1 +1 @@\n-one\n+ONE\n",
            "diff --git a/m2.txt b/m2.txt\n--- a/m2.txt\n+++ b/m2.txt\n@@ -1 +1 @@\n-two\n+TWO\n",
        );
        let multi_res = call(
            &f,
            "apply_patch",
            json!({"repo": "demo", "branch": "feature", "patch": multi_patch}),
        )
        .unwrap();
        assert_eq!(multi_res["applied"], true);
        assert_eq!(multi_res["files"], json!(["m1.txt", "m2.txt"]));
        assert_eq!(std::fs::read_to_string(f.feature().join("m1.txt")).unwrap(), "ONE\n");
        assert_eq!(std::fs::read_to_string(f.feature().join("m2.txt")).unwrap(), "TWO\n");

        // 3. New regular file applies cleanly.
        let new_file_patch = "diff --git a/fresh.txt b/fresh.txt\nnew file mode 100644\n--- /dev/null\n+++ b/fresh.txt\n@@ -0,0 +1 @@\n+created\n";
        let new_res = call(
            &f,
            "apply_patch",
            json!({"repo": "demo", "branch": "feature", "patch": new_file_patch}),
        )
        .unwrap();
        assert_eq!(new_res["applied"], true);
        assert_eq!(new_res["files"], json!(["fresh.txt"]));
        assert_eq!(std::fs::read_to_string(f.feature().join("fresh.txt")).unwrap(), "created\n");

        // 4. Regular-file rename applies cleanly and reports both source and destination.
        let reg_rename_patch = "diff --git a/ren_src.txt b/ren_dst.txt\nsimilarity index 100%\nrename from ren_src.txt\nrename to ren_dst.txt\n";
        let ren_res = call(
            &f,
            "apply_patch",
            json!({"repo": "demo", "branch": "feature", "patch": reg_rename_patch}),
        )
        .unwrap();
        assert_eq!(ren_res["applied"], true);
        assert_eq!(ren_res["files"], json!(["ren_dst.txt", "ren_src.txt"]));
        assert!(!f.feature().join("ren_src.txt").exists());
        assert_eq!(std::fs::read_to_string(f.feature().join("ren_dst.txt")).unwrap(), "move me\n");
    }

    #[test]
    fn diff_returns_base_head_patch_files_and_enforces_size_cap() {
        let f = fixture();
        std::fs::write(f.feature().join("hello.txt"), "world\n").unwrap();
        sh(&f.feature(), &["add", "hello.txt"]);
        sh(&f.feature(), &["commit", "-m", "add hello"]);

        let out = call(&f, "diff", json!({"repo": "demo", "branch": "feature"})).unwrap();
        assert_eq!(out["base_sha"].as_str().unwrap().len(), 40);
        assert_eq!(out["head_sha"].as_str().unwrap().len(), 40);
        assert_ne!(out["base_sha"], out["head_sha"]);
        assert!(out["files"].as_array().unwrap().contains(&json!("hello.txt")));
        assert!(out["patch"].as_str().unwrap().contains("+world"));

        // Explicit base equals branch -> empty diff.
        let empty = call(&f, "diff", json!({"repo": "demo", "branch": "feature", "base": "feature"})).unwrap();
        assert_eq!(empty["files"], json!([]));
        assert_eq!(empty["patch"], "");

        // Invalid base ref is refused.
        assert!(call(&f, "diff", json!({"repo": "demo", "branch": "feature", "base": "--exec"})).is_err());

        // Oversized diff (> 256 KiB) is refused.
        let big = "x".repeat(300 * 1024);
        std::fs::write(f.feature().join("big.txt"), big).unwrap();
        sh(&f.feature(), &["add", "big.txt"]);
        sh(&f.feature(), &["commit", "-m", "big"]);
        let err = call(&f, "diff", json!({"repo": "demo", "branch": "feature"})).unwrap_err();
        assert!(err.message().contains("256 KiB"), "{}", err.message());
    }

    #[test]
    fn whet_r31_valid_ref_name_exact_200_boundary() {
        // Kills foil-summonr-33e72d23 (L49: s.len() <= 200 -> s.len() < 200)
        let exact_200 = "a".repeat(200);
        assert!(
            valid_ref_name(&exact_200).is_ok(),
            "200-byte ref name must be accepted"
        );
        let over_201 = "a".repeat(201);
        assert!(
            valid_ref_name(&over_201).is_err(),
            "201-byte ref name must be rejected"
        );
    }

    #[test]
    fn whet_r33_change_summary_exact_summary_bytes_boundary() {
        // Kills foil-summonr-2945482b (L128: text.len() + sep.len() + p.len() + 16 > SUMMARY_BYTES -> >=)
        // "2 paths: a" (10) + ", " (2) + p2 (272) + 16 == 300 == SUMMARY_BYTES
        let p2 = "b".repeat(SUMMARY_BYTES - 10 - 2 - 16);
        let summary = change_summary(&["a".to_string(), p2.clone()]);
        assert_eq!(summary, format!("2 paths: a, {p2}"));
    }

    #[test]
    fn whet_r36_change_summary_reserve_and_shown_boundaries() {
        // Kills foil-summonr-fbed8f99 (L128: + 16 -> + 06)
        // "2 paths: " (9) + p1 (276) + 16 == 301 > 300, so p1 must be truncated to 275 bytes.
        let p1 = "a".repeat(SUMMARY_BYTES - 9 - 16 + 1);
        let summary = change_summary(&[p1.clone(), "b.txt".to_string()]);
        assert_eq!(
            summary,
            format!("2 paths: {} and 1 more", "a".repeat(SUMMARY_BYTES - 9 - 16))
        );

        // Kills foil-summonr-54a046fc (L135: if shown == 0 -> if shown != 0)
        assert_eq!(
            change_summary(&["a.txt".to_string(), "b.txt".to_string()]),
            "2 paths: a.txt, b.txt"
        );
    }

    #[test]
    fn r8_push_validate_explicit_refspec() {
        // Explicit refspecs and --delete refs/heads/* are allowed.
        assert!(validate_push_args(&[
            "push",
            "--quiet",
            "--no-follow-tags",
            "--recurse-submodules=no",
            "origin",
            "0123456789abcdef0123456789abcdef01234567:refs/heads/feat",
        ])
        .is_ok());
        assert!(validate_push_args(&[
            "push",
            "--quiet",
            "--no-follow-tags",
            "--recurse-submodules=no",
            "--force-with-lease=refs/heads/feat:0123456789abcdef0123456789abcdef01234567",
            "origin",
            "--delete",
            "refs/heads/feat",
        ])
        .is_ok());

        // Missing refspec, implicit refspec, --mirror, --all, --force, and empty-source delete are refused.
        for bad in [
            &["push", "origin"][..],
            &["push", "origin", "feat"][..],
            &["push", "--mirror", "origin"][..],
            &["push", "--all", "origin"][..],
            &["push", "--force", "origin", "HEAD:refs/heads/feat"][..],
            &["push", "origin", ":refs/heads/feat"][..],
            &["push", "origin", "--delete", "feat"][..],
        ] {
            assert!(
                validate_push_args(bad).is_err(),
                "push args {bad:?} without valid explicit refspec must be refused"
            );
        }
    }

    #[test]
    fn r8_tl2_mu_leading_dash_remote_url_refused() {
        // Kills MU: leading `-` URL guard in `is_https_or_ssh_url`.
        assert!(!is_https_or_ssh_url("-oProxyCommand=id:repo", true));
        assert!(!is_https_or_ssh_url("--upload-pack=id:repo", true));
        assert!(is_https_or_ssh_url("git@example.com:org/repo.git", true));
        assert!(is_https_or_ssh_url("https://example.com/org/repo.git", false));
        // Also verifies MV2 helper predicate: owner ~/.gitconfig vs non-owner include path.
        if let Some(home) = std::env::var_os("HOME").map(std::path::PathBuf::from) {
            assert!(is_owner_global_config_file(&home.join(".gitconfig")));
            assert!(!is_owner_global_config_file(&home.join("included-not-owner.cfg")));
        }
    }

    #[test]
    fn r8_tl2_mdl_commit_digest_honors_deadline() {
        if !git_available() {
            return;
        }
        let f = fixture();
        let expired = Some(Instant::now() - std::time::Duration::from_secs(1));
        let err = commit_digest(
            Some(&f.cfg),
            &json!({"repo": "demo", "branch": "feature"}),
            expired,
        )
        .expect_err("commit_digest with expired deadline must fail closed");
        assert!(
            matches!(err, Fail::Exhausted(_)),
            "expected Exhausted on expired deadline, got {err:?}"
        );
    }

    #[test]
    fn r8_tl2_mc_digest_and_admission_inspect_repo_config() {
        if !git_available() {
            return;
        }
        // Kills MC2, MC3, MC5, MC6, MC7: direct digest and admission calls must
        // refuse disallowed repo/worktree config keys.
        let f = fixture();
        sh(&f.main(), &["config", "hook.mc.event", "post-index-change"]);
        sh(&f.main(), &["config", "hook.mc.command", "true"]);

        assert!(
            commit_digest(Some(&f.cfg), &json!({"repo": "demo", "branch": "feature"}), None).is_err(),
            "MC2: commit_digest must refuse disallowed main config"
        );
        assert!(
            write_changed_paths(&f.cfg, "merge_ff", &json!({"repo": "demo", "branch": "feature"}), None).is_err(),
            "MC5: merge_ff admission must refuse disallowed main config"
        );
        assert!(
            target_digest(Some(&f.cfg), &json!({"repo": "demo", "branch": "feature"}), None).is_err(),
            "MC6: target_digest must refuse disallowed main config"
        );
        assert!(
            merge_digest(Some(&f.cfg), &json!({"repo": "demo", "branch": "feature"}), None).is_err(),
            "MC7: merge_digest must refuse disallowed main config"
        );

        // MC3: clean main config, disallowed worktree config -> commit_digest refuses.
        sh(&f.main(), &["config", "--remove-section", "hook.mc"]);
        sh(&f.main(), &["config", "extensions.worktreeConfig", "true"]);
        sh(&f.feature(), &["config", "--worktree", "hook.wt.event", "post-index-change"]);
        sh(&f.feature(), &["config", "--worktree", "hook.wt.command", "true"]);
        assert!(
            commit_digest(Some(&f.cfg), &json!({"repo": "demo", "branch": "feature"}), None).is_err(),
            "MC3: commit_digest must refuse disallowed worktree config"
        );
    }

    #[test]
    fn r9_l2_f12_run_git_proc_enforces_push_refspec() {
        if !git_available() {
            return;
        }
        // Kills F12: `run_git_proc` itself must call `validate_push_args` and
        // refuse a push without an explicit refspec before spawning git.
        let f = fixture();
        let err = run_git_proc(
            &f.cfg,
            &["push", "origin"],
            &f.main(),
            None,
            proc::OutputPolicy::Unbounded,
            None,
            None,
        )
        .expect_err("F12: run_git_proc must refuse `git push origin` without refspec");
        assert!(
            matches!(err, Fail::Invalid(ref m) if m.contains("refspec")),
            "F12: expected Fail::Invalid mentioning refspec, got {err:?}"
        );
    }

    #[test]
    fn r9_l2_mdl_commit_digest_none_deadline_bounded() {
        if !git_available() {
            return;
        }
        // Kills MDL: `commit_digest(..., None)` must apply its internal 15s cap
        // rather than hanging when a slow git wrapper sleeps > 15s on `write-tree`.
        use std::os::unix::fs::PermissionsExt;
        let f = fixture();
        std::fs::write(f.feature().join("mdl.txt"), "staged\n").unwrap();
        sh(&f.feature(), &["add", "mdl.txt"]);
        let slow_git = f.root.join("slow-mdl-git.sh");
        std::fs::write(
            &slow_git,
            "#!/bin/sh\nfor a in \"$@\"; do\n  if [ \"$a\" = \"write-tree\" ]; then\n    sleep 22\n  fi\ndone\nexec git \"$@\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&slow_git, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut cfg = f.cfg.clone();
        cfg.git = Some(slow_git.to_string_lossy().into_owned());
        let start = Instant::now();
        let err = commit_digest(
            Some(&cfg),
            &json!({"repo": "demo", "branch": "feature"}),
            None,
        )
        .expect_err("MDL: commit_digest with None deadline must time out under 15s internal cap");
        let elapsed = start.elapsed();
        assert!(
            elapsed < std::time::Duration::from_secs(20),
            "MDL: commit_digest took {elapsed:?}, expected ~15s internal cap"
        );
        assert!(
            format!("{err:?}").to_ascii_lowercase().contains("timeout")
                || matches!(err, Fail::Failed(_) | Fail::Exhausted(_)),
            "MDL: unexpected error: {err:?}"
        );
    }

