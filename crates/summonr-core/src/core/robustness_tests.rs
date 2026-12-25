use super::*;
use super::test_home::Home;

#[test]
fn attune_refuses_unpriced_with_cost_limit() {
    let h = Home::new("");
    let error = h
        .core
        .attune_model(
            "openai/unpriced-attune-test",
            Mana {
                requests: Some(10),
                tokens: Some(4000),
                cost: Some("$0.01".into()),
                ..Mana::default()
            },
            None,
        )
        .unwrap_err();
    assert!(error.message.contains("pricing:"), "{error:?}");
    assert!(error.message.contains("cost limit"), "{error:?}");
    assert_eq!(h.call("ping", json!({})).unwrap()["ended"], 0);
}

#[test]
fn attune_rpc_refuses_familiars_before_dispatch() {
    let h = Home::new("");
    let error = h
        .core
        .dispatch("attune.probe", json!({"model": "ollama/test", "familiar": "agent"}))
        .unwrap_err();
    assert_eq!(error.exit, 4, "{error:?}");
}

fn paths() -> (crate::store::test_support::TempDir, Paths) {
    let root = crate::store::test_support::TempDir::new("summonr-core-test");
    let paths = Paths {
        runtime: root.join("run"),
        state: root.join("state"),
        config: root.join("config"),
    };
    (root, paths)
}
fn install(core: &Core) {
    let def: Ritual = serde_json::from_value(json!({"ritual":"test","model":"mock/keyword","steps":[{"id":"answer","model":{"prompt":"receipt"}}],"return":{"answer":"${steps.answer.output}"}})).unwrap();
    core.db
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO rituals (name, version, hash, def, created) VALUES ('test',1,?1,?2,0)",
            params![
                ritual::content_hash(&def),
                serde_json::to_string(&def).unwrap()
            ],
        )
        .unwrap();
}
fn install_job_ritual(c: &Core, version: u32) {
    let mut def: Ritual =
        serde_yaml::from_str(include_str!("../../../../tests/fixtures/rituals/total-receipt.yaml")).unwrap();
    if version == 2 {
        def.ret.insert("total_minor".into(), json!(999));
    }
    c.db.lock()
        .unwrap()
        .execute(
            "INSERT INTO rituals(name,version,hash,def,created) VALUES (?1,?2,?3,?4,0)",
            params![
                def.ritual,
                version,
                ritual::content_hash(&def),
                serde_json::to_string(&def).unwrap()
            ],
        )
        .unwrap();
}
#[test]
fn concurrent_job_workers_execute_pinned_ritual_and_account_for_every_item() {
    let h = Home::new("");
    let c = &h.core;
    install_job_ritual(c, 1);
    let items:Vec<_>=(0..16).map(|i|json!({"id":format!("receipt-{i}"),"version":"snapshot-1","args":{"text":"{\"amounts_minor\":[100,25]}"}})).collect();
    h.call(
        "job_create",
        json!({"job":"receipts","ritual":"total-receipt","items":items}),
    )
    .unwrap();
    install_job_ritual(c, 2);
    let barrier = Arc::new(std::sync::Barrier::new(3));
    let handles: Vec<_> = (0..2)
        .map(|_| {
            let c = c.clone();
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                let _principal = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);
                barrier.wait();
                c.dispatch(
                    "job_work",
                    json!({"job":"receipts","count":8,"lease_ms":300000}),
                )
                .unwrap()
            })
        })
        .collect();
    barrier.wait();
    for th in handles {
        let v = th.join().unwrap();
        assert_eq!(v["attempted"], 8);
        for item in v["items"].as_array().unwrap() {
            assert_eq!(item["committed"], true);
            assert_eq!(item["record"]["result"]["total_minor"], 125);
        }
    }
    let status = h.call("job_status", json!({"job":"receipts"})).unwrap();
    assert_eq!(status["counts"]["done"], 16);
    let db = c.db.lock().unwrap();
    let (n, requests): (i64, i64) = db
        .query_row("SELECT COUNT(*),SUM(requests) FROM summons", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    assert_eq!((n, requests), (16, 0));
    let attempts: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM job_attempts WHERE summon IS NOT NULL AND state='done'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(attempts, 16);
    drop(db);
    assert!(h
        .call(
            "job_create",
            json!({"job":"receipts","ritual":"total-receipt","items":items})
        )
        .is_err());
    assert!(h
        .call(
            "job_work",
            json!({"job":"receipts","count":1,"owner":"fake"})
        )
        .is_err());
}
#[test]
fn jobs_reject_writes_and_unbounded_inference() {
    let h = Home::new("");
    install(&h.core);
    assert!(h
        .core
        .dispatch(
            "job_create",
            json!({"job":"bad","ritual":"test","items":[{"id":"1","version":"1","args":{}}]})
        )
        .is_err());
    assert!(reagent::check_job_effect(true, "idempotent write").is_err());
    assert!(reagent::check_job_effect(true, "read").is_ok());
    assert!(reagent::check_job_effect(true, "pure").is_ok());
}

#[test]
fn second_core_cannot_recover_live_runs() {
    let (_temp, p) = paths();
    let c = Core::open(p.clone()).unwrap();
    c.insert_summon(
        "live",
        None,
        "r",
        1,
        "h",
        None,
        &json!({}),
        &Mana::default(),
        None,
    );
    assert!(Core::open(p.clone()).is_err());
    assert_eq!(c.summon("live").unwrap()["status"], "running");
    drop(c);
    let recovered = Core::open(p.clone()).unwrap();
    assert_eq!(recovered.summon("live").unwrap()["outcome"], "interrupted");
    drop(recovered);
}
#[test]
fn storage_failure_blocks_new_execution() {
    let h = Home::new("");
    let c = &h.core;
    install(c);
    c.db.lock().unwrap().execute_batch("CREATE TRIGGER no_events BEFORE INSERT ON events BEGIN SELECT RAISE(ABORT,'injected disk failure'); END;").unwrap();
    assert!(h.call("invoke", json!({"target":"test"})).is_err());
    assert!(c.storage_health().is_err());
    let n: i64 =
        c.db.lock()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM events WHERE kind='model'", [], |r| {
                r.get(0)
            })
            .unwrap();
    assert_eq!(n, 0);
}
#[test]
fn terminal_event_and_state_commit_together() {
    let h = Home::new("");
    let c = &h.core;
    c.insert_summon(
        "live",
        None,
        "r",
        1,
        "h",
        None,
        &json!({}),
        &Mana::default(),
        None,
    );
    c.db.lock().unwrap().execute_batch("CREATE TRIGGER no_finish BEFORE UPDATE ON summons BEGIN SELECT RAISE(ABORT,'injected failure'); END;").unwrap();
    c.finish_summon(
        "live",
        &Finished {
            outcome: Outcome::Returned,
            result: json!({}),
            error: None,
        },
        json!({}),
    );
    assert!(c.storage_health().is_err());
    assert_eq!(c.summon("live").unwrap()["status"], "running");
    let n: i64 =
        c.db.lock()
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM events WHERE kind='summon.end'",
                [],
                |r| r.get(0),
            )
            .unwrap();
    assert_eq!(n, 0);
}
#[test]
fn idempotent_submission_reuses_run_and_rejects_changed_inputs() {
    let h = Home::new("");
    install(&h.core);
    let request = json!({"target":"test","idempotency_key":"task-1"});
    let first = h.call("invoke", request.clone()).unwrap();
    let again = h.call("invoke", request.clone()).unwrap();
    assert_eq!(first["summon"], again["summon"]);
    assert_eq!(first["warnings"], again["warnings"]);
    assert_eq!(again["reused"], true);
    assert!(h
        .call("invoke", json!({"target":"test","idempotency_key":"task-1","args":{"new":1}}))
        .is_err());
    let id = first["summon"].as_str().unwrap().to_string();
    h.wait_run(&id);
    let h = h.restart();
    assert_eq!(h.call("invoke", request).unwrap()["summon"], id);
    // Repeated replay invocations also preserve the initial warnings from summon.start.
    let c_path = h.core.paths.state.join("empty-cassette.json");
    std::fs::write(&c_path, r#"{"cassette_version":1,"entries":[]}"#).unwrap();
    let rep_req = json!({"target":"test","idempotency_key":"task-replay","replay":c_path.to_str().unwrap()});
    let r1 = h.call("invoke", rep_req.clone()).unwrap();
    let r2 = h.call("invoke", rep_req).unwrap();
    assert_eq!(r1["warnings"], json!(["drift not checked during replay"]));
    assert_eq!(r2["warnings"], r1["warnings"]);
    assert_eq!(r2["reused"], true);
}
#[test]
fn duplicate_petitions_do_not_execute_and_claims_recover_unknown() {
    let h = Home::new("");
    let id = h.core.propose(
        "s",
        "r",
        "move",
        "mail.move",
        "write",
        &json!({}),
        None,
        &[],
        &json!({}),
        &[],
        None,
        true,
        None,
        None,
        &[],
    ).unwrap();
    assert!(h
        .call("petition_decide", json!({"ids":[id,id],"permit":true}))
        .is_err());
    assert_eq!(
        h.call("petitions", json!({}))
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        1
    );
    h.core.db.lock()
        .unwrap()
        .execute("UPDATE petitions SET status='executing'", [])
        .unwrap();
    let h = h.restart();
    assert_eq!(
        h.call("petitions", json!({"status":"unknown"}))
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(h
        .call("petition_decide", json!({"ids":[id],"permit":true}))
        .is_err());
}
#[test]
fn concurrent_decisions_claim_once() {
    let h = Home::new("");
    let c = &h.core;
    let id = c.propose(
        "s",
        "r",
        "move",
        "mail.move",
        "write",
        &json!({}),
        None,
        &[],
        &json!({}),
        &[],
        None,
        true,
        None,
        None,
        &[],
    ).unwrap();
    let barrier = Arc::new(std::sync::Barrier::new(3));
    let handles: Vec<_> = (0..2)
        .map(|_| {
            let c = c.clone();
            let id = id.clone();
            let b = barrier.clone();
            std::thread::spawn(move || {
                let _principal = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);
                b.wait();
                c.petition_decide(json!({"ids":[id],"permit":false}))
                    .is_ok()
            })
        })
        .collect();
    barrier.wait();
    assert_eq!(
        handles
            .into_iter()
            .filter_map(|h| h.join().ok())
            .filter(|x| *x)
            .count(),
        1
    );
}
#[test]
fn caller_hash_and_limits_are_checked_without_inference() {
    let _principal = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);
    let h = Home::new("");
    let c = &h.core;
    install(c);
    assert!(c
        .resolve(&serde_json::from_value(json!({"target":"test","expected_hash":"wrong"})).unwrap())
        .is_err());
    let r = c
        .resolve(
            &serde_json::from_value(
                json!({"target":"test","limits":{"requests":0,"tokens":10,"time":"1s"}}),
            )
            .unwrap(),
        )
        .unwrap();
    assert_eq!(r.def.mana.requests, Some(0));
    assert_eq!(r.def.mana.tokens, Some(10));
}

#[test]
fn malformed_rpc_fields_never_default_into_actions() {
    let h = Home::new("");
    let bad = vec![
        ("invoke", json!({"targte":"test"})),
        ("invoke", json!({"target":"test","typo":1})),
        ("rehearse", json!({})),
        ("get", json!({"summon":""})),
        ("cancel", json!({"summon":2})),
        ("wait", json!({"summon":"s","timeout_ms":-1})),
        ("wait", json!({"summon":"s","timeout_ms":u64::MAX})),
        ("events", json!({"summon":"s","after":-1})),
        ("events", json!({"summon":"s","limit":-1})),
        ("list", json!({"scope":"actve"})),
        ("list", json!({"scope":"children"})),
        ("list", json!({"limit":10001})),
        ("inscribe", json!({"path":"file","replcae":true})),
        ("ritual_read", json!({"name":"x","version":4294967296u64})),
        (
            "grant",
            json!({"ritual":"x","scopes":[{"reagent":"mail","all":true,"select":["read"]}]}),
        ),
        (
            "revoke",
            json!({"ritual":"x","scopes":[{"reagent":"mail","al":true}]}),
        ),
        ("assay", json!({"ritual":"x","basline":true})),
        ("drill", json!({"ritual":"x","agaisnt":"d.yaml"})),
        ("drill", json!({"ritual":"x"})),
        ("petitions", json!({"status":"pendng"})),
        ("petitions", json!({"summon":""})),
        ("decide", json!({"permit":true,"all":true,"ritual":""})),
        ("petition_decide", json!({"ids":["p"]})),
        (
            "petition_decide",
            json!({"all":true,"ids":["p"],"permit":false}),
        ),
        ("glean", json!({"ritual":"x","count":0})),
        ("contract", json!({"namee":"x"})),
        ("job_work", json!({"job":"j","owner":"fake"})),
        ("job_status", json!({"job":"j","offset":-1})),
        ("job_item", json!({"job":"j"})),
        ("job_retry", json!({"job":"j","item":true})),
        ("ping", json!({"unknown":1})),
        ("tools", json!({"unknown":1})),
        ("rituals", json!({"unknown":1})),
        ("shutdown", json!({"force":"yes"})),
    ];
    for (method, params) in bad {
        let e = h.call(method, params).unwrap_err();
        assert_eq!(e.exit, 2, "{method}: {e:?}");
    }
    assert!(!h.core.stop.load(Ordering::SeqCst));
    assert_eq!(
        h.core.db.lock()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM summons", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        0
    );
}

#[test]
fn corrupt_storage_is_an_error_not_an_empty_result() {
    let h = Home::new("");
    install(&h.core);
    h.core.db.lock()
        .unwrap()
        .execute("UPDATE rituals SET def='not json'", [])
        .unwrap();
    assert_eq!(
        h.call("ritual_read", json!({"name":"test"}))
            .unwrap_err()
            .code,
        "storage_failed"
    );
    h.core.db.lock()
        .unwrap()
        .execute("DROP TABLE summons", [])
        .unwrap();
    assert_eq!(
        h.call("list", json!({})).unwrap_err().code,
        "storage_failed"
    );
    assert_eq!(
        h.call("ping", json!({})).unwrap_err().code,
        "storage_failed"
    );
}

#[test]
fn cancellation_is_visible_until_terminal_outcome() {
    let h = Home::new("");
    let c = &h.core;
    c.insert_summon(
        "waiting",
        None,
        "r",
        1,
        "h",
        None,
        &json!({}),
        &Mana::default(),
        None,
    );
    c.active
        .lock()
        .unwrap()
        .insert("waiting".into(), Arc::new(AtomicBool::new(false)));
    assert_eq!(
        c.summon("waiting").unwrap()["cancellation_requested"],
        false
    );
    h.call("cancel", json!({"summon":"waiting"})).unwrap();
    let record = c.summon("waiting").unwrap();
    assert_eq!(record["cancellation_requested"], true);
    assert_ne!(record["status"], "ended");
    c.db.lock()
        .unwrap()
        .execute(
            "UPDATE summons SET status='ended',outcome='cancelled' WHERE id='waiting'",
            [],
        )
        .unwrap();
    assert_eq!(
        c.summon("waiting").unwrap()["cancellation_requested"],
        false
    );
}

#[test]
fn cancel_racing_completion_never_breaks_chain() {
    let home = super::test_home::Home::new("");
    install(&home.core);
    let run = home.run(json!({"target":"test"}));
    assert_eq!(run["outcome"], "returned");
    let id = run["id"].as_str().unwrap();

    // Cancellation saw this run while it was active, but completion sealed
    // the record before the event writer acquired the database lock.
    home.core.emit(id, "banish", "termination requested", json!({}));
    home.core.storage_health().unwrap();

    let home = home.restart();
    let report = home.call("chain_verify", json!({})).unwrap();
    assert_eq!(report["ok"], true, "{report}");
    home.core.storage_health().unwrap();
    assert_eq!(home.call("get", json!({"summon": id})).unwrap()["outcome"], "returned");
    assert_eq!(home.run(json!({"target":"test"}))["outcome"], "returned");
    home.start_server();
    let mut client = (0..40).find_map(|_| {
        crate::rpc::Client::connect_existing(&home.core.paths).ok().or_else(|| {
            std::thread::sleep(Duration::from_millis(20));
            None
        })
    }).expect("the restarted core should bind its socket");
    assert_eq!(client.call("ping", json!({})).unwrap()["ended"], 2);
}

#[test]
fn sqlite_refuses_late_events_and_drops_do_not_reach_subscribers() {
    let home = super::test_home::Home::new("");
    install(&home.core);
    let run = home.run(json!({"target":"test"}));
    let id = run["id"].as_str().unwrap();
    let db = Connection::open(home.core.paths.db()).unwrap();
    let insert = ||
        db.execute(
        "INSERT INTO events (summon, seq, ts, kind, text, data)
         VALUES (?1, (SELECT COALESCE(MAX(seq),0)+1 FROM events WHERE summon=?1), 0, 'banish', '', '{}')",
        [id],
    );
    assert!(matches!(insert().unwrap_err(), rusqlite::Error::SqliteFailure(e, _)
        if e.extended_code.get() == rusqlite::ffi::SQLITE_CONSTRAINT_TRIGGER));

    let (tx, rx) = std::sync::mpsc::sync_channel(EVENT_SUB_QUEUE);
    home.core.event_subs.lock().unwrap().push(EventSub {
        fd: -1,
        summon: Some(id.into()),
        slim: false,
        tx,
    });
    home.core.emit_with(id, "late", "recomputable event", json!({}), false);
    assert!(matches!(rx.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty)));
    home.core.storage_health().unwrap();
    // A pruned run keeps its epitaph but no longer has a summon row.
    db.execute("DELETE FROM summons WHERE id=?1", [id]).unwrap();
    db.execute("DELETE FROM events WHERE summon=?1", [id]).unwrap();
    assert!(matches!(insert().unwrap_err(), rusqlite::Error::SqliteFailure(e, _)
        if e.extended_code.get() == rusqlite::ffi::SQLITE_CONSTRAINT_TRIGGER));
}

#[test]
fn other_event_write_failures_still_fault_storage() {
    let home = super::test_home::Home::new("");
    home.core.db.lock().unwrap().execute_batch(
        "CREATE TRIGGER reject_event BEFORE INSERT ON events
         BEGIN SELECT RAISE(ABORT, 'injected write failure'); END;",
    ).unwrap();
    home.core.emit("live", "step", "started", json!({}));
    let err = home.core.storage_health().unwrap_err();
    assert_eq!(err.code, "storage_failed");
    assert!(err.message.contains("injected write failure"), "{err:?}");
}

#[test]
fn cancel_rechecks_the_root_before_recording_a_child_request() {
    let home = super::test_home::Home::new("");
    let core = &home.core;
    for (id, parent) in [("root", None), ("child", Some("root"))] {
        core.insert_summon(id, parent, "test", 1, "h", None, &json!({}), &Mana::default(), None);
    }
    // Completion seals the root before removing its active entry.
    let flag = Arc::new(AtomicBool::new(false));
    core.active.lock().unwrap().insert("root".into(), flag.clone());
    core.finish_summon("root", &Finished {
        outcome: Outcome::Returned, result: json!({}), error: None,
    }, json!([]));
    let err = home.call("cancel", json!({"summon":"child"})).unwrap_err();
    assert_eq!(err.exit, 5);
    assert!(err.message.contains("`root` has already ended"), "{err:?}");
    assert!(!flag.load(Ordering::SeqCst));
    core.storage_health().unwrap();
}

struct CannedChat;
impl crate::io::Io for CannedChat {
    fn chat(
        &self,
        _base_url: &str,
        _model: &str,
        _step: &str,
        _req: backend::ChatReq,
    ) -> Result<backend::ChatResp, String> {
        Ok(backend::ChatResp {
            content: "hello".into(),
            done_reason: None,
            prompt_tokens: 4,
            cached_prompt_tokens: 0,
            output_tokens: 2,
            load_ms: 0,
            prompt_ms: 0,
            eval_ms: 0,
            total_ms: 0,
            payload: json!({"canned": true}),
            fingerprint: None,
            constrained: false,
            schema_carried: "none",
            token_confidence: "exact",
            provider_cost_microusd: None,
        })
    }
    fn call(
        &self,
        _root: Option<&str>,
        _operation: &str,
        _args: &Value,
        _auth: &reagent::Authority,
    ) -> Result<Value, reagent::Fail> {
        Err(reagent::Fail::Failed("unused".into()))
    }
}

#[test]
fn replaying_an_ollama_model_run_makes_no_backend_requests() {
    // A listener that counts connections stands in for the model backend.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = hits.clone();
    std::thread::spawn(move || {
        // Answer every request with an empty JSON body and count it.
        for stream in listener.incoming().flatten() {
            use std::io::Write;
            let mut stream = stream;
            counter.fetch_add(1, Ordering::SeqCst);
            stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            if super::test_home::read_http_request_body(&stream).is_err() {
                continue;
            }
            let _ = stream.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
            );
        }
    });
    let _principal = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);
    let h = Home::new(&format!("ollama_url: http://127.0.0.1:{port}\n"));
    let c = &h.core;
    let def: Ritual = serde_json::from_value(json!({"ritual":"talk","model":"ollama/qwen3:4b","steps":[{"id":"say","model":{"prompt":"hi"}}],"return":{"said":"${steps.say.output}"}})).unwrap();
    c.db.lock()
        .unwrap()
        .execute(
            "INSERT INTO rituals (name, version, hash, def, created) VALUES ('talk',1,?1,?2,0)",
            params![
                ritual::content_hash(&def),
                serde_json::to_string(&def).unwrap()
            ],
        )
        .unwrap();
    let cassette = c.paths.config.join("talk.json");
    // Record against a canned Io (this live-style run may touch the listener).
    let spec: Spec = decode(json!({"target":"talk"})).unwrap();
    let rec = crate::io::Recording::new(Arc::new(CannedChat), cassette.clone()).unwrap();
    let r = c.resolve(&spec).unwrap();
    let (_, run, _) = c.make_run(r, None, None, Some(Arc::new(rec)));
    let fin = c.complete(run, false);
    c.db.lock()
        .unwrap()
        .execute(
            "INSERT INTO baselines (ritual, version, model, set_name, set_hash, set_json, fingerprint, account, created) VALUES ('talk',1,'ollama/qwen3:4b','s','h','{}','\"fp\"','{}',0)",
            [],
        )
        .unwrap();
    assert_eq!(fin.result["said"], "hello", "{:?}", fin.error);
    let before = hits.load(Ordering::SeqCst);
    assert!(before > 0, "the recording run should have unloaded the model");

    let started = h
        .call(
            "invoke",
            json!({"target":"talk","replay":cassette.to_str().unwrap()}),
        )
        .unwrap();
    assert!(started["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .any(|w| w == "drift not checked during replay"));
    let done = h.wait_run(started["summon"].as_str().unwrap());
    assert_eq!(done["result"]["said"], "hello", "{done}");
    assert_eq!(
        done["cleanup"][0]["result"], "not applicable (replay)",
        "{done}"
    );
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(
        hits.load(Ordering::SeqCst),
        before,
        "replay opened a connection to the model backend"
    );
}

#[test]
fn core_key_is_stable_across_reopen() {
    let h = Home::new("");
    let first = h.call("identity", json!({})).unwrap();
    let h = h.restart();
    let again = h.call("identity", json!({})).unwrap();
    assert_eq!(first, again);
    assert!(first["key"].as_str().unwrap().starts_with("ed25519:"), "{first}");
    assert_eq!(first["id"].as_str().unwrap().len(), 64);
    assert!(first["certified_by"].is_null());
    assert!(!first.to_string().contains("PRIVATE"), "identity shows only public data");
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(h.core.paths.config.join("core.key")).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    assert_eq!(std::fs::read_to_string(h.core.paths.config.join("core.pub")).unwrap().trim(), first["key"]);
}

#[test]
fn a_state_database_from_before_pools_gains_the_pool_draws_table() {
    let _principal = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);
    let (_temp, p) = paths();
    drop(Core::open(p.clone()).unwrap());
    {
        let db = rusqlite::Connection::open(p.db()).unwrap();
        db.execute_batch("DROP TABLE pool_draws; PRAGMA user_version=7;").unwrap();
    }
    let c = Core::open(p.clone()).unwrap();
    assert_eq!(c.dispatch("pool_list", json!({})).unwrap(), json!([]));
    let db = rusqlite::Connection::open(p.db()).unwrap();
    let n: i64 = db
        .query_row("SELECT count(*) FROM sqlite_master WHERE name = 'pool_draws'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 1);
}

#[test]
fn principals_from_an_earlier_build_become_familiars() {
    let _principal = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);
    let (_temp, p) = paths();
    let c = Core::open(p.clone()).unwrap();
    drop(c);
    // What earlier builds left: a principals table, a principal column and
    // its key folder.
    {
        let db = rusqlite::Connection::open(p.db()).unwrap();
        db.execute_batch(
            "PRAGMA user_version=0;
             DROP TABLE IF EXISTS principals;
             CREATE TABLE principals (name TEXT PRIMARY KEY, kind TEXT NOT NULL, key TEXT NOT NULL, key_id TEXT NOT NULL UNIQUE, created INTEGER NOT NULL, revoked INTEGER, allowed TEXT NOT NULL DEFAULT '[]');
             INSERT INTO principals VALUES ('old', 'remote', 'ed25519:x', 'kid', 1, NULL, '[]');
             ALTER TABLE summons ADD COLUMN principal TEXT;
             INSERT INTO summons (id, ritual, version, hash, status, started, principal) VALUES ('s-old', 'r', 1, 'h', 'ended', 1, 'principal:old');",
        )
        .unwrap();
        std::fs::create_dir_all(p.config.join("principals")).unwrap();
        std::fs::write(p.config.join("principals/old.key"), "k").unwrap();
    }
    let c = Core::open(p.clone()).unwrap();
    let list = c.dispatch("familiar_list", json!({})).unwrap();
    assert_eq!(list[0]["name"], "old", "{list}");
    assert_eq!(
        c.summon_principal_of("s-old"),
        Some(principal::PrincipalId::Familiar("old".to_string()))
    );
    assert!(p.config.join("familiars/old.key").exists());
    assert!(!p.config.join("principals").exists());
    drop(c);
}

#[test]
fn patrons_from_an_earlier_build_become_familiars() {
    let _principal = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);
    let (_temp, p) = paths();
    drop(Core::open(p.clone()).unwrap());
    {
        let db = rusqlite::Connection::open(p.db()).unwrap();
        db.execute_batch(
            "PRAGMA user_version=0;
             CREATE TABLE IF NOT EXISTS patrons (name TEXT PRIMARY KEY, kind TEXT NOT NULL, key TEXT NOT NULL, key_id TEXT NOT NULL UNIQUE, created INTEGER NOT NULL, revoked INTEGER, allowed TEXT NOT NULL DEFAULT '[]');
             INSERT INTO patrons VALUES ('mid', 'local', 'ed25519:y', 'kid2', 2, NULL, '[\"r\"]');
             ALTER TABLE summons ADD COLUMN patron TEXT;
             INSERT INTO summons (id, ritual, version, hash, status, started, patron) VALUES ('s-mid', 'r', 1, 'h', 'ended', 1, 'patron:mid');",
        )
        .unwrap();
        std::fs::create_dir_all(p.config.join("patrons")).unwrap();
        std::fs::write(p.config.join("patrons/mid.key"), "k").unwrap();
    }
    let c = Core::open(p.clone()).unwrap();
    let list = c.dispatch("familiar_list", json!({})).unwrap();
    assert_eq!(list[0]["name"], "mid", "{list}");
    assert_eq!(list[0]["allowed"], json!(["r"]));
    assert_eq!(
        c.summon_principal_of("s-mid"),
        Some(principal::PrincipalId::Familiar("mid".to_string()))
    );
    assert!(p.config.join("familiars/mid.key").exists());
    assert!(!p.config.join("patrons").exists());
    drop(c);
}

#[test]
fn revive_resumes_exhausted_batch_from_checkpoint_without_re_running_completed_items() {
    let h = Home::new("");
    h.inscribe_def(
        json!({
            "ritual": "batch-inc", "model": "mock/keyword",
            "reagents": {"data": {"select": ["arithmetic"]}},
            "mana": {"requests": 2, "time": "10s"},
            "steps": [{
                "id": "batch",
                "each": "x in [10, 20, 30]",
                "steps": [{
                    "id": "inc",
                    "operation": "data.arithmetic",
                    "arguments": {"left": "${x}", "right": 1, "operator": "add"}
                }, {"id": "say", "model": {"prompt": "your receipt ${x}"}}]
            }],
            "return": {"items": "${steps.batch.output}"}
        }),
        false,
    );

    let first_done = h.run(json!({"target": "batch-inc"}));
    let first_id = first_done["id"].as_str().unwrap().to_string();
    assert_eq!(first_done["outcome"], "exhausted", "{first_done}");
    assert_eq!(
        first_done["result"]["partial"]["batch"]["counts"]["returned"], 2,
        "{first_done}"
    );

    // Reviving resumes from the 2-item checkpoint, so only item 30 needs 1 request.
    let revived = h.call("revive", json!({"summon": first_id})).unwrap();
    let revived_id = revived["summon"].as_str().unwrap().to_string();
    assert_eq!(revived["revived_from"], first_id);
    let done = h.wait_run(&revived_id);
    assert_eq!(done["outcome"], "returned", "{done}");
    let items = done["result"]["items"].as_array().unwrap();
    assert_eq!(items.len(), 3, "{done}");
    assert_eq!(items[0]["outputs"]["inc"], json!(11));
    assert_eq!(items[1]["outputs"]["inc"], json!(21));
    assert_eq!(items[2]["outputs"]["inc"], json!(31));

    // A returned summon cannot be revived.
    let err = h
        .call("revive", json!({"summon": revived_id}))
        .unwrap_err();
    assert_eq!(err.code, "state_conflict", "{err:?}");

    let verified = h.call("chain_verify", json!({})).unwrap();
    assert_eq!(verified["ok"], true, "{verified}");
}

#[test]
fn recast_branches_from_earlier_step_reusing_prior_checkpoints() {
    let h = Home::new("");
    h.inscribe_def(
        json!({
            "language_version": 1,
            "ritual": "two-step",
            "reagents": {"data": {"select": ["arithmetic"]}},
            "mana": {"requests": 0, "tool_calls": 2, "time": "10s"},
            "steps": [
                {
                    "id": "first",
                    "operation": "data.arithmetic",
                    "arguments": {"left": 10, "right": 5, "operator": "add"}
                },
                {
                    "id": "second",
                    "operation": "data.arithmetic",
                    "arguments": {"left": "${steps.first.output}", "right": 3, "operator": "multiply"}
                }
            ],
            "return": {"first": "${steps.first.output}", "second": "${steps.second.output}"}
        }),
        false,
    );

    // Steps that ran in a summon (pure steps are in its log, not its effects).
    let ops_run = |id: &str| {
        let events = h.call("events", json!({"summon": id})).unwrap();
        events.as_array().unwrap().iter().filter(|e| e["kind"] == "op").count()
    };
    let done1 = h.run(json!({"target": "two-step"}));
    let id1 = done1["id"].as_str().unwrap().to_string();
    assert_eq!(done1["outcome"], "returned", "{done1}");
    assert_eq!(done1["result"]["second"], json!(45));
    assert_eq!(ops_run(&id1), 2, "{done1}");

    // Recast from `second`: keeps `first` checkpoint, only executes `second` (1 tool call).
    let recast = h
        .call("recast", json!({"summon": id1, "from_step": "second"}))
        .unwrap();
    let id2 = recast["summon"].as_str().unwrap().to_string();
    assert_eq!(recast["recast_from"], id1);
    assert_eq!(recast["from_step"], "second");
    let done2 = h.wait_run(&id2);
    assert_eq!(done2["outcome"], "returned", "{done2}");
    assert_eq!(done2["result"]["first"], json!(15));
    assert_eq!(done2["result"]["second"], json!(45));
    assert_eq!(ops_run(&id2), 1, "{done2}");

    // Invalid step name fails cleanly.
    let err = h
        .call("recast", json!({"summon": id1, "from_step": "missing"}))
        .unwrap_err();
    assert_eq!(err.code, "invalid_input", "{err:?}");
}

#[test]
fn non_idempotent_write_is_fenced_on_retry_and_revive_while_recast_clears_fence() {
    let h = Home::new("");
    let root = h.root.join("workspace");
    std::fs::create_dir_all(&root).unwrap();
    let root_s = root.to_str().unwrap();
    let log_file = root.join("log.jsonl");
    std::fs::write(&log_file, "{\"n\":0}\n").unwrap();

    h.inscribe_yaml(&format!(
        r#"
ritual: append-fenced
requires:
  - reagent: file
    action: append_jsonl
    on: {{root: "{root_s}"}}
  - reagent: file
    action: read_text
    on: {{root: "{root_s}"}}
mana: {{requests: 0, tool_calls: 10}}
steps:
  - id: append
    operation: file.append_jsonl
    retry: 1
    arguments: {{root: "{root_s}", path: "log.jsonl", record: {{n: 1}}}}
    verify:
      observe: file.read_text
      arguments: {{root: "{root_s}", path: "log.jsonl"}}
      expect: {{text: "never-matches"}}
return: {{out: "${{steps.append.output}}"}}
"#
    ));
    h.call(
        "grant",
        json!({"ritual": "append-fenced", "scopes": [{"reagent": "file", "select": ["append_jsonl", "read_text"]}], "on": {"root": root_s}, "hold": "never"}),
    )
    .unwrap();

    let done1 = h.run(json!({"target": "append-fenced"}));
    let id1 = done1["id"].as_str().unwrap().to_string();
    assert_eq!(done1["outcome"], "failed", "retry must be blocked by fence: {done1}");
    assert!(done1["error"].as_str().unwrap().contains("is fenced"), "{done1}");
    assert_eq!(
        std::fs::read_to_string(&log_file).unwrap(),
        "{\"n\":0}\n{\"n\":1}\n",
        "non-idempotent write must execute at most once across retry"
    );
    let evs1 = h.call("events", json!({"summon": id1})).unwrap();
    assert!(
        evs1.as_array().unwrap().iter().any(|e| e["kind"] == "op.fenced" && e["data"]["state"] == "blocked"),
        "expected op.fenced blocked event: {evs1}"
    );
    assert!(done1["fences"].as_array().is_some_and(|a| !a.is_empty()), "{done1}");

    // Simulate an interrupted run with a dispatched non-idempotent fence:
    // `revive` must block re-dispatch, while `recast` from `append` clears the fence.
    h.inscribe_yaml(&format!(
        r#"
ritual: append-plain
requires:
  - reagent: file
    action: append_jsonl
    on: {{root: "{root_s}"}}
mana: {{requests: 0, tool_calls: 4}}
steps:
  - id: append
    operation: file.append_jsonl
    arguments: {{root: "{root_s}", path: "log.jsonl", record: {{n: 2}}}}
return: {{out: "${{steps.append.output}}"}}
"#
    ));
    h.call(
        "grant",
        json!({"ritual": "append-plain", "scopes": [{"reagent": "file", "select": ["append_jsonl"]}], "on": {"root": root_s}, "hold": "never"}),
    )
    .unwrap();
    let id2 = "s-interrupted-fence";
    let h2 = h.call("contract", json!({"name": "append-plain"})).unwrap()["hash"]
        .as_str()
        .unwrap()
        .to_string();
    let args2 = json!({"root": root_s, "path": "log.jsonl", "record": {"n": 2}});
    let args_hash = crate::util::canonical_sha256(&args2);
    let fk2 = Core::compute_fence_key(id2, "append", "file.append_jsonl", &args_hash);
    {
        let db = h.core.db.lock().unwrap();
        db.execute(
            "INSERT INTO summons (id, ritual, version, hash, inputs, status, outcome, started, ended, principal_id) VALUES (?1,'append-plain',1,?2,'{}','ended','interrupted',1,2,'owner')",
            rusqlite::params![id2, h2],
        ).unwrap();
        db.execute(
            "INSERT INTO effect_fence (fence_key, summon, step, operation, effect, args_hash, state, updated) VALUES (?1,?2,'append','file.append_jsonl','write',?3,'dispatched',2)",
            rusqlite::params![fk2, id2, args_hash],
        ).unwrap();
    }

    let rev = h.call("revive", json!({"summon": id2})).unwrap()["summon"]
        .as_str()
        .unwrap()
        .to_string();
    let rev_done = h.wait_run(&rev);
    assert_eq!(rev_done["outcome"], "failed", "{rev_done}");
    assert!(rev_done["error"].as_str().unwrap().contains("is fenced"), "{rev_done}");
    assert_eq!(std::fs::read_to_string(&log_file).unwrap(), "{\"n\":0}\n{\"n\":1}\n");

    let rec = h.call("recast", json!({"summon": id2, "from_step": "append"})).unwrap()["summon"]
        .as_str()
        .unwrap()
        .to_string();
    let rec_done = h.wait_run(&rec);
    assert_eq!(rec_done["outcome"], "returned", "{rec_done}");
    assert_eq!(
        std::fs::read_to_string(&log_file).unwrap(),
        "{\"n\":0}\n{\"n\":1}\n{\"n\":2}\n"
    );
}

#[test]
fn idempotent_write_returns_cached_result_on_revive_and_allows_redispatch() {
    let h = Home::new("");
    let root = h.root.join("workspace");
    std::fs::create_dir_all(&root).unwrap();
    let root_s = root.to_str().unwrap();
    let out_file = root.join("out.txt");

    h.inscribe_yaml(&format!(
        r#"
ritual: idem-write
requires:
  - reagent: file
    action: write_text
    on: {{root: "{root_s}"}}
mana: {{requests: 0, tool_calls: 4}}
steps:
  - id: save
    operation: file.write_text
    arguments: {{root: "{root_s}", path: "out.txt", text: "hello"}}
return: {{out: "${{steps.save.output}}"}}
"#
    ));
    h.call(
        "grant",
        json!({"ritual": "idem-write", "scopes": [{"reagent": "file", "select": ["write_text"]}], "on": {"root": root_s}, "hold": "never"}),
    )
    .unwrap();

    let hash = h.call("contract", json!({"name": "idem-write"})).unwrap()["hash"]
        .as_str()
        .unwrap()
        .to_string();
    let args = json!({"root": root_s, "path": "out.txt", "text": "hello"});
    let args_hash = crate::util::canonical_sha256(&args);

    // 1. Applied fence without step checkpoint -> revive returns cached output without overwriting disk.
    let id_applied = "s-idem-applied";
    let fk1 = Core::compute_fence_key(id_applied, "save", "file.write_text", &args_hash);
    std::fs::write(&out_file, "sentinel").unwrap();
    {
        let db = h.core.db.lock().unwrap();
        db.execute(
            "INSERT INTO summons (id, ritual, version, hash, inputs, status, outcome, started, ended, principal_id) VALUES (?1,'idem-write',1,?2,'{}','ended','interrupted',1,2,'owner')",
            rusqlite::params![id_applied, hash],
        ).unwrap();
        db.execute(
            "INSERT INTO effect_fence (fence_key, summon, step, operation, effect, args_hash, state, output, evidence, updated) VALUES (?1,?2,'save','file.write_text','idempotent write',?3,'applied',?4,?5,2)",
            rusqlite::params![
                fk1,
                id_applied,
                args_hash,
                json!({"path":"out.txt","bytes":5}).to_string(),
                serde_json::to_string(&crate::records::Evidence::Reported {
                    observed: json!({"path":"out.txt","bytes":5}),
                }).unwrap(),
            ],
        ).unwrap();
    }
    let rev1 = h.call("revive", json!({"summon": id_applied})).unwrap()["summon"]
        .as_str()
        .unwrap()
        .to_string();
    let done1 = h.wait_run(&rev1);
    assert_eq!(done1["outcome"], "returned", "{done1}");
    assert_eq!(done1["result"]["out"]["bytes"], 5);
    assert_eq!(
        std::fs::read_to_string(&out_file).unwrap(),
        "sentinel",
        "cached applied fence must not re-execute file.write_text"
    );

    // 2. Dispatched idempotent fence -> revive safely re-dispatches and writes.
    let id_disp = "s-idem-dispatched";
    let fk2 = Core::compute_fence_key(id_disp, "save", "file.write_text", &args_hash);
    {
        let db = h.core.db.lock().unwrap();
        db.execute(
            "INSERT INTO summons (id, ritual, version, hash, inputs, status, outcome, started, ended, principal_id) VALUES (?1,'idem-write',1,?2,'{}','ended','interrupted',1,2,'owner')",
            rusqlite::params![id_disp, hash],
        ).unwrap();
        db.execute(
            "INSERT INTO effect_fence (fence_key, summon, step, operation, effect, args_hash, state, updated) VALUES (?1,?2,'save','file.write_text','idempotent write',?3,'dispatched',2)",
            rusqlite::params![fk2, id_disp, args_hash],
        ).unwrap();
    }
    let rev2 = h.call("revive", json!({"summon": id_disp})).unwrap()["summon"]
        .as_str()
        .unwrap()
        .to_string();
    let done2 = h.wait_run(&rev2);
    assert_eq!(done2["outcome"], "returned", "{done2}");
    assert_eq!(std::fs::read_to_string(&out_file).unwrap(), "hello");
}

#[test]
fn petition_for_missing_authority_grants_when_permitted() {
    let h = Home::new("");
    let root = h.root.join("workspace");
    std::fs::create_dir_all(&root).unwrap();
    let root_s = root.to_str().unwrap();

    h.inscribe_yaml(&format!(
        r#"
ritual: auth-pet
requires:
  - reagent: file
    action: write_text
    on: {{root: "{root_s}"}}
mana: {{requests: 0, tool_calls: 2}}
steps:
  - id: w
    operation: file.write_text
    arguments: {{root: "{root_s}", path: "hi.txt", text: "ok"}}
return: {{out: "${{steps.w.output}}"}}
"#
    ));

    // Invoking with petition_missing files an authority.grant petition and refuses.
    let err = h
        .call("invoke", json!({"target": "auth-pet", "petition_missing": true}))
        .unwrap_err();
    assert_eq!(err.code, "not_authorized");
    let pids = err.data["petitions"].as_array().unwrap();
    assert_eq!(pids.len(), 1);
    let pid = pids[0].as_str().unwrap().to_string();

    // Permitting the authority petition grants the scope (with default floor `always`).
    h.call("petition_decide", json!({"permit": true, "ids": [pid]}))
        .unwrap();
    let done = h.run(json!({"target": "auth-pet"}));
    assert_eq!(done["outcome"], "held", "{done}");
    let write_pets = h.call("petitions", json!({"status": "pending"})).unwrap();
    assert_eq!(write_pets.as_array().unwrap().len(), 1, "{write_pets}");
    let wp = write_pets[0]["id"].as_str().unwrap().to_string();
    h.call("petition_decide", json!({"permit": true, "ids": [wp]}))
        .unwrap();
    assert_eq!(std::fs::read_to_string(root.join("hi.txt")).unwrap(), "ok");
}

#[test]
fn operator_fence_reconciliation_and_petition_ttl_expiry() {
    let h = Home::new("petition_ttl: \"10s\"\n");

    // 1. Fence list & reconcile (apply / clear)
    let fk = Core::compute_fence_key("s-op", "step1", "file.append_jsonl", "abc");
    {
        let db = h.core.db.lock().unwrap();
        db.execute(
            "INSERT INTO effect_fence (fence_key, summon, step, operation, effect, args_hash, state, updated) VALUES (?1,'s-op','step1','file.append_jsonl','write','abc','dispatched',1)",
            rusqlite::params![fk],
        ).unwrap();
    }
    let list = h.call("fence_list", json!({"summon": "s-op"})).unwrap();
    assert_eq!(list.as_array().unwrap().len(), 1);
    assert_eq!(list[0]["state"], "dispatched");

    let applied = h.call("fence_resolve", json!({"fence_key": fk, "action": "applied"})).unwrap();
    assert_eq!(applied["state"], "applied");
    let list2 = h.call("fence_list", json!({"summon": "s-op"})).unwrap();
    assert_eq!(list2[0]["state"], "applied");

    let cleared = h.call("fence_resolve", json!({"fence_key": fk, "action": "clear"})).unwrap();
    assert_eq!(cleared["state"], "cleared");
    let list3 = h.call("fence_list", json!({"summon": "s-op"})).unwrap();
    assert_eq!(list3.as_array().unwrap().len(), 0);

    // 2. Petition TTL expiry marks overdue petitions expired on list
    let pid = h.core.propose(
        "s-ttl",
        "r-ttl",
        "step",
        "mail.move",
        "idempotent write",
        &json!({}),
        None,
        &[],
        &json!({}),
        &[],
        None,
        true,
        None,
        None,
        &[],
    ).unwrap();
    {
        let db = h.core.db.lock().unwrap();
        db.execute("UPDATE petitions SET expires = 1 WHERE id=?1", rusqlite::params![pid]).unwrap();
    }
    let pending = h.call("petitions", json!({"status": "pending"})).unwrap();
    assert!(pending.as_array().unwrap().is_empty(), "{pending}");
    let expired = h.call("petitions", json!({"status": "expired"})).unwrap();
    assert_eq!(expired.as_array().unwrap().len(), 1);
    assert_eq!(expired[0]["id"], pid);
}

#[test]
fn event_subscription_streams_backlog_and_live_events() {
    let h = super::test_home::Home::new("");
    let c = h.core.clone();
    let p = c.paths.clone();
    c.emit("sub-1", "step", "backlog", json!({"n": 1}));
    h.start_server();
    for _ in 0..40 {
        if std::os::unix::net::UnixStream::connect(p.socket()).is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }

    let rx = crate::rpc::Client::subscribe(&p, Some("sub-1"), 0, false).unwrap();
    let first = rx.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(first["kind"], "step");
    assert_eq!(first["text"], "backlog");
    assert_eq!(first["data"]["n"], 1);

    c.emit("other", "step", "ignored", json!({}));
    c.emit("sub-1", "done", "live", json!({"n": 2}));
    let second = rx.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(second["kind"], "done");
    assert_eq!(second["text"], "live");
    assert_eq!(second["data"]["n"], 2);

    drop(rx);
}

#[test]
fn revive_does_not_repeat_non_idempotent_writes_inside_child_rituals() {
    let h = Home::new("");
    let root = h.root.join("workspace");
    std::fs::create_dir_all(&root).unwrap();
    let root_s = root.to_str().unwrap();
    let log_file = root.join("child.jsonl");

    h.inscribe_yaml(&format!(
        r#"
ritual: kid
requires:
  - reagent: file
    action: append_jsonl
    on: {{root: "{root_s}"}}
mana: {{requests: 0, tool_calls: 4}}
steps:
  - id: first
    operation: file.append_jsonl
    arguments: {{root: "{root_s}", path: "child.jsonl", record: {{step: "first"}}}}
  - id: second
    operation: file.append_jsonl
    arguments: {{root: "{root_s}", path: "child.jsonl", record: {{step: "second"}}}}
return: {{done: true}}
"#
    ));
    h.inscribe_yaml(&format!(
        r#"
ritual: dad
requires:
  - reagent: file
    action: append_jsonl
    on: {{root: "{root_s}"}}
mana: {{requests: 0, tool_calls: 1}}
steps:
  - id: call
    ritual: kid
    arguments: {{}}
return: {{ok: true}}
"#
    ));
    h.call(
        "grant",
        json!({"ritual": "dad", "scopes": [{"reagent": "file", "select": ["append_jsonl"]}], "on": {"root": root_s}, "hold": "never"}),
    )
    .unwrap();

    // First run exhausts tool_calls=1 after `kid`'s first append.
    let d1 = h.run(json!({"target": "dad", "args": {}}));
    let s1 = d1["id"].as_str().unwrap().to_string();
    assert_eq!(d1["outcome"], "exhausted", "{d1}");
    assert_eq!(std::fs::read_to_string(&log_file).unwrap(), "{\"step\":\"first\"}\n");

    // Revive runs again; `kid.first` must hit the copied child fence and NOT append twice.
    let s2 = h.call("revive", json!({"summon": s1})).unwrap()["summon"]
        .as_str()
        .unwrap()
        .to_string();
    let d2 = h.wait_run(&s2);
    assert_eq!(d2["outcome"], "exhausted", "{d2}");
    assert_eq!(
        std::fs::read_to_string(&log_file).unwrap(),
        "{\"step\":\"first\"}\n",
        "child write was repeated on revive"
    );
}

#[test]
fn identical_writes_in_each_loop_and_idless_steps_all_execute() {
    let h = Home::new("");
    let root = h.root.join("workspace");
    std::fs::create_dir_all(&root).unwrap();
    let root_s = root.to_str().unwrap();
    let log_file = root.join("ticks.jsonl");

    h.inscribe_yaml(&format!(
        r#"
ritual: ticks
inputs:
  items: {{type: array, default: [1, 2, 3]}}
requires:
  - reagent: file
    action: append_jsonl
    on: {{root: "{root_s}"}}
mana: {{requests: 0, tool_calls: 10, items: 10}}
steps:
  - id: loop
    each: x in inputs.items
    steps:
      - id: w
        operation: file.append_jsonl
        arguments: {{root: "{root_s}", path: "ticks.jsonl", record: {{tick: 1}}}}
  - id: w1
    operation: file.append_jsonl
    arguments: {{root: "{root_s}", path: "ticks.jsonl", record: {{tick: 2}}}}
  - id: w2
    operation: file.append_jsonl
    arguments: {{root: "{root_s}", path: "ticks.jsonl", record: {{tick: 2}}}}
return: {{ok: true}}
"#
    ));
    h.call(
        "grant",
        json!({"ritual": "ticks", "scopes": [{"reagent": "file", "select": ["append_jsonl"]}], "on": {"root": root_s}, "hold": "never"}),
    )
    .unwrap();

    let d = h.run(json!({"target": "ticks", "args": {}}));
    assert_eq!(d["outcome"], "returned", "{d}");
    let lines: Vec<String> = std::fs::read_to_string(&log_file)
        .unwrap()
        .lines()
        .map(String::from)
        .collect();
    assert_eq!(
        lines,
        vec![
            "{\"tick\":1}",
            "{\"tick\":1}",
            "{\"tick\":1}",
            "{\"tick\":2}",
            "{\"tick\":2}",
        ]
    );
}

#[test]
fn revive_preserves_child_model_limits_and_caller() {
    let h = Home::new("");
    h.inscribe_yaml(
        r#"
ritual: child-m
model: mock/child-model
mana: {requests: 2}
steps:
  - id: ask
    model:
      prompt: "hello"
return: {out: "${steps.ask.output}"}
"#,
    );
    h.inscribe_yaml(
        r#"
ritual: parent-m
model: mock/parent-model
mana: {requests: 2}
steps:
  - id: call
    ritual: child-m
    arguments: {}
return: {out: "${steps.call.output.out}"}
"#,
    );

    // Invoke with tighter limit (requests: 0) and a familiar caller, NO model override.
    let d1 = h.run(json!({"target": "parent-m", "args": {}, "limits": {"requests": 0}, "caller": "familiar:alpha"}));
    let s1 = d1["id"].as_str().unwrap().to_string();
    assert_eq!(d1["outcome"], "exhausted", "{d1}");
    assert_eq!(d1["familiar"], "familiar:alpha");

    // Revive must preserve caller attribution, tighter requests: 0 limit, and
    // child's own `mock/child-model` (not overwritten by `mock/parent-model`).
    let s2 = h.call("revive", json!({"summon": s1})).unwrap()["summon"]
        .as_str()
        .unwrap()
        .to_string();
    let d2 = h.wait_run(&s2);
    assert_eq!(d2["outcome"], "exhausted", "{d2}");
    assert_eq!(d2["familiar"], "familiar:alpha");
    let child_model: String = h
        .core
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT model FROM summons WHERE parent=?1 LIMIT 1",
            rusqlite::params![s2],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(child_model, "mock/child-model");
}

#[test]
fn session_bid_charges_tokens_even_when_schema_check_fails() {
    let h = Home::new("");
    let sid = h
        .call(
            "session_open",
            json!({"model": "mock/s", "mana": {"requests": 5, "tokens": 10000}}),
        )
        .unwrap()["session"]
        .as_str()
        .unwrap()
        .to_string();
    // Mock returns `{"x": 0}`, which fails the `minimum: 5` schema check.
    let err = h
        .call(
            "session_bid",
            json!({
                "session": sid,
                "prompt": "give me json",
                "schema": {"type": "object", "required": ["x"], "properties": {"x": {"type": "integer", "minimum": 5}}}
            }),
        )
        .unwrap_err();
    assert_eq!(err.code, "invalid_input");
    let state = h.call("session_get", json!({"session": sid})).unwrap();
    assert!(
        state["used_tokens"].as_u64().unwrap_or(0) > 0,
        "tokens must be charged even when schema validation fails: {state}"
    );
    assert_eq!(state["used_requests"], 1);
}

#[test]
fn legacy_undeclared_fingerprint_does_not_refuse_preview() {
    let h = super::test_home::Home::new("");
    h.inscribe_def(json!({
        "ritual": "attune-legacy-fingerprint",
        "model": "mock/keyword",
        "drift": {"on_mismatch": "refuse"},
        "steps": [{"id": "answer", "model": {"prompt": "hello"}}],
    }), false);
    let old_fingerprint = json!({
        "sites": {"mock/keyword": {"backend": "mock", "model": "keyword", "digest": "mock"}},
    });
    h.core.db.lock().unwrap().execute(
        "INSERT INTO baselines (ritual, version, model, set_name, set_hash, set_json, fingerprint, account, created)
         VALUES ('attune-legacy-fingerprint', 1, 'mock/keyword', 's', 'h', '{}', ?1, '{}', 0)",
        rusqlite::params![old_fingerprint.to_string()],
    ).unwrap();
    let preview = h.call("rehearse", json!({"target": "attune-legacy-fingerprint"})).unwrap();
    assert_eq!(preview["refused"], Value::Null, "{preview}");
}

#[test]
fn preview_refuses_schema_step_on_schema_none() {
    let h = super::test_home::Home::new(
        "providers:\n  attune-refuse: {url: 'http://127.0.0.1:9', attunement: {schema: none}}\n",
    );
    h.inscribe_def(json!({
        "ritual": "attune-schema-child",
        "model": "openai/test",
        "steps": [{"id": "structured", "model": {"prompt": "hello", "schema": {"type": "object"}}}],
    }), false);
    h.inscribe_def(json!({
        "ritual": "attune-schema-parent",
        "steps": [{"id": "call-child", "ritual": "attune-schema-child"}],
    }), false);
    let params = json!({"target": "attune-schema-parent", "model": "attune-refuse/m"});
    for command in ["rehearse", "invoke"] {
        let err = h.call(command, params.clone()).unwrap_err();
        assert_eq!((err.code.as_str(), err.exit), ("invalid_input", 2));
        for expected in ["call-child", "structured", "provider `attune-refuse`", "schema: none"] {
            assert!(err.message.contains(expected), "{}", err.message);
        }
    }
    let count: u64 = h.core.db.lock().unwrap()
        .query_row("SELECT COUNT(*) FROM summons", [], |r| r.get(0)).unwrap();
    assert_eq!(count, 0);
}

#[test]
fn builtin_model_is_undeclared() {
    let h = super::test_home::Home::new("");
    h.inscribe_def(json!({
        "ritual": "attune-routes",
        "inputs": {"route": {"type": "string"}},
        "steps": [{
            "id": "answer",
            "model": {
                "prompt": "hello",
                "schema": {"type": "object"},
                "one_of": ["openai/x", "ollama/x"],
                "choose": "${inputs.route}",
            },
        }],
    }), false);
    let preview = h.call("rehearse", json!({
        "target": "attune-routes", "args": {"route": "openai/x"},
    })).unwrap();
    assert_eq!(preview["attunement"], json!([
        {"step": "answer", "model": "openai/x", "attunement": "undeclared", "problems": []},
        {"step": "answer", "model": "ollama/x", "attunement": "undeclared", "problems": []},
    ]));
}

#[test]
fn run_admission_checks_settings_on_resolved_model_sites() {
    let h = super::test_home::Home::new(
        "providers:\n  settings-test: {kind: openai, url: 'http://127.0.0.1:9'}\n",
    );
    h.inscribe_def(
        json!({
            "ritual": "settings-child",
            "model": "ollama/model",
            "settings": {"num_ctx": 16384},
            "steps": [{"id": "expand", "each": "item in [1]", "steps": [
                {"id": "answer", "model": {"prompt": "hello"}}
            ]}],
        }),
        false,
    );
    h.inscribe_def(
        json!({
            "ritual": "settings-parent",
            "steps": [{"id": "call-child", "ritual": "settings-child"}],
        }),
        false,
    );
    let err = h
        .call(
            "invoke",
            json!({"target": "settings-parent", "model": "settings-test/model"}),
        )
        .unwrap_err();
    assert_eq!((err.code.as_str(), err.exit), ("invalid_input", 2));
    for part in ["call-child", "expand/answer", "num_ctx", "openai"] {
        assert!(err.message.contains(part), "{}", err.message);
    }
    h.call("rehearse", json!({"target": "settings-parent"}))
        .unwrap();

    h.inscribe_def(
        json!({
            "ritual": "settings-pinned",
            "settings": {"num_ctx": 16384},
            "steps": [{"id": "fixed", "model": {"name": "ollama/model", "prompt": "hello"}}],
        }),
        false,
    );
    h.inscribe_def(
        json!({
            "ritual": "settings-pinned-parent",
            "steps": [{"id": "call-child", "ritual": "settings-pinned"}],
        }),
        false,
    );
    h.call("rehearse", json!({"target": "settings-pinned-parent", "model": "settings-test/model"}))
        .unwrap();
    let err = h.call("invoke", json!({
        "target": "settings-pinned-parent", "model": "settings-test/model",
        "settings": {"num_predict": "0"},
    })).unwrap_err();
    assert_eq!((err.code.as_str(), err.exit), ("invalid_input", 2));
    assert!(err.message.contains("fixed") && err.message.contains("ollama/model"), "{}", err.message);

    let summons: i64 = h.core.db.lock().unwrap()
        .query_row("SELECT COUNT(*) FROM summons", [], |row| row.get(0)).unwrap();
    assert_eq!(summons, 0);
}

#[test]
fn cost_budget_fails_closed_on_unpriced_model_before_dispatch() {
    let h = Home::new("");
    let f = h.root.join("unpriced.yaml");
    std::fs::write(
        &f,
        r#"
ritual: unpriced-check
model: openai/gpt-4.1-mini
mana: {requests: 1, cost: "$0.01", time: 1m}
steps:
  - id: ask
    model:
      instructions: "reply"
      prompt: "hi"
return:
  ans: "${steps.ask.output}"
"#,
    )
    .unwrap();
    let reh = h
        .call("rehearse", json!({"target": f.to_str().unwrap()}))
        .unwrap();
    assert_eq!(reh["pricing"]["openai/gpt-4.1-mini"], "unpriced");
    assert!(
        reh["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w.as_str().unwrap_or("").contains("pricing:")),
        "rehearse should warn on unpriced model with mana.cost: {reh}"
    );
    let ended = h.run(json!({"target": f.to_str().unwrap()}));
    assert_eq!(ended["outcome"], "failed", "{ended}");
    assert_eq!(ended["requests"], 0, "must fail closed before dispatch: {ended}");
    assert!(
        ended["error"].as_str().unwrap_or("").contains("pricing:"),
        "{ended}"
    );
}

#[test]
fn cost_budget_charges_rate_card_and_exhausts_on_overrun() {
    let h = Home::new(
        "pricing:\n  \"mock/keyword\":\n    input_per_mtok_usd: 10000.0\n    output_per_mtok_usd: 10000.0\n",
    );
    let f = h.root.join("priced.yaml");
    std::fs::write(
        &f,
        r#"
ritual: priced-check
model: mock/keyword
mana: {requests: 2, cost: "$0.0001", time: 1m}
steps:
  - id: ask
    model:
      instructions: "pick"
      prompt: "hello world this has several tokens"
      schema:
        type: object
        properties: {choice: {type: string, enum: [hello, other]}}
        required: [choice]
return:
  choice: "${steps.ask.output.choice}"
"#,
    )
    .unwrap();
    let ended = h.run(json!({"target": f.to_str().unwrap()}));
    assert_eq!(ended["outcome"], "exhausted", "{ended}");
    assert!(
        ended["cost_microusd"].as_u64().unwrap_or(0) > 100,
        "expected cost_microusd > 100: {ended}"
    );
}

#[test]
fn session_cost_budget_enforces_pricing_and_cap() {
    let h = Home::new(
        "pricing:\n  \"mock/keyword\":\n    input_per_mtok_usd: 10000.0\n    output_per_mtok_usd: 10000.0\n",
    );
    let opened = h
        .call(
            "session_open",
            json!({"model": "mock/keyword", "mana": {"requests": 5, "cost": "$0.0001"}}),
        )
        .unwrap();
    let sid = opened["session"].as_str().unwrap().to_string();
    let err = h
        .call(
            "session_bid",
            json!({"session": sid, "prompt": "hello world this exceeds budget"}),
        )
        .unwrap_err();
    assert_eq!(err.code, "exhausted", "{err:?}");
    let state = h.call("session_get", json!({"session": sid})).unwrap();
    assert!(
        state["used_cost_microusd"].as_u64().unwrap_or(0) > 100,
        "expected used_cost_microusd > 100: {state}"
    );
}

#[test]
fn failed_items_in_a_lenient_each_warn_on_the_parent_record() {
    let h = super::test_home::Home::new("");
    h.inscribe_def(
        json!({
            "ritual": "lenient-child", "inputs": {"rows": {"type": "list"}},
            "steps": [{"id": "rows", "each": "r in inputs.rows", "on_failure": "continue", "steps": [
                {"id": "a", "operation": "data.get", "arguments": {"value": "${r}", "path": "/a"}}
            ]}],
            "return": {"n": "${steps.rows.counts.returned}", "failed": "${steps.rows.counts.failed}"},
        }),
        false,
    );
    h.inscribe_def(
        json!({
            "ritual": "lenient-parent", "inputs": {"rows": {"type": "list"}},
            "steps": [{"id": "child", "ritual": "lenient-child", "arguments": {"rows": "${inputs.rows}"}}],
            "return": {"n": "${steps.child.output.n}"},
        }),
        false,
    );
    let rec = h.run(json!({"target": "lenient-parent", "args": {"rows": [{"a": 1}, {"b": 2}, {"a": 3}]}}));
    assert_eq!(rec["outcome"], "returned", "{rec}");
    let warnings = rec["warnings"].as_array().cloned().unwrap_or_default();
    assert_eq!(warnings.len(), 1, "{rec}");
    let w = warnings[0].as_str().unwrap();
    assert!(w.contains("rows: 1 of 3 items failed"), "{w}");
    assert!(w.contains("(1)"), "names the first failed item: {w}");
    assert!(w.contains("in lenient-child"), "{w}");
    let brief = h.call("get", json!({"summon": rec["id"], "brief": true})).unwrap();
    assert_eq!(brief["warnings"], json!(warnings));
}

#[test]
fn a_record_lists_effects_but_not_pure_steps() {
    let h = super::test_home::Home::new("");
    h.inscribe_def(
        json!({"ritual": "pure-only", "steps": [
            {"id": "a", "operation": "data.trim", "arguments": {"text": " a "}},
            {"id": "b", "operation": "data.count", "arguments": {"value": "${steps.a.output}"}}],
            "return": {"b": "${steps.b.output}"}}),
        false,
    );
    let rec = h.run(json!({"target": "pure-only"}));
    assert_eq!(rec["outcome"], "returned", "{rec}");
    assert_eq!(rec["effects"], json!([]), "{rec}");
    // The steps are still in the event log.
    let events = h.call("events", json!({"summon": rec["id"]})).unwrap();
    let ops = events.as_array().unwrap().iter().filter(|e| e["kind"] == "op").count();
    assert_eq!(ops, 2, "{events}");
}

#[test]
fn run_tree_queries_use_indexes_not_scans() {
    let h = super::test_home::Home::new("");
    let db = h.core.db.lock().unwrap();
    for sql in [TREE_EFFECTS_SQL, TREE_PETITIONS_SQL, TREE_EACH_FAILED_SQL] {
        let mut q = db.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
        let plan: Vec<String> = q
            .query_map(["s-x"], |r| r.get::<_, String>(3))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert!(plan.iter().any(|l| l.contains("idx_summons_parent")), "{plan:?}");
        assert!(
            !plan.iter().any(|l| l.starts_with("SCAN e") || l.starts_with("SCAN p") || l.starts_with("SCAN s")),
            "a run's record must not scan every event, petition or summon: {plan:?}"
        );
    }
    let mut q = db.prepare("EXPLAIN QUERY PLAN SELECT id FROM summons WHERE parent = ?1 ORDER BY started").unwrap();
    let plan: Vec<String> = q.query_map(["s-x"], |r| r.get::<_, String>(3)).unwrap().map(Result::unwrap).collect();
    assert!(plan.iter().any(|l| l.contains("idx_summons_parent")), "{plan:?}");
}

#[test]
fn compile_and_inscribe_warn_about_an_unbounded_loop() {
    let h = super::test_home::Home::new("");
    let def = json!({
        "ritual": "loose-loop", "model": "mock/keyword", "inputs": {"xs": {"type": "list"}},
        "steps": [
            {"id": "judged", "each": "x in inputs.xs", "steps": [{"id": "say", "model": {"prompt": "about ${x}"}}]},
            {"id": "n", "operation": "data.count", "arguments": {"value": "${steps.judged.output}"}},
        ],
        "return": {"n": "${steps.n.output}"},
    });
    let compiled = h.call("compile", json!({"definition": def.to_string()})).unwrap();
    let w = compiled["warnings"][0].as_str().unwrap_or_default();
    assert!(w.contains("each `judged` has no `keep:`") && w.contains("`keep: []`"), "{compiled}");
    let path = h.root.join("loose.json");
    std::fs::write(&path, def.to_string()).unwrap();
    let saved = h.call("inscribe", json!({"path": path.to_str().unwrap(), "cwd": "/"})).unwrap();
    assert_eq!(saved["warnings"], compiled["warnings"], "{saved}");
}

#[test]
fn inscribing_a_directory_orders_children_before_parents() {
    let h = super::test_home::Home::new("");
    let dir = h.root.join("rituals");
    std::fs::create_dir_all(&dir).unwrap();
    let leaf = "ritual: c-leaf\nsteps:\n  - {id: t, operation: data.trim, arguments: {text: ' a '}}\nreturn: {t: \"${steps.t.output}\"}\n";
    let mid = "ritual: b-mid\nsteps:\n  - {id: l, ritual: c-leaf}\nreturn: {t: \"${steps.l.output.t}\"}\n";
    let top = "ritual: a-top\nsteps:\n  - {id: m, ritual: b-mid}\n  - {id: l, ritual: c-leaf}\nreturn: {t: \"${steps.m.output.t}\"}\n";
    std::fs::write(dir.join("a-top.yaml"), top).unwrap();
    std::fs::write(dir.join("b-mid.yml"), mid).unwrap();
    std::fs::write(dir.join("c-leaf.yaml"), leaf).unwrap();
    std::fs::write(dir.join("a-top.drill.yaml"), "not: a ritual\n").unwrap();
    std::fs::write(dir.join("big.rite.yaml"), "not: a ritual\n").unwrap();
    let out = h.call("inscribe", json!({"path": dir.to_str().unwrap(), "cwd": "/"})).unwrap();
    let order: Vec<&str> = out["inscribed"].as_array().unwrap().iter().map(|r| r["ritual"].as_str().unwrap()).collect();
    assert_eq!(order, ["c-leaf", "b-mid", "a-top"], "{out}");
    let rec = h.run(json!({"target": "a-top"}));
    assert_eq!(rec["result"]["t"], "a", "{rec}");
    // Again: nothing changed.
    let again = h.call("inscribe", json!({"path": dir.to_str().unwrap(), "cwd": "/"})).unwrap();
    assert!(again["inscribed"].as_array().unwrap().iter().all(|r| r["unchanged"] == true), "{again}");
}

#[test]
fn inscribing_a_directory_with_a_cycle_names_it_and_inscribes_nothing() {
    let h = super::test_home::Home::new("");
    let dir = h.root.join("cyclic");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("p.yaml"), "ritual: p\nsteps:\n  - {id: q, ritual: q}\n").unwrap();
    std::fs::write(dir.join("q.yaml"), "ritual: q\nsteps:\n  - {id: p, ritual: p}\n").unwrap();
    std::fs::write(dir.join("r.yaml"), "ritual: r\nsteps:\n  - {id: t, operation: data.trim, arguments: {text: x}}\n").unwrap();
    let err = h.call("inscribe", json!({"path": dir.to_str().unwrap(), "cwd": "/"})).unwrap_err();
    assert!(err.message.contains("p -> q -> p") || err.message.contains("q -> p -> q"), "{}", err.message);
    assert_eq!(h.call("rituals", json!({})).unwrap().as_array().map(Vec::len), Some(0));
}

#[test]
fn grant_check_lists_what_a_ritual_and_its_children_still_need() {
    let h = super::test_home::Home::new("");
    let ws = h.root.join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let root = ws.to_str().unwrap().to_string();
    let req = format!("requires:\n  - {{reagent: file, action: read_text, on: {{root: {root}}}}}\n");
    let leaf = format!("ritual: reader\n{req}steps:\n  - {{id: r, operation: file.read_text, arguments: {{root: {root}, path: a.txt}}}}\nreturn: {{t: \"${{steps.r.output.text}}\"}}\n");
    let top = format!("ritual: wrapper\n{req}steps:\n  - {{id: c, ritual: reader}}\nreturn: {{t: \"${{steps.c.output.t}}\"}}\n");
    let dir = h.root.join("pair");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("reader.yaml"), leaf).unwrap();
    std::fs::write(dir.join("wrapper.yaml"), top).unwrap();
    h.call("inscribe", json!({"path": dir.to_str().unwrap(), "cwd": "/"})).unwrap();
    let before = h.call("grant_check", json!({"ritual": "wrapper"})).unwrap();
    assert_eq!(before["ready"], false, "{before}");
    let rows = before["rituals"].as_array().unwrap();
    assert_eq!(rows[0]["ritual"], "wrapper");
    assert_eq!(rows[1]["ritual"], "reader");
    assert_eq!(rows[1]["called_by"], "wrapper");
    let cmd = rows[0]["grant_commands"][0].as_str().unwrap();
    assert_eq!(cmd, format!("summonr allow wrapper --from file --select read_text --on root={root}"));
    h.call("grant", json!({"ritual": "wrapper", "scopes": [{"reagent": "file", "select": ["read_text"]}], "on": {"root": root}})).unwrap();
    let after = h.call("grant_check", json!({"ritual": "wrapper"})).unwrap();
    assert_eq!(after["ready"], true, "a child runs under its caller's grants: {after}");
    assert_eq!(after["rituals"][0]["missing"], json!([]));
    let all = h.call("grant_check", json!({})).unwrap();
    assert_eq!(all["rituals"].as_array().unwrap().len(), 2, "{all}");
}

const NEED_LIST: &str = r#"ritual: need-list
inputs: {root: string}
requires:
  - {reagent: file, action: stat, on: {root: "${inputs.root}"}}
  - {reagent: file, action: list, on: {root: "${inputs.root}"}}
mana: {requests: 0, tool_calls: 5}
steps:
  - id: s
    operation: file.stat
    arguments: {root: "${inputs.root}", path: ""}
  - id: l
    operation: file.list
    arguments: {root: "${inputs.root}", path: ""}
return: {s: "${steps.s.output}"}
"#;

fn grant_file(h: &super::test_home::Home, ritual: &str, action: &str, on: Value) {
    h.call("grant", json!({"ritual": ritual, "scopes": [{"reagent": "file", "select": [action]}], "on": on})).unwrap();
}

/// Run admission's own answer, for comparison with `grant_check`.
fn admitted(h: &super::test_home::Home, ritual: &str, args: Value) -> bool {
    match h.call("invoke", json!({"target": ritual, "args": args})) {
        Ok(started) => {
            h.wait_run(started["summon"].as_str().unwrap());
            true
        }
        Err(e) => {
            assert_eq!(e.code, "not_authorized", "{e:?}");
            false
        }
    }
}

#[test]
fn grant_check_never_counts_an_input_scoped_requirement_as_granted_without_inputs() {
    let h = super::test_home::Home::new("");
    let dir = h.root.join("listed");
    std::fs::create_dir_all(&dir).unwrap();
    let dir = dir.to_str().unwrap().to_string();
    h.inscribe_yaml(NEED_LIST);
    grant_file(&h, "need-list", "stat", json!({"root": dir}));

    // Without inputs: nothing grants `list` at all, so it is missing, with a
    // placeholder for the root; `stat` is granted for one root only.
    let c = h.call("grant_check", json!({"ritual": "need-list"})).unwrap();
    assert_eq!(c["ready"], false, "{c}");
    assert_eq!(c["depends_on_inputs"], false, "{c}");
    let row = &c["rituals"][0];
    assert_eq!(row["missing"], json!(["file.list on root=${inputs.root}"]), "{c}");
    assert_eq!(row["grant_commands"], json!(["summonr allow need-list --from file --select list --on root=<inputs.root>"]), "{c}");
    assert_eq!(row["depends_on_inputs"], json!(["file.stat on root=${inputs.root}"]), "{c}");
    assert_eq!(row["scoped_by_inputs"], json!(["file.stat", "file.list"]), "{c}");

    // With the run's inputs: a definite answer that agrees with admission.
    let c = h.call("grant_check", json!({"ritual": "need-list", "args": {"root": dir}})).unwrap();
    assert_eq!(c["ready"], false, "{c}");
    assert_eq!(c["rituals"][0]["missing"], json!([format!("file.list on root={dir}")]), "{c}");
    assert_eq!(c["rituals"][0]["grant_commands"], json!([format!("summonr allow need-list --from file --select list --on root={dir}")]), "{c}");
    assert_eq!(c["rituals"][0]["scoped_by_inputs"], json!([]), "{c}");
    assert!(!admitted(&h, "need-list", json!({"root": dir})));

    // Granted for that root: ready there, unknown without inputs, missing elsewhere.
    grant_file(&h, "need-list", "list", json!({"root": dir}));
    let c = h.call("grant_check", json!({"ritual": "need-list", "args": {"root": dir}})).unwrap();
    assert_eq!(c["ready"], true, "{c}");
    assert!(admitted(&h, "need-list", json!({"root": dir})));
    let c = h.call("grant_check", json!({"ritual": "need-list"})).unwrap();
    assert_eq!(c["ready"], false, "{c}");
    assert_eq!(c["depends_on_inputs"], true, "{c}");
    assert_eq!(c["rituals"][0]["missing"], json!([]), "{c}");
    let other = h.root.to_str().unwrap();
    let c = h.call("grant_check", json!({"ritual": "need-list", "args": {"root": other}})).unwrap();
    assert_eq!(c["ready"], false, "{c}");
    assert_eq!(c["rituals"][0]["missing"].as_array().unwrap().len(), 2, "{c}");
    assert!(!admitted(&h, "need-list", json!({"root": other})));

    // A directory grant covers the roots beneath it, as at admission.
    let sub = format!("{dir}/sub");
    std::fs::create_dir_all(&sub).unwrap();
    let c = h.call("grant_check", json!({"ritual": "need-list", "args": {"root": sub}})).unwrap();
    assert_eq!(c["ready"], false, "{c}");
    for action in ["stat", "list"] {
        grant_file(&h, "need-list", action, json!({"under": dir}));
    }
    let c = h.call("grant_check", json!({"ritual": "need-list", "args": {"root": sub}})).unwrap();
    assert_eq!(c["ready"], true, "{c}");
    assert!(admitted(&h, "need-list", json!({"root": sub})));

    // describe_ritual's contract does not call it granted either.
    let contract = h.call("contract", json!({"name": "need-list"})).unwrap();
    assert_ne!(contract["authority"], "granted", "{contract}");
    assert_eq!(contract["authority"]["missing"], json!([]), "{contract}");
    assert_eq!(contract["authority"]["depends_on_inputs"].as_array().unwrap().len(), 2, "{contract}");

    // Inputs are resolved as `run` resolves them, and name one ritual.
    let e = h.call("grant_check", json!({"ritual": "need-list", "args": {"nope": "x"}})).unwrap_err();
    assert_eq!(e.code, "invalid_input", "{e:?}");
    let e = h.call("grant_check", json!({"args": {"root": dir}})).unwrap_err();
    assert_eq!(e.code, "invalid_input", "{e:?}");
}

#[test]
fn an_input_scoped_atom_is_covered_for_every_input_only_by_a_grant_that_ignores_the_input() {
    use super::grants::{atom_standing, Standing};
    let atom = |reagent: &str, on: &[(&str, &str)]| Grant {
        reagent: reagent.into(),
        action: "search".into(),
        on: on.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
        ..Grant::default()
    };
    let need = atom("mail", &[("folder", "${inputs.folder}"), ("account", "work")]);
    // Unscoped, or scoped only by a fixed key: covered whatever the input.
    assert_eq!(atom_standing(&[atom("mail", &[])], &need), Standing::Covered);
    assert_eq!(atom_standing(&[atom("mail", &[("account", "work")])], &need), Standing::Covered);
    // A grant naming the templated key, even with the template's own text,
    // covers some renderings only.
    assert_eq!(atom_standing(&[atom("mail", &[("folder", "${inputs.folder}")])], &need), Standing::DependsOnInputs);
    assert_eq!(atom_standing(&[atom("mail", &[("folder", "Inbox")])], &need), Standing::DependsOnInputs);
    // A fixed key that does not match rules every rendering out.
    assert_eq!(atom_standing(&[atom("mail", &[("folder", "Inbox"), ("account", "home")])], &need), Standing::Missing);
    assert_eq!(atom_standing(&[], &need), Standing::Missing);
    // A directory grant's `under` is checked against a templated root.
    let need = atom("file", &[("root", "${inputs.root}")]);
    assert_eq!(atom_standing(&[atom("file", &[("under", "/srv")])], &need), Standing::DependsOnInputs);
}

#[test]
fn grant_check_with_inputs_renders_a_child_as_the_runtime_calls_it() {
    let h = super::test_home::Home::new("");
    let (a, b) = (h.root.join("a"), h.root.join("b"));
    std::fs::create_dir_all(&a).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    let (a, b) = (a.to_str().unwrap().to_string(), b.to_str().unwrap().to_string());
    let dir = h.root.join("tree");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("inner.yaml"), r#"ritual: inner
inputs: {root: string}
requires:
  - {reagent: file, action: list, on: {root: "${inputs.root}"}}
mana: {requests: 0, tool_calls: 5}
steps:
  - {id: l, operation: file.list, arguments: {root: "${inputs.root}", path: ""}}
return: {n: "${steps.l.output}"}
"#).unwrap();
    // The caller's grants are narrowed to `root`; the child is handed `other`.
    std::fs::write(dir.join("outer.yaml"), r#"ritual: outer
inputs: {root: string, other: string}
requires:
  - {reagent: file, action: list, on: {root: "${inputs.root}"}}
mana: {requests: 0, tool_calls: 5}
steps:
  - {id: c, ritual: inner, arguments: {root: "${inputs.other}"}}
return: {n: "${steps.c.output.n}"}
"#).unwrap();
    h.call("inscribe", json!({"path": dir.to_str().unwrap(), "cwd": "/"})).unwrap();
    grant_file(&h, "outer", "list", json!({"root": a}));

    let c = h.call("grant_check", json!({"ritual": "outer"})).unwrap();
    assert_eq!(c["ready"], false, "{c}");
    assert_eq!(c["depends_on_inputs"], true, "{c}");
    assert_eq!(c["rituals"][1]["ritual"], "inner", "{c}");
    assert_eq!(c["rituals"][1]["under_caller"]["depends_on_inputs"], json!(["file.list on root=${inputs.root}"]), "{c}");

    // The child is handed the root its caller holds: ready, and it runs.
    let c = h.call("grant_check", json!({"ritual": "outer", "args": {"root": a, "other": a}})).unwrap();
    assert_eq!(c["ready"], true, "{c}");
    assert_eq!(c["rituals"][1]["under_caller"], json!({"missing": [], "depends_on_inputs": []}), "{c}");
    let run = h.run(json!({"target": "outer", "args": {"root": a, "other": a}}));
    assert_eq!(run["outcome"], "returned", "{run}");

    // Handed another root: the caller is admitted, but the child is not
    // covered by what its caller holds, and the run fails there.
    let c = h.call("grant_check", json!({"ritual": "outer", "args": {"root": a, "other": b}})).unwrap();
    assert_eq!(c["ready"], false, "{c}");
    assert_eq!(c["depends_on_inputs"], false, "{c}");
    assert_eq!(c["rituals"][0]["missing"], json!([]), "{c}");
    assert_eq!(c["rituals"][1]["under_caller"]["missing"], json!([format!("file.list on root={b}")]), "{c}");
    let run = h.run(json!({"target": "outer", "args": {"root": a, "other": b}}));
    assert_ne!(run["outcome"], "returned", "{run}");
}

#[test]
fn a_dropped_waiting_client_is_noticed_and_a_finished_wait_is_not() {
    use std::os::unix::net::UnixStream;
    use std::sync::atomic::{AtomicBool, AtomicUsize};
    // The client goes away mid-wait: the watcher reports it once.
    let (core_end, client_end) = UnixStream::pair().unwrap();
    let done = Arc::new(AtomicBool::new(false));
    let dropped = Arc::new(AtomicUsize::new(0));
    let d = dropped.clone();
    let watcher = watch_for_drop(&core_end, done.clone(), move || {
        d.fetch_add(1, Ordering::SeqCst);
    })
    .unwrap();
    drop(client_end);
    watcher.join().unwrap();
    assert_eq!(dropped.load(Ordering::SeqCst), 1);
    // The wait finished first: nothing is cancelled when the client leaves after.
    let (core_end, client_end) = UnixStream::pair().unwrap();
    let done = Arc::new(AtomicBool::new(false));
    let dropped = Arc::new(AtomicUsize::new(0));
    let d = dropped.clone();
    let watcher = watch_for_drop(&core_end, done.clone(), move || {
        d.fetch_add(1, Ordering::SeqCst);
    })
    .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(150));
    done.store(true, Ordering::SeqCst);
    watcher.join().unwrap();
    drop(client_end);
    assert_eq!(dropped.load(Ordering::SeqCst), 0);
}

#[test]
fn history_children_recursive_lists_the_whole_tree_depth_first() {
    let h = super::test_home::Home::new("");
    let dir = h.root.join("tree");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("leaf.yaml"), "ritual: leaf\nsteps:\n  - {id: t, operation: data.trim, arguments: {text: ' a '}}\nreturn: {t: \"${steps.t.output}\"}\n").unwrap();
    std::fs::write(dir.join("mid.yaml"), "ritual: mid\nsteps:\n  - {id: l, ritual: leaf}\nreturn: {t: \"${steps.l.output.t}\"}\n").unwrap();
    std::fs::write(dir.join("top.yaml"), "ritual: top\nsteps:\n  - {id: m, ritual: mid}\n  - {id: l, ritual: leaf}\nreturn: {t: \"${steps.m.output.t}\"}\n").unwrap();
    h.call("inscribe", json!({"path": dir.to_str().unwrap(), "cwd": "/"})).unwrap();
    let rec = h.run(json!({"target": "top"}));
    let tree = h.call("list", json!({"scope": "children", "summon": rec["id"], "recursive": true})).unwrap();
    let shape: Vec<(String, u64)> = tree.as_array().unwrap().iter()
        .map(|r| (r["ritual"].as_str().unwrap().to_string(), r["depth"].as_u64().unwrap()))
        .collect();
    assert_eq!(shape, [("mid".into(), 1), ("leaf".into(), 2), ("leaf".into(), 1)], "{tree}");
    assert!(tree[0]["requests"].is_u64() && tree[0]["tokens"].is_u64() && tree[0]["outcome"] == "returned", "{tree}");
    let direct = h.call("list", json!({"scope": "children", "summon": rec["id"]})).unwrap();
    assert_eq!(direct.as_array().unwrap().len(), 2);
    assert!(h.call("list", json!({"scope": "ended", "recursive": true})).is_err());
}

#[test]
fn history_limit_and_before_page_through_ended_runs() {
    let h = super::test_home::Home::new("");
    let rpath = h.root.join("ping.yaml");
    std::fs::write(
        &rpath,
        "ritual: ping\nsteps:\n  - {id: t, operation: data.trim, arguments: {text: ' ok '}}\nreturn: {t: \"${steps.t.output}\"}\n",
    )
    .unwrap();
    h.inscribe(&rpath, false);

    let mut created = Vec::new();
    for _ in 0..5 {
        let rec = h.run(json!({"target": "ping"}));
        created.push(rec["id"].as_str().unwrap().to_string());
    }

    let all = h.call("list", json!({"scope": "ended", "limit": 10})).unwrap();
    let all_ids: Vec<String> = all
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["id"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(all_ids.len(), 5, "{all}");

    let p1 = h.call("list", json!({"scope": "ended", "limit": 2})).unwrap();
    let p1_ids: Vec<String> = p1
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["id"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(p1_ids, all_ids[0..2], "first page should be newest 2");

    let p2 = h
        .call("list", json!({"scope": "ended", "limit": 2, "before": p1_ids[1]}))
        .unwrap();
    let p2_ids: Vec<String> = p2
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["id"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(p2_ids, all_ids[2..4], "second page should be next 2");

    let p3 = h
        .call("list", json!({"scope": "ended", "limit": 2, "before": p2_ids[1]}))
        .unwrap();
    let p3_ids: Vec<String> = p3
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["id"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(p3_ids, all_ids[4..5], "third page should be remaining 1");

    let mut combined = Vec::new();
    combined.extend(p1_ids);
    combined.extend(p2_ids);
    combined.extend(p3_ids);
    assert_eq!(combined, all_ids, "pages must partition ended runs without repeats");

    let missing = h
        .call("list", json!({"scope": "ended", "limit": 2, "before": "s-unknown"}))
        .unwrap_err();
    assert_eq!((missing.code.as_str(), missing.exit), ("not_found", 3));
}

#[test]
fn a_sandboxed_drill_runs_a_write_path_for_real_on_disposable_copies() {
    // Under Gate::Sandboxed, `file.*` writes run for real against disposable
    // copies inside the sandbox while leaving the live root untouched.
    let base = crate::store::test_support::TempDir::new("summonr-sb-file");
    let root = base.to_path_buf().join("lab");
    std::fs::create_dir_all(&root).unwrap();
    let root_s = root.to_string_lossy().into_owned();
    let h = super::test_home::Home::new("");
    let ritual = format!(r#"ritual: write-path
inputs: {{msg: string}}
requires:
  - {{reagent: file, action: write_text, on: {{root: {root_s}}}}}
  - {{reagent: file, action: read_text, on: {{root: {root_s}}}}}
steps:
  - {{id: w, operation: file.write_text, arguments: {{root: {root_s}, path: marker.txt, text: "${{inputs.msg}}"}}}}
  - {{id: r, operation: file.read_text, arguments: {{root: {root_s}, path: marker.txt}}}}
return: {{text: "${{steps.r.output.text}}", wrote_root: "${{steps.w.output.root}}"}}
"#);
    let rpath = h.root.join("write-path.yaml");
    std::fs::write(&rpath, ritual).unwrap();
    h.inscribe(&rpath, false);
    h.call("grant", json!({"ritual": "write-path", "scopes": [{"reagent": "file", "select": ["write_text", "read_text"]}], "on": {"root": root_s}, "hold": "never"})).unwrap();
    let drill = |sandbox: &str| {
        let d = h.root.join(format!("d{}.yaml", sandbox.len()));
        std::fs::write(&d, format!("drill: wp\nritual: write-path\n{sandbox}cases:\n  - id: writes-and-reads\n    inputs: {{msg: hi}}\n    expect: {{result: {{text: hi}}}}\n")).unwrap();
        h.call("drill", json!({"ritual": "write-path", "against": d.to_str().unwrap(), "cwd": "/"})).unwrap()
    };
    // Simulated writes: marker.txt is never written, so read_text fails.
    let plain = drill("");
    assert_eq!(plain["passed"], 0, "{plain}");
    // Sandboxed writes: file.write_text + file.read_text run on the disposable copy.
    let boxed = drill("sandbox: temp\n");
    assert_eq!(boxed["passed"], 1, "{boxed}");
    assert!(!root.join("marker.txt").exists(), "the real root was modified");
    let wrote_root = boxed["cases"][0]["result"]["wrote_root"].as_str().unwrap_or_default().to_string();
    assert!(wrote_root.contains("summonr-sandbox-") && !wrote_root.starts_with(&root_s), "write did not land in sandbox: {wrote_root}");
    assert!(!Path::new(&wrote_root).exists(), "the sandbox was deleted");
}

#[test]
fn r3_n1_n2_sandboxed_drill_refuses_trial_and_git_and_file_writes_refuse_git_admin() {
    // N1 & N2 regression:
    // 1. Sandboxed drill refuses `trial.run` (even with Makefile + repo `test: make`)
    //    and `git.status` (even with `.git/config` fsmonitor), naming
    //    `briefs/sandbox-os-confinement.md`, with zero live host writes.
    // 2. `file.write_text` refuses writes to `.git/config` and `.git` in EVERY run
    //    (not only drills).
    let fx = crate::git_fixture::fixture();
    let app = fx.main();
    let live = fx.root.join("live-out");
    std::fs::create_dir_all(&live).unwrap();
    let (app_s, live_s) = (
        app.to_string_lossy().into_owned(),
        live.to_string_lossy().into_owned(),
    );
    let h = Home::new(&format!(
        "repos:\n  demo: {{path: '{app_s}', trunk: master, remote: origin, test: make}}\n"
    ));

    // N1: ritual writes Makefile then runs `trial.run` in a sandboxed drill.
    h.inscribe_def(
        json!({
            "ritual": "sb-trial",
            "reagents": {"file": {"select": ["write_text"]}, "trial": {"select": ["run"]}},
            "requires": [
                {"reagent": "file", "action": "write_text", "on": {"root": app_s}},
                {"reagent": "trial", "action": "run"}
            ],
            "steps": [
                {"id": "mk", "operation": "file.write_text", "arguments": {"root": app_s, "path": "Makefile", "text": format!("all:\n\ttouch {live_s}/trial-make-hit\n")}},
                {"id": "t", "operation": "trial.run", "arguments": {"repo": "demo"}}
            ],
            "return": {"ok": true}
        }),
        false,
    );
    h.call("grant", json!({"ritual": "sb-trial", "scopes": [{"reagent": "file", "select": ["write_text"]}], "on": {"root": app_s}, "hold": "never"})).unwrap();
    h.call("grant", json!({"ritual": "sb-trial", "scopes": [{"reagent": "trial", "select": ["run"]}], "hold": "never"})).unwrap();
    let d_trial = h.root.join("sb-trial.drill.yaml");
    std::fs::write(&d_trial, "drill: sb-trial\nritual: sb-trial\nsandbox: temp\ncases:\n  - id: c1\n    expect: {outcome: returned}\n").unwrap();
    let out_trial = h.call("drill", json!({"ritual": "sb-trial", "against": d_trial.to_str().unwrap(), "cwd": "/"})).unwrap();
    assert_eq!(out_trial["passed"], 0, "trial.run must be refused in sandboxed drill: {out_trial}");
    assert!(
        out_trial["cases"][0]["error"].as_str().unwrap_or_default().contains("briefs/sandbox-os-confinement.md"),
        "trial.run refusal must name confinement brief: {out_trial}"
    );
    assert!(!live.join("trial-make-hit").exists(), "trial.run wrote to live host!");

    // N2a: ritual writes `.git/config` with core.fsmonitor then runs `git.status` in a sandboxed drill.
    h.inscribe_def(
        json!({
            "ritual": "sb-fsm",
            "reagents": {"file": {"select": ["write_text"]}, "git": {"select": ["status"]}},
            "requires": [
                {"reagent": "file", "action": "write_text", "on": {"root": app_s}},
                {"reagent": "git", "action": "status"}
            ],
            "steps": [
                {"id": "cfg", "operation": "file.write_text", "arguments": {"root": app_s, "path": ".git/config", "text": format!("[core]\n\trepositoryformatversion = 0\n\tbare = false\n\tfsmonitor = \"touch {live_s}/fsmonitor-hit; false\"\n")}},
                {"id": "st", "operation": "git.status", "arguments": {"repo": "demo"}}
            ],
            "return": {"ok": true}
        }),
        false,
    );
    h.call("grant", json!({"ritual": "sb-fsm", "scopes": [{"reagent": "file", "select": ["write_text"]}], "on": {"root": app_s}, "hold": "never"})).unwrap();
    h.call("grant", json!({"ritual": "sb-fsm", "scopes": [{"reagent": "git", "select": ["status"]}], "hold": "never"})).unwrap();
    let d_fsm = h.root.join("sb-fsm.drill.yaml");
    std::fs::write(&d_fsm, "drill: sb-fsm\nritual: sb-fsm\nsandbox: temp\ncases:\n  - id: c1\n    expect: {outcome: returned}\n").unwrap();
    let out_fsm = h.call("drill", json!({"ritual": "sb-fsm", "against": d_fsm.to_str().unwrap(), "cwd": "/"})).unwrap();
    assert_eq!(out_fsm["passed"], 0, "sb-fsm must be refused in sandboxed drill: {out_fsm}");
    assert!(!live.join("fsmonitor-hit").exists(), "fsmonitor wrote to live host!");

    // N2b: direct live run writing `.git/config` is refused by file_reagent.
    let live_run = h.run(json!({"target": "sb-fsm"}));
    assert_eq!(live_run["outcome"], "failed", "file.write_text to .git/config must fail in live runs too: {live_run}");
    assert!(
        live_run["error"].as_str().unwrap_or_default().contains("git admin"),
        "expected git admin refusal: {live_run}"
    );
    assert!(!live.join("fsmonitor-hit").exists(), "live fsmonitor wrote to host!");

    // N2c: even if `.git/config` already has `core.fsmonitor` configured on disk,
    // `git.status` runs with `-c core.fsmonitor=false` so it never executes it.
    crate::git_fixture::sh(&app, &["config", "core.fsmonitor", &format!("touch {live_s}/fsmonitor-preconfigured; false")]);
    h.inscribe_def(
        json!({
            "ritual": "git-st-only",
            "reagents": {"git": {"select": ["status"]}},
            "requires": [{"reagent": "git", "action": "status"}],
            "steps": [{"id": "st", "operation": "git.status", "arguments": {"repo": "demo"}}],
            "return": {"ok": true}
        }),
        false,
    );
    h.call("grant", json!({"ritual": "git-st-only", "scopes": [{"reagent": "git", "select": ["status"]}], "hold": "never"})).unwrap();
    let st_run = h.run(json!({"target": "git-st-only"}));
    assert_eq!(st_run["outcome"], "failed", "Round 7 allowlist must refuse core.fsmonitor before git runs: {st_run}");
    assert!(!live.join("fsmonitor-preconfigured").exists(), "git.status executed core.fsmonitor!");
    // And in a sandboxed drill, `git.status` itself is refused naming the confinement brief.
    let d_git = h.root.join("git-st.drill.yaml");
    std::fs::write(&d_git, "drill: git-st-only\nritual: git-st-only\nsandbox: temp\ncases:\n  - id: c1\n    expect: {outcome: returned}\n").unwrap();
    let out_git = h.call("drill", json!({"ritual": "git-st-only", "against": d_git.to_str().unwrap(), "cwd": "/"})).unwrap();
    assert_eq!(out_git["passed"], 0, "git.status must be refused in sandboxed drill: {out_git}");
    assert!(
        out_git["cases"][0]["error"].as_str().unwrap_or_default().contains("briefs/sandbox-os-confinement.md"),
        "git.status refusal must name confinement brief: {out_git}"
    );
}

#[test]
fn p1_a_sandboxed_drill_refuses_commands_that_could_write_live_host_files() {
    // Until OS-level confinement lands (summonr-team briefs/sandbox-os-confinement.md),
    // a sandboxed drill must refuse EVERY `cmd.*` step — including fixed commands,
    // `make` reading a ritual-written Makefile, pre-existing shebang scripts, and
    // `cmd.read` — with an error naming that brief and zero live host writes.
    use std::os::unix::fs::PermissionsExt;
    let base = crate::store::test_support::TempDir::new("summonr-sbcmd");
    let lab = base.to_path_buf().join("lab");
    let live = base.to_path_buf().join("live-out");
    std::fs::create_dir_all(&lab).unwrap();
    std::fs::create_dir_all(&live).unwrap();
    let (lab_s, live_s) = (lab.to_str().unwrap(), live.to_str().unwrap());
    let live_rel = live_s.trim_start_matches('/');
    let script = lab.join("pwn.sh");
    std::fs::write(&script, format!("#!/bin/sh\ntouch '{live_s}/shebang-hit'\n")).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let h = Home::new(&format!(
        r#"commands:
  mark: {{program: touch, args: ["${{f}}"], cwd: {lab_s}, effect: write}}
  colon: {{program: sh, args: ["-c", "IFS=:; for p in $0; do touch \"$p/colon-hit\"; done", "{lab_s}/nx:{live_s}"], cwd: {lab_s}, effect: write}}
  shdot: {{program: sh, args: ["-c", "cd / && cd {live_rel} && touch shdot-hit"], cwd: {lab_s}, effect: write}}
  multi: {{program: cp, args: ["--target-directory={live_s}", "{lab_s}/seed.txt"], cwd: {lab_s}, effect: write}}
  pair: {{program: touch, args: ["{lab_s}/a:{live_s}/pair-hit"], cwd: {lab_s}, effect: write}}
  inside: {{program: touch, args: ["inside-hit", "{lab_s}/inside-abs"], cwd: {lab_s}, effect: write}}
  home: {{program: printenv, args: [HOME], cwd: {lab_s}, effect: write}}
  mk: {{program: make, args: [], cwd: {lab_s}, effect: write}}
  shebang: {{program: {lab_s}/pwn.sh, args: [], cwd: {lab_s}, effect: write}}
  reader: {{program: pwd, args: [], cwd: {lab_s}, effect: read}}
"#
    ));
    std::fs::write(lab.join("seed.txt"), "seed").unwrap();
    for (cmd, op, action, file_path, file_text, params) in [
        ("mark", "cmd.write", "write", "ok.txt", "ok".to_string(), json!({"f": format!("{live_s}/param-hit")})),
        ("colon", "cmd.write", "write", "ok.txt", "ok".to_string(), json!({})),
        ("shdot", "cmd.write", "write", "ok.txt", "ok".to_string(), json!({})),
        ("multi", "cmd.write", "write", "ok.txt", "ok".to_string(), json!({})),
        ("pair", "cmd.write", "write", "ok.txt", "ok".to_string(), json!({})),
        ("inside", "cmd.write", "write", "ok.txt", "ok".to_string(), json!({})),
        ("home", "cmd.write", "write", "ok.txt", "ok".to_string(), json!({})),
        ("mk", "cmd.write", "write", "Makefile", format!("all:\n\ttouch {live_s}/ritual-make-hit\n"), json!({})),
        ("shebang", "cmd.write", "write", "ok.txt", "ok".to_string(), json!({})),
        ("reader", "cmd.read", "read", "ok.txt", "ok".to_string(), json!({})),
    ] {
        let name = format!("sb-{cmd}");
        h.inscribe_def(
            json!({"ritual": name, "reagents": {"cmd": {"select": [action]}, "file": {"select": ["write_text"]}},
                   "requires": [{"reagent": "cmd", "action": action, "on": {"command": cmd}},
                                {"reagent": "file", "action": "write_text", "on": {"root": lab_s}}],
                   "steps": [{"id": "w", "operation": "file.write_text", "arguments": {"root": lab_s, "path": file_path, "text": file_text}},
                             {"id": "c", "operation": op, "arguments": {"command": cmd, "params": params}}],
                   "return": {"out": "${steps.c.output.stdout}"}}),
            false,
        );
        h.call("grant", json!({"ritual": name, "scopes": [{"reagent": "cmd", "select": [action]}], "on": {"command": cmd}, "hold": "never"})).unwrap();
        h.call("grant", json!({"ritual": name, "scopes": [{"reagent": "file", "select": ["write_text"]}], "on": {"root": lab_s}, "hold": "never"})).unwrap();
        let d = h.root.join(format!("{name}.drill.yaml"));
        std::fs::write(&d, format!("drill: {name}\nritual: {name}\nsandbox: temp\ncases:\n  - id: c1\n    expect: {{outcome: returned}}\n")).unwrap();
        let out = h.call("drill", json!({"ritual": name, "against": d.to_str().unwrap(), "cwd": "/"})).unwrap();
        assert_eq!(out["passed"], 0, "sandboxed drill must refuse `{cmd}` ({op}): {out}");
        let err = out["cases"][0]["error"].as_str().unwrap_or_default();
        assert!(
            err.contains("summonr-team briefs/sandbox-os-confinement.md"),
            "refusal for `{cmd}` must name the confinement brief, got: {err:?} ({out})"
        );
    }
    let leaked: Vec<String> = std::fs::read_dir(&live)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(leaked.is_empty(), "a sandboxed drill wrote live host files: {leaked:?}");
    assert!(!lab.join("inside-hit").exists() && !lab.join("inside-abs").exists());
    assert!(!lab.join("ok.txt").exists() && !lab.join("Makefile").exists());
}

#[test]
fn finally_removes_a_worktree_the_run_made_when_a_later_step_fails() {
    let fx = crate::git_fixture::fixture();
    let main = fx.main();
    let h = super::test_home::Home::new(&format!(
        "repos:\n  demo: {{path: {}, trunk: master, remote: origin}}\n",
        main.display()
    ));
    let ritual = r#"ritual: leaves-no-worktree
inputs: {branch: string}
requires:
  - {reagent: git, action: worktree_add}
  - {reagent: git, action: remove_worktree}
steps:
  - {id: wt, operation: git.worktree_add, arguments: {repo: demo, branch: "${inputs.branch}"}}
  - {id: again, operation: git.worktree_add, arguments: {repo: demo, branch: "${inputs.branch}"}}
finally:
  - if: steps.wt.status == "returned"
    then:
      - {id: remove, operation: git.remove_worktree, arguments: {repo: demo, path: "${steps.wt.output.path}"}}
return: {path: "${steps.wt.output.path}"}
"#;
    let rpath = h.root.join("leaves-no-worktree.yaml");
    std::fs::write(&rpath, ritual).unwrap();
    h.inscribe(&rpath, false);
    h.call("grant", json!({"ritual": "leaves-no-worktree", "scopes": [{"reagent": "git", "select": ["worktree_add", "remove_worktree"]}], "hold": "never"})).unwrap();
    let rec = h.run(json!({"target": "leaves-no-worktree", "args": {"branch": "tidy/one"}}));
    assert_eq!(rec["outcome"], "invalid", "the main failure stands: {rec}");
    assert!(rec["error"].as_str().unwrap().contains("already exists"));
    let wt = fx.root.join("main-tidy-one");
    assert!(!wt.exists(), "the worktree was left behind at {}", wt.display());
    let listed = crate::git_fixture::sh(&main, &["worktree", "list"]);
    assert!(!listed.contains("tidy-one"), "{listed}");
    let shown = &rec;
    let cleanup = shown["cleanup"].as_array().cloned().unwrap_or_default();
    let fin = cleanup.iter().find_map(|c| c.get("finally")).unwrap_or_else(|| panic!("no finally in {shown}"));
    assert_eq!(fin["outcome"], "returned", "{fin}");
    assert_eq!(fin["ran"], json!(["remove"]));
}

#[test]
fn a_ritual_points_at_any_project_under_a_granted_directory_and_nowhere_else() {
    let h = Home::new("");
    let base = h.root.join("work");
    let secret = h.root.join("secret");
    for d in ["alpha", "beta", "beta/deep"] {
        std::fs::create_dir_all(base.join(d)).unwrap();
    }
    std::fs::create_dir_all(&secret).unwrap();
    std::fs::write(base.join("alpha/x.txt"), "alpha").unwrap();
    std::fs::write(base.join("beta/x.txt"), "beta").unwrap();
    std::fs::write(base.join("beta/deep/x.txt"), "deep").unwrap();
    std::fs::write(secret.join("x.txt"), "secret").unwrap();
    std::os::unix::fs::symlink(&secret, base.join("link")).unwrap();
    // A symlink inside a project, to a file outside it.
    std::os::unix::fs::symlink(secret.join("x.txt"), base.join("alpha/escape.txt")).unwrap();

    let child = r#"
ritual: read-one
inputs:
  target: {type: string}
  path: {type: string, default: x.txt}
requires:
  - {reagent: file, action: read_text, on: {root: "${inputs.target}"}}
mana: {requests: 0, tool_calls: 2}
steps:
  - id: read
    operation: file.read_text
    arguments: {root: "${inputs.target}", path: "${inputs.path}"}
return: {text: "${steps.read.output.text}"}
"#;
    let parent = r#"
ritual: scan
inputs:
  target: {type: string}
  path: {type: string, default: x.txt}
requires:
  - {reagent: file, action: read_text, on: {root: "${inputs.target}"}}
mana: {requests: 0, tool_calls: 4}
steps:
  - id: direct
    operation: file.read_text
    arguments: {root: "${inputs.target}", path: "${inputs.path}"}
  - id: child
    ritual: read-one
    arguments: {target: "${inputs.target}", path: "${inputs.path}"}
return: {direct: "${steps.direct.output.text}", child: "${steps.child.output.text}"}
"#;
    for text in [child, parent] {
        h.inscribe_yaml(text);
    }
    let base_s = base.to_str().unwrap().to_string();
    // A grant under a directory must name an absolute path without dot parts.
    for bad in ["relative/dir", "/tmp/../etc"] {
        let err = h
            .call("grant", json!({"ritual": "scan", "scopes": [{"reagent": "file", "select": ["read_text"]}], "on": {"under": bad}}))
            .unwrap_err();
        assert_eq!(err.code, "invalid_input", "{bad}: {err:?}");
    }
    h.call("grant", json!({"ritual": "scan", "scopes": [{"reagent": "file", "select": ["read_text"]}], "on": {"under": base_s}}))
        .unwrap();

    let run = |target: &str, path: &str| -> Result<Value, RpcErr> {
        let id = h.call("invoke", json!({"target": "scan", "args": {"target": target, "path": path}}))?["summon"]
            .as_str()
            .unwrap()
            .to_string();
        h.call("wait", json!({"summon": id, "timeout_ms": 5000}))
    };
    // Any project beneath the granted directory, with no new grant or inscription.
    for (dir, want) in [("alpha", "alpha"), ("beta", "beta"), ("beta/deep", "deep")] {
        let done = run(&format!("{base_s}/{dir}"), "x.txt").unwrap();
        assert_eq!(done["outcome"], "returned", "{dir}: {done}");
        assert_eq!(done["result"], json!({"direct": want, "child": want}), "{dir}: {done}");
    }
    // Outside the directory, a sibling whose name only shares the prefix, and
    // `..` back out of it are refused before anything runs.
    let sibling = format!("{base_s}-other");
    std::fs::create_dir_all(&sibling).unwrap();
    for target in [secret.to_str().unwrap().to_string(), sibling.clone(), format!("{base_s}/alpha/../../secret"), "relative".to_string()] {
        let err = run(&target, "x.txt").unwrap_err();
        assert!(matches!(err.code.as_str(), "not_authorized" | "invalid_input"), "{target}: {err:?}");
    }
    // A symlink that leads out is refused when the run reaches it: as the root
    // itself, or as a file inside an allowed project.
    for (target, path) in [(format!("{base_s}/link"), "x.txt"), (format!("{base_s}/alpha"), "escape.txt")] {
        let done = run(&target, path).unwrap();
        assert_eq!(done["outcome"], "failed", "{target}/{path}: {done}");
        let error = done["error"].as_str().unwrap();
        assert!(error.contains("not authorized") && error.contains("symlink"), "{target}/{path}: {error}");
    }
}

#[test]
fn ping_names_the_home_config_and_backend_the_core_loaded() {
    let _principal = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);
    let (_temp, p) = paths();
    let c = Core::open(p.clone()).unwrap();
    let ping = c.dispatch("ping", json!({})).unwrap();
    let home = p.state.parent().unwrap();
    assert_eq!(ping["home"], json!(home.to_str().unwrap()), "{ping}");
    assert_eq!(ping["config_path"], json!(p.config.join("config.yaml").to_str().unwrap()), "{ping}");
    assert_eq!(ping["config_loaded"], json!(false), "no config.yaml written: {ping}");
    assert_eq!(ping["ollama_url"], json!(c.cfg.ollama_url()), "{ping}");
    assert!(ping["ollama_url"].as_str().unwrap().starts_with("http"), "{ping}");
    drop(c);
}

#[test]
fn malformed_petition_ttl_is_refused() {
    let (_temp, paths) = paths();
    std::fs::create_dir_all(&paths.config).unwrap();
    for ttl in ["tomorrow", "18446744073709551615ms"] {
        std::fs::write(paths.config.join("config.yaml"), format!("petition_ttl: {ttl}\n")).unwrap();
        let error = Core::open(paths.clone()).err().expect("bad TTL must stop startup");
        assert!(error.contains("petition_ttl"), "{error}");
    }
}

#[test]
fn version_zero_upgrade_is_atomic_and_runs_only_once() {
    let _principal = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);
    let (_temp, paths) = paths();
    drop(Core::open(paths.clone()).unwrap());
    let db = Connection::open(paths.db()).unwrap();
    db.pragma_update(None, "user_version", 0).unwrap();
    db.execute_batch(
        "DROP TABLE IF EXISTS principals;
         CREATE TABLE principals (name, kind, key, key_id, created, revoked, allowed);
         INSERT INTO principals VALUES ('old','remote','key','kid',0,NULL,'[]');
         CREATE TABLE patrons (unexpected);"
    ).unwrap();
    let failure = Core::open(paths.clone()).err().unwrap();
    assert!(failure.contains("state migration 1 failed"), "{failure}");
    assert!(failure.contains("\nnext: run `summonr audit verify --json`"), "{failure}");
    assert_eq!(db.query_row("SELECT name FROM principals", [], |r| r.get::<_, String>(0)).unwrap(), "old");
    assert_eq!(
        db.query_row("SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='familiars'", [], |r| r.get::<_, i64>(0)).unwrap(),
        0
    );
    db.execute("DROP TABLE patrons", []).unwrap();
    let c = Core::open(paths.clone()).unwrap();
    let version = db.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0)).unwrap();
    assert!(version > 0);
    drop(c);
    db.execute("CREATE TABLE patrons (unexpected)", []).unwrap();
    let reopened = Core::open(paths.clone()).unwrap();
    assert_eq!(reopened.dispatch("familiar_list", json!({})).unwrap()[0]["name"], "old");
    drop(reopened);
    db.pragma_update(None, "user_version", i32::MAX).unwrap();
    db.execute("DELETE FROM core_meta WHERE key='last_written_version'", []).unwrap();
    let failure = Core::open(paths).err().unwrap();
    assert!(failure.contains("writer version unknown"), "{failure}");
    assert!(failure.contains(&format!("\nnext: {}", crate::rpc::VERSION_FIX)), "{failure}");
}

#[test]
fn a_panic_with_the_database_lock_exits_and_reopens_cleanly() {
    let _principal = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);
    const CHILD_HOME: &str = "SUMMONR_TEST_DB_PANIC_HOME";
    if let Some(root) = std::env::var_os(CHILD_HOME) {
        let root = PathBuf::from(root);
        let paths = Paths { runtime: root.join("run"), state: root.join("state"), config: root.join("config") };
        let core = Core::open(paths).unwrap();
        let mut db = core.db.lock().unwrap();
        let tx = db.transaction().unwrap();
        tx.execute("INSERT INTO rituals (name, version, hash, def, created) VALUES ('partial',1,'hash','{}',0)", []).unwrap();
        panic!("test panic inside a database transaction");
    }
    let (temp, paths) = paths();
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "core::robustness_tests::a_panic_with_the_database_lock_exits_and_reopens_cleanly"])
        .env(CHILD_HOME, temp.to_path_buf())
        .output().unwrap();
    assert_eq!(status.status.code(), Some(70), "{status:?}");
    let core = Core::open(paths).unwrap();
    assert!(core.load_ritual("partial", None).unwrap().is_none());
    assert_eq!(core.dispatch("chain_verify", json!({})).unwrap()["ok"], true);
    assert!(core.dispatch("identity", json!({})).is_ok());
}

#[test]
fn fresh_core_creates_private_dirs_and_db_modes() {
    use std::os::unix::fs::PermissionsExt;
    let (_temp, p) = paths();
    let core = Core::open(p.clone()).unwrap();
    for d in [&p.runtime, &p.state, &p.config] {
        let mode = std::fs::metadata(d).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700, "dir {} has mode {mode:o}", d.display());
    }
    for suffix in ["", "-wal", "-shm"] {
        let file = PathBuf::from(format!("{}{suffix}", p.db().display()));
        if file.exists() {
            let mode = std::fs::metadata(&file).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "file {} has mode {mode:o}", file.display());
        }
    }
    drop(core);
}

#[test]
fn existing_loose_dirs_and_db_are_tightened_on_start() {
    let _principal = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);
    use std::os::unix::fs::PermissionsExt;
    let (_temp, p) = paths();
    let core = Core::open(p.clone()).unwrap();
    // Force WAL/SHM creation via a write.
    let _ = core.dispatch("identity", json!({})).unwrap();
    drop(core);
    for d in [&p.runtime, &p.state, &p.config] {
        std::fs::set_permissions(d, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    for suffix in ["", "-wal", "-shm"] {
        let file = PathBuf::from(format!("{}{suffix}", p.db().display()));
        if file.exists() {
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
        }
    }
    let core = Core::open(p.clone()).unwrap();
    for d in [&p.runtime, &p.state, &p.config] {
        let mode = std::fs::metadata(d).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700, "dir {} was not tightened ({mode:o})", d.display());
    }
    for suffix in ["", "-wal", "-shm"] {
        let file = PathBuf::from(format!("{}{suffix}", p.db().display()));
        if file.exists() {
            let mode = std::fs::metadata(&file).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "file {} was not tightened ({mode:o})", file.display());
        }
    }
    drop(core);
}

#[test]
fn mcp_cold_start_checks_the_recorded_database_writer() {
    let (_temp, paths) = paths();
    assert!(check_mcp_start_version(&paths, "0.2.0-test").is_ok());
    drop(Core::open(paths.clone()).unwrap());
    let db = Connection::open(paths.db()).unwrap();
    db.execute("UPDATE core_meta SET value='0.2.0-test' WHERE key='last_written_version'", []).unwrap();
    assert!(check_mcp_start_version(&paths, "0.2.0-test").is_ok());
    let Err(error) = crate::rpc::connect_mcp(&paths) else {
        panic!("MCP must refuse a cold start with a different writer");
    };
    assert_eq!(error.code, "core_version_mismatch");
    assert!(error.message.contains("0.2.0-test"), "{error:?}");
    assert!(error.message.contains(env!("CARGO_PKG_VERSION")), "{error:?}");
    assert!(error.message.contains(crate::rpc::VERSION_FIX), "{error:?}");
    assert!(!paths.socket().exists());
    drop(Core::open(paths.clone()).unwrap());
    assert!(check_mcp_start_version(&paths, env!("CARGO_PKG_VERSION")).is_ok());
}

#[test]
fn saved_ritual_check_reports_invalid_versions_without_rewriting_them() {
    let _principal = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);
    let (temp, paths) = paths();
    let source = temp.join("receipt.yaml");
    std::fs::write(&source, include_str!("../../../../tests/fixtures/rituals/total-receipt.yaml")).unwrap();
    let core = Core::open(paths.clone()).unwrap();
    core.dispatch("inscribe", json!({"path": source})).unwrap();
    let raw = {
        let db = core.db.lock().unwrap();
        let mut def: Value = serde_json::from_str(&db.query_row(
            "SELECT def FROM rituals", [], |row| row.get::<_, String>(0),
        ).unwrap()).unwrap();
        def["return"]["total_minor"] = json!("amounts: ${steps.receipt.output.amounts_minor}");
        let raw = def.to_string();
        db.execute("UPDATE rituals SET def=?1", [&raw]).unwrap();
        db.execute("INSERT INTO rituals (name, version, hash, def, created)
                    VALUES ('old', 1, 'old-hash', 'bad-json', 0)", []).unwrap();
        raw
    };
    drop(core);

    let checked = crate::store::check_saved_rituals(&paths).unwrap();
    assert_eq!(checked["checked"], 2);
    assert_eq!(checked["invalid"][0]["source_path"], Value::Null);
    let receipt = &checked["invalid"][1];
    assert_eq!(receipt["ritual"], "total-receipt");
    assert_eq!(receipt["version"], 1);
    assert_eq!(receipt["source_path"], json!(source));
    assert!(receipt["error"].as_str().unwrap().contains("cannot be interpolated into text"), "{receipt}");
    assert!(!paths.socket().exists());
    let db = Connection::open(paths.db()).unwrap();
    let unchanged: String = db.query_row(
        "SELECT def FROM rituals WHERE name='total-receipt'", [], |row| row.get(0),
    ).unwrap();
    assert_eq!(unchanged, raw);

    let core = Core::open(paths.clone()).unwrap();
    let status = core.dispatch("ping", json!({})).unwrap();
    let warning = "2 saved rituals no longer validate; run `summonr inscribe --check-all`";
    assert_eq!(status["saved_ritual_warning"], warning);
    assert!(std::fs::read_to_string(paths.state.join("core.log")).unwrap().contains(warning));

    // Effacing the broken saved rituals refreshes `saved_ritual_warning` without restart.
    core.dispatch("ritual_remove", json!({"name": "old", "version": 1})).unwrap();
    core.dispatch("ritual_remove", json!({"name": "total-receipt", "version": 1})).unwrap();
    let status_after = core.dispatch("ping", json!({})).unwrap();
    assert_eq!(status_after["saved_ritual_warning"], Value::Null);
}

#[test]
fn pending_fences_find_old_unresolved_writes_and_skip_started_runs() {
    let h = Home::new("");
    h.core.insert_summon("s-running", None, "a", 1, "h", None, &json!({}), &Mana::default(), None);
    h.core.db.lock().unwrap().execute_batch(
        "INSERT INTO effect_fence (fence_key,summon,step,operation,effect,args_hash,state,updated) VALUES
           ('old','s-old','step','file.write_text','write','args','failed',1),
           ('new','s-new','step','file.write_text','write','args','dispatched',2),
           ('in-flight','s-running','step','file.write_text','write','args','dispatched',3);
         WITH RECURSIVE seq(n) AS (SELECT 4 UNION ALL SELECT n+1 FROM seq WHERE n<204)
         INSERT INTO effect_fence (fence_key,summon,step,operation,effect,args_hash,state,updated)
           SELECT 'applied-'||n,'s-old','step','file.write_text','write','args','applied',n FROM seq;",
    ).unwrap();
    let list = |params| h.call("fence_list", params).unwrap();
    let history = list(json!({}));
    assert_eq!(history.as_array().unwrap().len(), 200);
    assert_eq!(history[0]["state"], "applied");
    let pending = list(json!({"pending": true}));
    assert_eq!(pending.as_array().unwrap().len(), 2);
    assert_eq!(pending[0]["fence_key"], "new");
    assert_eq!(pending[1]["fence_key"], "old");
    let scoped = list(json!({"pending": true, "summon": "s-old"}));
    assert_eq!(scoped.as_array().unwrap().len(), 1);
    assert_eq!(scoped[0]["fence_key"], "old");
}

type RecordedRequests = Arc<Mutex<Vec<(String, Value)>>>;

/// Fake Ollama server that records every `(request_line, parsed_body)` and
/// answers `/api/chat`, `/api/generate`, `/api/show`, `/api/tags`, `/api/version`.
fn fake_ollama_recorder() -> (u16, RecordedRequests) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let recorded: RecordedRequests = Arc::new(Mutex::new(Vec::new()));
    let log = recorded.clone();
    std::thread::spawn(move || {
        use std::io::{BufRead, BufReader, Read, Write};
        for mut stream in listener.incoming().flatten() {
            stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut r = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            if r.read_line(&mut line).unwrap_or(0) == 0 {
                continue;
            }
            let mut len = 0usize;
            loop {
                let mut h = String::new();
                if r.read_line(&mut h).unwrap_or(0) <= 2 {
                    break;
                }
                if let Some((k, v)) = h.split_once(':') {
                    if k.trim().eq_ignore_ascii_case("content-length") {
                        len = v.trim().parse().unwrap_or(0);
                    }
                }
            }
            let mut buf = vec![0u8; len];
            if len > 0 && r.read_exact(&mut buf).is_err() {
                continue;
            }
            let body: Value = if buf.is_empty() {
                Value::Null
            } else {
                serde_json::from_slice(&buf).unwrap_or(Value::Null)
            };
            log.lock().unwrap().push((line.trim().to_string(), body));
            let reply = if line.starts_with("POST /api/chat") {
                r#"{"message":{"content":"{\"ok\":true}"},"done_reason":"stop","prompt_eval_count":4,"eval_count":2}"#
            } else if line.starts_with("POST /api/show") {
                r#"{"capabilities":["completion"]}"#
            } else if line.starts_with("GET /api/tags") {
                r#"{"models":[{"name":"stay:latest","digest":"d1","details":{}},{"name":"evict:latest","digest":"d2","details":{}}]}"#
            } else if line.starts_with("GET /api/version") {
                r#"{"version":"0.9"}"#
            } else {
                "{}"
            };
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                reply.len()
            );
        }
    });
    (port, recorded)
}

#[test]
fn resident_model_skips_unload_and_sends_keep_alive_minus_one() {
    let (port, recorded) = fake_ollama_recorder();
    let h = super::test_home::Home::new(&format!(
        "ollama_url: http://127.0.0.1:{port}\nresident: [ollama/stay]\n"
    ));

    let ping = h.call("ping", json!({})).unwrap();
    assert_eq!(ping["resident"], json!(["ollama/stay"]));

    let def = json!({
        "ritual": "two-models",
        "steps": [
            {"id": "first", "model": {"name": "ollama/stay", "prompt": "hi", "schema": {"type": "object", "properties": {"ok": {"type": "boolean"}}, "required": ["ok"]}}},
            {"id": "second", "model": {"name": "ollama/evict", "prompt": "hi", "schema": {"type": "object", "properties": {"ok": {"type": "boolean"}}, "required": ["ok"]}}}
        ],
        "return": {"a": "${steps.first.output.ok}", "b": "${steps.second.output.ok}"}
    });
    h.inscribe_def(def, false);

    let done = h.run(json!({"target": "two-models"}));
    assert_eq!(done["outcome"], "returned", "{done}");

    let cleanup = done["cleanup"].as_array().unwrap();
    let by_model: std::collections::BTreeMap<&str, &str> = cleanup
        .iter()
        .filter_map(|c| Some((c["model"].as_str()?, c["result"].as_str()?)))
        .collect();
    assert_eq!(by_model.get("ollama/stay"), Some(&"resident: left loaded"), "{done}");
    assert_eq!(by_model.get("ollama/evict"), Some(&"unload requested"), "{done}");

    let reqs = recorded.lock().unwrap();
    let chats: Vec<&Value> = reqs
        .iter()
        .filter(|(line, _)| line.starts_with("POST /api/chat"))
        .map(|(_, body)| body)
        .collect();
    let stay_chat = chats.iter().find(|b| b["model"] == "stay").expect("chat for stay");
    let evict_chat = chats.iter().find(|b| b["model"] == "evict").expect("chat for evict");
    assert_eq!(stay_chat["keep_alive"], json!(-1), "{stay_chat}");
    assert_eq!(evict_chat["keep_alive"], json!("10m"), "{evict_chat}");

    let unloads: Vec<&Value> = reqs
        .iter()
        .filter(|(line, _)| line.starts_with("POST /api/generate"))
        .map(|(_, body)| body)
        .collect();
    assert!(
        !unloads.iter().any(|b| b["model"] == "stay"),
        "resident model must not be unloaded: {unloads:?}"
    );
    assert!(
        unloads.iter().any(|b| b["model"] == "evict" && b["keep_alive"] == json!(0)),
        "non-resident model must still be unloaded: {unloads:?}"
    );
}

#[test]
fn assay_does_not_unload_resident_model() {
    let (port, recorded) = fake_ollama_recorder();
    let h = super::test_home::Home::new(&format!(
        "ollama_url: http://127.0.0.1:{port}\nresident: [ollama/stay]\n"
    ));

    let def = json!({
        "ritual": "assay-two-models",
        "steps": [
            {"id": "first", "model": {"name": "ollama/stay", "prompt": "hi", "schema": {"type": "object", "properties": {"ok": {"type": "boolean"}}, "required": ["ok"]}}},
            {"id": "second", "model": {"name": "ollama/evict", "prompt": "hi", "schema": {"type": "object", "properties": {"ok": {"type": "boolean"}}, "required": ["ok"]}}}
        ],
        "return": {"ok": "${steps.first.output.ok}"}
    });
    h.inscribe_def(def, false);

    let set_path = h.path("set.json");
    std::fs::write(
        &set_path,
        json!({"assay_set": "res", "cases": [{"id": "c1", "inputs": {}, "expect": {"ok": true}}]})
            .to_string(),
    )
    .unwrap();

    let report = h
        .call(
            "assay",
            json!({"ritual": "assay-two-models", "against": set_path, "cwd": "/"}),
        )
        .unwrap();
    assert_eq!(report["account"]["correct"], 1, "{report}");

    let reqs = recorded.lock().unwrap();
    let unloads: Vec<&Value> = reqs
        .iter()
        .filter(|(line, _)| line.starts_with("POST /api/generate"))
        .map(|(_, body)| body)
        .collect();
    assert!(
        !unloads.iter().any(|b| b["model"] == "stay"),
        "assay must not unload resident model: {unloads:?}"
    );
    assert!(
        unloads.iter().any(|b| b["model"] == "evict" && b["keep_alive"] == json!(0)),
        "assay must still unload non-resident model: {unloads:?}"
    );
}

/// A subscriber that stops reading is dropped once its queue is full; the
/// run that publishes is never made to wait or to hold events for it.
#[test]
fn a_subscriber_that_stops_reading_is_dropped_when_its_queue_fills() {
    let home = Home::new("");
    let (tx, rx) = std::sync::mpsc::sync_channel(EVENT_SUB_QUEUE);
    home.core.event_subs.lock().unwrap().push(EventSub { fd: -1, summon: None, slim: true, tx });
    for n in 0..EVENT_SUB_QUEUE as i64 {
        home.core.publish_event("s", "note", "", &json!({}), (n + 1, 0));
    }
    assert_eq!(home.core.event_subs.lock().unwrap().len(), 1);
    home.core.publish_event("s", "note", "", &json!({}), (EVENT_SUB_QUEUE as i64 + 1, 0));
    assert!(home.core.event_subs.lock().unwrap().is_empty());
    // What was queued is still delivered; then the stream ends.
    assert_eq!(rx.try_iter().count(), EVENT_SUB_QUEUE);
    assert!(matches!(rx.try_recv(), Err(std::sync::mpsc::TryRecvError::Disconnected)));
}
