    #[test]
    fn a_model_that_loops_is_invalid_output_not_a_failed_backend() {
        let looped = "backend returned 500: {\"error\":\"prediction aborted, token repeat limit reached\"}";
        assert!(matches!(super::chat_failure("scan", looped), crate::reagent::Fail::Invalid(_)));
        let down = "backend unreachable at http://127.0.0.1:11434/api/chat: Connection refused";
        assert!(matches!(super::chat_failure("scan", down), crate::reagent::Fail::Failed(_)));
    }
    use super::*;
    use crate::util::Paths;
    use std::path::PathBuf;

    struct Fixture {
        core: Arc<Core>,
        root: crate::store::test_support::TempDir,
    }

    impl Fixture {
        fn new() -> Self {
            Self::with_config("")
        }

        fn with_config(yaml: &str) -> Self {
            let root = crate::store::test_support::TempDir::new("summonr-exec");
            let paths = Paths {
                runtime: root.join("run"),
                state: root.join("state"),
                config: root.join("config"),
            };
            if !yaml.is_empty() {
                std::fs::create_dir_all(&paths.config).unwrap();
                std::fs::write(
                    paths.config.join("config.yaml"),
                    yaml.replace("ROOT", &root.to_string_lossy()),
                )
                .unwrap();
                std::fs::create_dir_all(root.join("work")).unwrap();
            }
            let core = Core::open(paths).unwrap();
            Self { core, root }
        }

        fn save(&self, def: &Ritual) {
            self.core.db.lock().unwrap().execute(
                "INSERT INTO rituals (name, version, hash, def, created) VALUES (?1, 1, ?2, ?3, 0)",
                rusqlite::params![def.ritual, ritual::content_hash(def), serde_json::to_string(def).unwrap()],
            ).unwrap();
        }

        fn run(&self, def: Ritual, model: Option<&str>) -> Run {
            let id = new_id("s");
            self.core.insert_summon(
                &id,
                None,
                &def.ritual,
                1,
                &ritual::content_hash(&def),
                def.model.as_deref(),
                &json!({}),
                &def.mana,
                None,
            );
            Run {
                pact_call: false,
                job_claim: None,
                core: self.core.clone(),
                root_id: id.clone(),
                fence_prefix: String::new(),
                id,
                inputs: json!({}),
                model_override: model.map(String::from),
                settings_override: BTreeMap::new(),
                meters: vec![Arc::new(Meter::new(&def.mana))],
                def,
                selected: Arc::new(Mutex::new(HashSet::new())),
                cancel: Arc::new(AtomicBool::new(false)),
                grants: Arc::new(Vec::new()),
                writable_roots: Arc::new(Vec::new()),
                depth: 0,
                io: Arc::new(crate::io::Live),
                models_used: Arc::new(Mutex::new(BTreeSet::new())),
                root_ritual: String::new(),
                principal: crate::core::principal::PrincipalId::Owner,
                on_behalf: None,
                done: 0,
                total: 0,
                finally_report: None,
                input_tainted: HashSet::new(),
                control_tainted: false,
                caller_abstained: false,
                model_work: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
                step_work_mark: 0,
                steps_nesting: 0,
                output_model_tainted: false,
                pure_loops: Vec::new(),
                body_abstained: false,
                body_abstain_marked: false,
                input_abstain: HashSet::new(),
                input_partial_failure: HashSet::new(),
                input_secret: HashSet::new(),
                secret_control: false,
                output_secret_tainted: false,
                partial_failure_control: false,
                body_partial_failure: false,
                body_partial_failure_sticky: false,
                abstain_control: false,
                abstain_work: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
                partial_failure_work: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
                partial_failure_step_mark: 0,
                abstain_step_mark: 0,
                read_evidence: Default::default(), flow: Default::default(),
            }
        }

        fn model_events(&self) -> Vec<Value> {
            let db = self.core.db.lock().unwrap();
            let mut query = db
                .prepare("SELECT data FROM events WHERE kind='model'")
                .unwrap();
            query
                .query_map([], |r| r.get::<_, String>(0))
                .unwrap()
                .map(|r| serde_json::from_str(&r.unwrap()).unwrap())
                .collect()
        }
    }

    fn definition(value: Value) -> Ritual {
        serde_json::from_value(value).unwrap()
    }

    fn simple_model(tokens: Option<u64>) -> Ritual {
        definition(json!({
            "ritual": "test-imp", "model": "mock/keyword",
            "mana": {"requests": 1, "tokens": tokens},
            "steps": [{"id": "answer", "model": {"prompt": "hello"}}],
            "return": {"answer": "${steps.answer.output}"},
        }))
    }

    /// A loop of pure steps over sizable text, the shape of bughunt's score
    /// and scan-file. Reports wall time and event bytes; run with
    /// `cargo test --offline pure_loop_cost -- --ignored --nocapture`.
    fn pure_loop(items: usize) -> Ritual {
        let chunk = "fn example() { let x = 1; }\n".repeat(80);
        let list: Vec<Value> = (0..items).map(|i| json!({"n": i, "text": chunk})).collect();
        definition(json!({
            "ritual": "pure-loop-imp",
            "mana": {"requests": 0},
            "steps": [{
                "id": "loop", "each": format!("x in {}", Value::Array(list)),
                "steps": [
                    {"id": "a", "operation": "data.trim", "arguments": {"text": "${x.text}"}},
                    {"id": "b", "operation": "data.replace", "arguments": {"text": "${steps.a.output}", "from": "let", "to": "const"}},
                    {"id": "c", "operation": "data.contains", "arguments": {"value": "${steps.b.output}", "needle": "const x"}},
                    {"id": "d", "operation": "data.count", "arguments": {"value": "${steps.b.output}"}},
                    {"id": "e", "operation": "data.compare", "arguments": {"left": "${steps.d.output}", "right": 8, "operator": "ge"}},
                    {"id": "f", "operation": "data.logic", "arguments": {"operator": "and", "left": "${steps.c.output}", "right": "${steps.e.output}"}},
                ],
            }],
            "return": {"n": "${steps.loop.counts.returned}"},
        }))
    }

    fn event_bytes(f: &Fixture) -> (u64, u64) {
        f.core.db.lock().unwrap().query_row(
            "SELECT COUNT(*), COALESCE(SUM(LENGTH(data)), 0) FROM events", [], |r| Ok((r.get(0)?, r.get(1)?)),
        ).unwrap()
    }

    #[test]
    #[ignore]
    fn pure_loop_cost() {
        let f = Fixture::new();
        let started = std::time::Instant::now();
        let fin = f.run(pure_loop(200), None).execute();
        let took = started.elapsed();
        assert_eq!(fin.outcome, Outcome::Returned, "{:?}", fin.error);
        let (n, bytes) = event_bytes(&f);
        eprintln!("pure loop, 200 items x 6 steps: {took:?}, {n} events, {bytes} event bytes");
    }

    #[test]
    fn pure_steps_record_one_event_with_large_values_by_digest() {
        let f = Fixture::new();
        let big = "x".repeat(4000);
        let def = definition(json!({
            "ritual": "pure-record-imp",
            "steps": [
                {"id": "big", "operation": "data.trim", "arguments": {"text": big}},
                {"id": "small", "operation": "data.trim", "arguments": {"text": " a "}},
            ],
            "return": {"n": "${steps.small.output}"},
        }));
        let fin = f.run(def, None).execute();
        assert_eq!(fin.outcome, Outcome::Returned, "{:?}", fin.error);
        let db = f.core.db.lock().unwrap();
        let kinds: Vec<String> = db
            .prepare("SELECT kind FROM events WHERE kind LIKE 'op%'")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(kinds, ["op", "op"], "a pure step needs no intent record");
        let data: Vec<Value> = db
            .prepare("SELECT data FROM events WHERE kind='op' ORDER BY seq")
            .unwrap()
            .query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|r| serde_json::from_str(&r.unwrap()).unwrap())
            .collect();
        let text = Value::String(big.clone()).to_string();
        assert_eq!(data[0]["arguments"]["text"]["bytes"], text.len());
        assert_eq!(data[0]["arguments"]["text"]["sha256"], crate::util::sha256_hex(text.as_bytes()));
        assert_eq!(data[0]["evidence"]["class"], "computed by the runtime");
        assert_eq!(data[1]["arguments"]["text"], " a ");
    }

    #[test]
    fn each_checkpoints_read_per_item_rows_and_the_older_whole_list() {
        let item = |n: &str| json!({"item": n, "status": "returned", "outputs": {}, "steps": {}, "effects": [], "interrupted": false});
        let rows = BTreeMap::from([
            ("each:loop#00000000".to_string(), item("a")),
            ("each:loop#00000001".to_string(), item("b")),
            ("each:loop#00000003".to_string(), item("after-a-gap")),
            ("each:loopy#00000000".to_string(), item("other-step")),
        ]);
        let got: Vec<String> = checkpointed_items(&rows, "loop").into_iter().map(|i| i.item).collect();
        assert_eq!(got, ["a", "b"]);
        let legacy = BTreeMap::from([("each:loop".to_string(), json!([item("old")]))]);
        assert_eq!(checkpointed_items(&legacy, "loop")[0].item, "old");
        // Revived by this core: the older list, then rows continuing its numbering.
        let mixed = BTreeMap::from([
            ("each:loop".to_string(), json!([item("old")])),
            ("each:loop#00000001".to_string(), item("new")),
        ]);
        let got: Vec<String> = checkpointed_items(&mixed, "loop").into_iter().map(|i| i.item).collect();
        assert_eq!(got, ["old", "new"]);
        assert!(checkpointed_items(&BTreeMap::new(), "loop").is_empty());
    }

    #[test]
    fn a_cmd_step_records_its_exit_code_and_stderr_tail() {
        let f = Fixture::with_config(
            "commands:\n  noisy:\n    program: sh\n    args: ['-c', 'echo warming-up >&2; printf done']\n    cwd: ROOT/work\n",
        );
        let def = definition(json!({
            "ritual": "cmd-record-imp",
            "reagents": {"cmd": {"select": ["read"]}},
            "steps": [{"id": "run", "operation": "cmd.read", "arguments": {"command": "noisy"}}],
            "return": {"out": "${steps.run.output.stdout}"},
        }));
        let mut run = f.run(def, None);
        run.grants = Arc::new(vec![crate::reagent::need("cmd", "read", &[("command", "noisy")], &[])]);
        let fin = run.execute();
        assert_eq!(fin.outcome, Outcome::Returned, "{:?}", fin.error);
        let db = f.core.db.lock().unwrap();
        let (text, data): (String, String) = db
            .query_row("SELECT text, data FROM events WHERE kind='op'", [], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap();
        let data: Value = serde_json::from_str(&data).unwrap();
        assert!(text.ends_with("exit 0, 4 chars"), "{text}");
        assert_eq!(data["code"], 0);
        assert_eq!(data["stderr_tail"], "warming-up");
    }

    #[test]
    fn an_exhausted_parent_keeps_its_completed_children_in_partial() {
        let f = Fixture::new();
        let child = definition(json!({
            "ritual": "costly-child-imp",
            "steps": [{"id": "found", "operation": "data.trim", "arguments": {"text": " finding "}}],
            "return": {"found": "${steps.found.output}"},
        }));
        f.save(&child);
        let parent = definition(json!({
            "ritual": "exhausting-parent-imp", "model": "mock/keyword",
            "mana": {"requests": 0},
            "steps": [
                {"id": "hunt", "ritual": "costly-child-imp", "version": 1},
                {"id": "gather", "model": {"prompt": "over budget"}},
            ],
            "return": {"g": "${steps.gather.output}"},
        }));
        let fin = f.run(parent, None).execute();
        assert_eq!(fin.outcome, Outcome::Exhausted, "{:?}", fin.error);
        assert_eq!(fin.result["partial"]["hunt"]["output"]["found"], "finding", "{}", fin.result);
        assert_eq!(fin.result["partial"]["hunt"]["status"], "returned");
        assert!(fin.result["partial"].get("gather").is_none());
    }

    #[test]
    fn bookkeeping_is_synced_when_a_child_ritual_did_impure_work() {
        let relaxed = || crate::core::RELAXED_WRITES.with(std::cell::Cell::get);
        let f = Fixture::new();
        f.save(&definition(json!({
            "ritual": "pure-leaf-imp",
            "steps": [{"id": "t", "operation": "data.trim", "arguments": {"text": " a "}}],
            "return": {"t": "${steps.t.output}"},
        })));
        f.save(&definition(json!({
            "ritual": "model-leaf-imp", "model": "mock/keyword",
            "steps": [{"id": "m", "model": {"prompt": "hi"}}],
            "return": {"m": "${steps.m.output}"},
        })));
        let parent = |leaf: &str| definition(json!({
            "ritual": "fan-imp", "mana": {"requests": 10},
            "steps": [{"id": "loop", "each": "x in [1, 2]", "steps": [
                {"id": "leaf", "ritual": leaf, "version": 1}]}],
            "return": {"n": "${steps.loop.counts.returned}"},
        }));
        let before = relaxed();
        assert_eq!(f.run(parent("pure-leaf-imp"), None).execute().outcome, Outcome::Returned);
        // Per item: the child's three start records, its pure op, the
        // unchanged usage, and the item's progress, checkpoint and event;
        // then the top checkpoint after the loop.
        assert_eq!(relaxed() - before, 2 * 8 + 1);
        let before = relaxed();
        let fin = f.run(parent("model-leaf-imp"), None).execute();
        assert_eq!(fin.outcome, Outcome::Returned, "{:?}", fin.error);
        // Only the child's start records: a model call makes the usage and
        // the item's bookkeeping durable (and the top checkpoint after it).
        assert_eq!(relaxed() - before, 2 * 3);
    }

    #[test]
    fn top_checkpoints_are_synced_after_impure_steps_only() {
        let relaxed = || crate::core::RELAXED_WRITES.with(std::cell::Cell::get);
        let f = Fixture::new();
        let def = definition(json!({
            "ritual": "top-imp", "model": "mock/keyword", "mana": {"requests": 1},
            "steps": [
                {"id": "a", "operation": "data.trim", "arguments": {"text": " a "}},
                {"id": "m", "model": {"prompt": "hi"}},
                {"id": "b", "operation": "data.trim", "arguments": {"text": " b "}},
            ],
            "return": {"b": "${steps.b.output}"},
        }));
        let before = relaxed();
        assert_eq!(f.run(def, None).execute().outcome, Outcome::Returned);
        // a and b: their op event and the checkpoint after them; m: none.
        assert_eq!(relaxed() - before, 4);
    }

    #[test]
    fn top_checkpoints_read_per_step_rows_after_the_older_whole_frame() {
        let rec = |status: &str, out: Value| json!({"status": status, "kind": "pure", "output": out});
        let legacy = json!({"steps": {"a": rec("returned", json!(1))}, "abstained": false});
        let map = BTreeMap::from([
            ("top".to_string(), legacy),
            ("top#b".to_string(), rec("abstained", json!(2))),
            ("top#c".to_string(), rec("returned", json!(3))),
            ("each:loop#00000000".to_string(), json!({})),
        ]);
        let (steps, abstained) = checkpointed_top(&map);
        assert_eq!(steps.keys().collect::<Vec<_>>(), ["a", "b", "c"]);
        assert_eq!(steps["c"].output, 3);
        assert!(abstained, "a restored abstained step marks the frame");
        assert!(checkpointed_top(&BTreeMap::new()).0.is_empty());
    }

    #[test]
    fn a_top_step_checkpoints_the_ids_its_branches_added() {
        let f = Fixture::new();
        let def = definition(json!({
            "ritual": "branch-rows-imp",
            "steps": [{"id": "gate", "if": "true",
                "then": [{"id": "inner", "operation": "data.trim", "arguments": {"text": " x "}}],
                "else": [{"id": "never", "operation": "data.trim", "arguments": {"text": " y "}}]}],
            "return": {"i": "${steps.inner.output}"},
        }));
        let mut run = f.run(def, None);
        assert_eq!(run.execute().outcome, Outcome::Returned);
        let map = f.core.load_checkpoints(&run.id).unwrap();
        let rows: Vec<&String> = map.keys().collect();
        assert_eq!(rows, ["top#inner", "top#never"], "{map:?}");
        let (steps, _) = checkpointed_top(&map);
        assert_eq!(steps["inner"].output, "x");
        assert_eq!(steps["never"].status, StepStatus::Skipped);
    }

    #[test]
    fn a_filter_reads_inputs_through_params_as_values() {
        let f = Fixture::new();
        let def: Ritual = crate::ritual::parse_file(r#"
ritual: floor-imp
inputs: {floor: integer, team: string}
steps:
  - id: kept
    operation: data.filter
    arguments:
      values: [{team: a, score: 9}, {team: a, score: 2}, {team: "a' or 'x' == 'x", score: 10}]
      predicate: "item.team == params.team and item.score >= params.floor"
      params: {floor: "${inputs.floor}", team: "${inputs.team}"}
return: {kept: "${steps.kept.output}"}
"#).unwrap();
        let mut run = f.run(def, None);
        run.inputs = json!({"floor": 5, "team": "a"});
        let fin = run.execute();
        assert_eq!(fin.outcome, Outcome::Returned, "{:?}", fin.error);
        assert_eq!(fin.result["kept"], json!([{"team": "a", "score": 9}]));
    }

    #[test]
    fn cancelling_a_run_stops_a_command_that_is_still_running() {
        let f = Fixture::with_config(
            "commands:\n  snooze:\n    program: sleep\n    args: ['30']\n    cwd: ROOT/work\n",
        );
        let def = definition(json!({
            "ritual": "snooze-imp",
            "reagents": {"cmd": {"select": ["read"]}},
            "steps": [{"id": "z", "operation": "cmd.read", "arguments": {"command": "snooze"}}],
            "return": {"code": "${steps.z.output.code}"},
        }));
        let mut run = f.run(def, None);
        run.grants = Arc::new(vec![crate::reagent::need("cmd", "read", &[("command", "snooze")], &[])]);
        let cancel = run.cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            cancel.store(true, Ordering::SeqCst);
        });
        let started = Instant::now();
        let fin = run.execute();
        let took = started.elapsed();
        assert_eq!(fin.outcome, Outcome::Cancelled, "{:?}", fin.error);
        assert!(took < Duration::from_millis(1500), "the command kept the run for {took:?}");
    }

    #[test]
    fn cancelling_a_model_request_closes_its_connection_so_the_backend_can_stop() {
        // A backend that reads the request, never answers, and reports when
        // the client hangs up: what Ollama watches to stop generating.
        use std::io::Read;
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = server.local_addr().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let (mut s, _) = server.accept().unwrap();
            let mut buf = [0u8; 4096];
            loop {
                match s.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
            }
            let _ = tx.send(Instant::now());
        });
        let mut f = Fixture::new();
        Arc::get_mut(&mut f.core).unwrap().cfg.ollama_url = Some(format!("http://{addr}"));
        let def = definition(json!({
            "ritual": "slow-model-imp", "model": "ollama/never",
            "steps": [{"id": "m", "model": {"prompt": "hi"}}],
            "return": {"m": "${steps.m.output}"},
        }));
        let mut run = f.run(def, None);
        let cancel = run.cancel.clone();
        let cancelled_at = Arc::new(Mutex::new(None));
        let at = cancelled_at.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            *at.lock().unwrap() = Some(Instant::now());
            cancel.store(true, Ordering::SeqCst);
        });
        let fin = run.execute();
        assert_eq!(fin.outcome, Outcome::Cancelled, "{:?}", fin.error);
        let hung_up = rx.recv_timeout(Duration::from_secs(3)).expect("the connection was left open after the cancel");
        let at = cancelled_at.lock().unwrap().unwrap();
        assert!(hung_up.saturating_duration_since(at) < Duration::from_millis(500), "the backend saw the hang-up {:?} after the cancel", hung_up.saturating_duration_since(at));
    }

    #[test]
    fn cancelling_a_run_stops_waiting_for_a_model_that_has_not_answered() {
        // A backend that accepts the request and never answers.
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = server.local_addr().unwrap();
        std::thread::spawn(move || {
            let mut held = Vec::new();
            for s in server.incoming().flatten() {
                held.push(s);
            }
        });
        let mut f = Fixture::new();
        Arc::get_mut(&mut f.core).unwrap().cfg.ollama_url = Some(format!("http://{addr}"));
        let def = definition(json!({
            "ritual": "slow-model-imp", "model": "ollama/never",
            "steps": [{"id": "m", "model": {"prompt": "hi"}}],
            "return": {"m": "${steps.m.output}"},
        }));
        let mut run = f.run(def, None);
        let cancel = run.cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            cancel.store(true, Ordering::SeqCst);
        });
        let started = Instant::now();
        let fin = run.execute();
        assert_eq!(fin.outcome, Outcome::Cancelled, "{:?}", fin.error);
        assert!(started.elapsed() < Duration::from_millis(1500), "{:?}", started.elapsed());
    }


    /// A local stand-in for Ollama that answers every request with `reply`
    /// and sends each request body it receives to the returned channel.
    pub(crate) fn canned_ollama(reply: Value) -> (String, std::sync::mpsc::Receiver<Value>) {
        use std::io::{BufRead, BufReader, Read, Write};
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = server.local_addr().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for s in server.incoming().flatten() {
                let mut r = BufReader::new(s.try_clone().unwrap());
                let mut first_line = String::new();
                let _ = r.read_line(&mut first_line);
                let mut len = 0usize;
                loop {
                    let mut line = String::new();
                    if r.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                    if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        len = v.trim().parse().unwrap_or(0);
                    }
                }
                let mut body = vec![0; len];
                let _ = r.read_exact(&mut body);
                let text = if first_line.starts_with("POST /api/show") {
                    "{}".to_string()
                } else {
                    let _ = tx.send(serde_json::from_slice(&body).unwrap_or(Value::Null));
                    reply.to_string()
                };
                let mut s = s;
                let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}", text.len());
            }
        });
        (format!("http://{addr}"), rx)
    }

    fn cleanup_ritual(main: Value, finally: Value) -> Ritual {
        definition(json!({
            "ritual": "cleanup-imp",
            "reagents": {"cmd": {"select": ["read"]}},
            "mana": {"cleanup_time": "1s"},
            "steps": main, "finally": finally,
            "return": {"made": "${steps.made.output}"},
        }))
    }

    fn trim(id: &str, text: &str) -> Value {
        json!({"id": id, "operation": "data.trim", "arguments": {"text": text}})
    }

    #[test]
    fn finally_runs_after_a_failure_sees_what_ran_and_keeps_the_failure() {
        let f = Fixture::new();
        let def = cleanup_ritual(
            json!([trim("made", " thing "), trim("boom", "${inputs.nope}"), trim("later", "x")]),
            json!([
                trim("tidy", "${steps.made.output}"),
                {"if": "steps.later.status == \"returned\"", "then": [trim("never", "x")]},
            ]),
        );
        let mut run = f.run(def, None);
        let fin = run.execute();
        assert_eq!(fin.outcome, Outcome::Failed);
        assert!(fin.error.as_deref().unwrap().contains("nope"), "{:?}", fin.error);
        let report = run.finally_report.clone().expect("finally ran");
        assert_eq!(report["outcome"], "returned", "{report}");
        assert_eq!(report["ran"], json!(["tidy"]), "{report}");
    }

    #[test]
    fn a_failing_finally_fails_a_returned_run_but_never_replaces_another_outcome() {
        let f = Fixture::new();
        let mut ok = f.run(cleanup_ritual(json!([trim("made", "a")]), json!([trim("tidy", "${inputs.nope}")])), None);
        let fin = ok.execute();
        assert_eq!(fin.outcome, Outcome::Failed);
        assert!(fin.error.as_deref().unwrap().starts_with("finally: "), "{:?}", fin.error);
        assert_eq!(fin.result["return"], json!({"made": "a"}), "the computed return is kept: {}", fin.result);
        let mut bad = f.run(
            cleanup_ritual(json!([trim("made", "a"), {"id": "x", "operation": "data.missing"}]), json!([trim("tidy", "${inputs.nope}")])),
            None,
        );
        let fin = bad.execute();
        assert_eq!(fin.outcome, Outcome::Invalid, "{:?}", fin.error);
        assert!(!fin.error.as_deref().unwrap().starts_with("finally"), "the main failure is reported: {:?}", fin.error);
        assert_eq!(bad.finally_report.clone().unwrap()["outcome"], "failed");
    }

    #[test]
    fn finally_runs_after_a_stop_and_after_time_runs_out_within_its_own_window() {
        let f = Fixture::with_config(
            "commands:\n  snooze:\n    program: sleep\n    args: ['30']\n    cwd: ROOT/work\n",
        );
        let snooze = json!({"id": "z", "operation": "cmd.read", "arguments": {"command": "snooze"}});
        let grants = Arc::new(vec![crate::reagent::need("cmd", "read", &[("command", "snooze")], &[])]);
        // Stopped in the middle of a command: cleanup still runs, the run stays cancelled.
        let mut run = f.run(cleanup_ritual(json!([trim("made", "a"), snooze.clone()]), json!([trim("tidy", "${steps.made.output}")])), None);
        run.grants = grants.clone();
        let cancel = run.cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            cancel.store(true, Ordering::SeqCst);
        });
        let fin = run.execute();
        assert_eq!(fin.outcome, Outcome::Cancelled, "{:?}", fin.error);
        assert_eq!(run.finally_report.clone().unwrap()["outcome"], "returned");
        // Out of time: cleanup gets `cleanup_time` (1s here), so a cleanup
        // that hangs is cut off, and the run keeps its own outcome.
        let mut def = cleanup_ritual(json!([trim("made", "a"), snooze.clone()]), json!([trim("tidy", "a"), {"id": "hang", "operation": "cmd.read", "arguments": {"command": "snooze"}}]));
        def.mana.time = Some("300ms".into());
        let mut run = f.run(def, None);
        run.grants = grants;
        let started = Instant::now();
        let fin = run.execute();
        let took = started.elapsed();
        assert_eq!(fin.outcome, Outcome::Exhausted, "{:?}", fin.error);
        let report = run.finally_report.clone().unwrap();
        assert_eq!(report["outcome"], "exhausted", "{report}");
        assert_eq!(report["ran"], json!(["tidy"]), "{report}");
        assert!(took < Duration::from_millis(2500), "cleanup was not bounded: {took:?}");
        assert!(took > Duration::from_millis(1000), "cleanup got its window: {took:?}");
    }

    #[test]
    fn an_invocation_think_setting_overrides_the_rituals_and_reaches_ollama() {
        let (url, bodies) = canned_ollama(json!({
            "message": {"role": "assistant", "content": "ok"},
            "done_reason": "stop", "prompt_eval_count": 3, "eval_count": 1,
        }));
        let mut f = Fixture::new();
        Arc::get_mut(&mut f.core).unwrap().cfg.ollama_url = Some(url);
        let def = definition(json!({
            "ritual": "thinker-imp", "model": "ollama/thinker", "settings": {"think": true},
            "steps": [{"id": "m", "model": {"prompt": "hi"}}],
            "return": {"m": "${steps.m.output}"},
        }));
        let mut run = f.run(def, None);
        // What `--set think=false` stores.
        run.settings_override.insert("think".into(), crate::core::setting_value("false"));
        let fin = run.execute();
        assert_eq!(fin.outcome, Outcome::Returned, "{:?}", fin.error);
        let sent = bodies.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(sent["think"], json!(false));
    }

    #[test]
    fn a_truncated_generation_names_the_cap_and_the_tokens_it_used() {
        let (url, bodies) = canned_ollama(json!({
            "message": {"role": "assistant", "content": "{\"verdict\": \"conf", "thinking": "Let me think about this at length..."},
            "done_reason": "length", "prompt_eval_count": 900, "eval_count": 512,
        }));
        let mut f = Fixture::new();
        Arc::get_mut(&mut f.core).unwrap().cfg.ollama_url = Some(url);
        let def = definition(json!({
            "ritual": "thinker-imp", "model": "ollama/thinker",
            "settings": {"num_predict": 512, "num_ctx": 16384, "think": true},
            "steps": [{"id": "m", "model": {"prompt": "hi", "schema": {"type": "object", "properties": {"verdict": {"type": "string"}}, "required": ["verdict"]}}}],
            "return": {"m": "${steps.m.output}"},
        }));
        let mut run = f.run(def, None);
        let fin = run.execute();
        assert_eq!(fin.outcome, Outcome::Invalid, "{:?}", fin.error);
        let err = fin.error.unwrap();
        for want in ["backend truncated generation", "step m", "512 output tokens", "cap of 512", "num_ctx 16384", "thinking on"] {
            assert!(err.contains(want), "`{want}` missing from: {err}");
        }
        let sent = bodies.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(sent["think"], json!(true), "think is forwarded to Ollama");
    }
    #[test]
    fn steps_in_an_if_nested_in_an_untaken_branch_are_skipped() {
        let f = Fixture::new();
        let def = definition(json!({
            "ritual": "nested-if-imp",
            "steps": [{
                "if": "false",
                "then": [{
                    "if": "true",
                    "then": [{"id": "deep", "operation": "data.trim", "arguments": {"text": " a "}}],
                    "else": [{
                        "each": "x in [1]",
                        "id": "loop",
                        "steps": [{"id": "in_loop", "operation": "data.trim", "arguments": {"text": "b"}}],
                    }],
                }],
            }],
            "return": {"deep": "${steps.deep.output}", "loop": "${steps.loop.output}"},
        }));
        let mut run = f.run(def, None);
        let fin = run.execute();
        assert_eq!(fin.outcome, Outcome::Returned, "{:?}", fin.error);
        assert_eq!(fin.result["deep"], Value::Null);
        assert_eq!(fin.result["loop"], Value::Null);
    }

    #[test]
    fn overrides_reach_nested_children_and_their_records() {
        let f = Fixture::new();
        let leaf = definition(json!({
            "ritual": "leaf-imp", "model": "unsupported/must-not-run",
            "settings": {"temperature": 0.9},
            "steps": [{"id": "answer", "model": {"prompt": "hello"}}],
            "return": {"answer": "${steps.answer.output}"},
        }));
        let middle = definition(json!({
            "ritual": "middle-imp", "steps": [{"id": "leaf", "ritual": "leaf-imp", "version": 1}],
            "return": {"answer": "${steps.leaf.output.answer}"},
        }));
        f.save(&leaf);
        f.save(&middle);
        let parent = definition(json!({
            "ritual": "parent-imp", "steps": [{"id": "middle", "ritual": "middle-imp", "version": 1}],
            "return": {"answer": "${steps.middle.output.answer}"},
        }));
        let mut run = f.run(parent, Some("mock/keyword"));
        run.settings_override
            .insert("temperature".into(), json!(0.2));
        let fin = run.execute();
        assert_eq!(fin.outcome, Outcome::Returned, "{:?}", fin.error);
        assert_eq!(fin.result["answer"], "mock");
        let events = f.model_events();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["model"], "mock/keyword");
        assert_eq!(events[0]["payload"]["options"]["temperature"], 0.2);
        let db = f.core.db.lock().unwrap();
        let wrong_children: u64 = db
            .query_row(
                "SELECT COUNT(*) FROM summons WHERE parent IS NOT NULL AND model != 'mock/keyword'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(wrong_children, 0);
    }

    #[test]
    fn a_routed_step_runs_the_chosen_member_and_refuses_any_other() {
        let routed = |pick: &str| {
            definition(json!({
                "ritual": "route-imp",
                "mana": {"requests": 1, "tool_calls": 1},
                "steps": [
                    {"id": "pick", "operation": "data.trim", "arguments": {"text": pick}},
                    {"id": "answer", "model": {"one_of": ["mock/fast", "mock/big"], "choose": "${steps.pick.output}", "prompt": "hello"}},
                ],
                "return": {"answer": "${steps.answer.output}"},
            }))
        };
        let f = Fixture::new();
        // An invocation override does not change a routed step: the set is fixed.
        let mut run = f.run(routed(" mock/big "), Some("mock/override"));
        assert_eq!(run.execute().outcome, Outcome::Returned);
        assert_eq!(f.model_events()[0]["model"], "mock/big");
        let f = Fixture::new();
        let mut run = f.run(routed("mock/other"), None);
        let fin = run.execute();
        assert_eq!(fin.outcome, Outcome::Invalid, "{:?}", fin.error);
        let error = fin.error.unwrap_or_default();
        assert!(error.contains("`mock/other`") && error.contains("mock/fast, mock/big"), "{error}");
        assert!(f.model_events().is_empty(), "nothing is sent for a refused choice");
        assert_eq!(run.meters[0].requests.load(Ordering::SeqCst), 0, "and no request is spent");
    }

    #[test]
    fn each_item_runs_its_chosen_model_from_one_of_and_refuses_outside_set() {
        let panel = |items: &str| {
            definition(json!({
                "ritual": "panel-each",
                "mana": {"requests": 4},
                "steps": [{
                    "id": "votes",
                    "each": format!("j in {items}"),
                    "parallel": 2,
                    "steps": [{
                        "id": "vote",
                        "model": {
                            "one_of": ["mock/keyword", "mock/zzz"],
                            "choose": "${j}",
                            "prompt": "hello"
                        }
                    }]
                }],
                "return": {"votes": "${steps.votes.output}"},
            }))
        };
        let f = Fixture::new();
        let mut run = f.run(panel(r#"["mock/keyword", "mock/zzz"]"#), None);
        let fin = run.execute();
        assert_eq!(fin.outcome, Outcome::Returned, "{:?}", fin.error);
        let used: std::collections::BTreeSet<String> = f
            .model_events()
            .into_iter()
            .map(|e| e["model"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(
            used,
            ["mock/keyword", "mock/zzz"].iter().map(std::string::ToString::to_string).collect()
        );

        // An item outside `one_of` is refused at run time.
        let f2 = Fixture::new();
        let mut bad = f2.run(panel(r#"["mock/keyword", "mock/unlisted"]"#), None);
        let fin2 = bad.execute();
        assert_eq!(fin2.outcome, Outcome::Invalid, "{:?}", fin2.error);
        assert!(
            fin2.error.unwrap_or_default().contains("mock/unlisted"),
            "error should name the unlisted model"
        );
    }

    #[test]
    fn a_pinned_step_model_still_wins_over_an_inherited_override() {
        let f = Fixture::new();
        let mut def = simple_model(None);
        def.steps[0].model.as_mut().unwrap().name = Some("mock/pinned".into());
        let mut run = f.run(def, Some("unsupported/must-not-run"));
        assert_eq!(run.execute().outcome, Outcome::Returned);
        assert_eq!(f.model_events()[0]["model"], "mock/pinned");
    }

    #[test]
    fn final_response_overrun_is_exhausted_and_keeps_actual_usage() {
        let f = Fixture::new();
        let mut run = f.run(simple_model(Some(1)), None);
        let fin = run.execute();
        assert_eq!(fin.outcome, Outcome::Exhausted);
        assert!(run.meters[0].tokens.load(Ordering::SeqCst) > 1);
        assert_eq!(run.meters[0].requests.load(Ordering::SeqCst), 1);
        assert_eq!(
            f.model_events().len(),
            1,
            "over-budget payload evidence must survive"
        );
        assert!(fin.result.get("answer").is_none());
    }

    #[test]
    fn ancestor_overrun_stops_dependent_operations() {
        let f = Fixture::new();
        let mut def = simple_model(Some(1000));
        def.steps.push(
            serde_json::from_value(json!({
                "id": "must-not-run", "operation": "mail.search", "arguments": {"folder": "Inbox"},
            }))
            .unwrap(),
        );
        let mut run = f.run(def, None);
        let ancestor = Arc::new(Meter::new(&ritual::Mana {
            tokens: Some(1),
            ..Default::default()
        }));
        run.meters.push(ancestor.clone());
        assert_eq!(run.execute().outcome, Outcome::Exhausted);
        assert!(ancestor.tokens.load(Ordering::SeqCst) > 1);
        let operations: u64 = f
            .core
            .db
            .lock()
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM events WHERE kind IN ('op', 'op.refused')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(operations, 0);
    }

    #[test]
    fn exact_token_boundary_can_return_but_cannot_admit_another_request() {
        let f = Fixture::new();
        let mut first = f.run(simple_model(None), None);
        assert_eq!(first.execute().outcome, Outcome::Returned);
        let used = first.meters[0].tokens.load(Ordering::SeqCst);
        let mut exact = f.run(simple_model(Some(used)), None);
        assert_eq!(exact.execute().outcome, Outcome::Returned);
        assert!(matches!(exact.meters[0].check(), Err(Fail::Exhausted(_))));
    }

    #[test]
    fn failed_attempts_consume_request_mana() {
        let f = Fixture::new();
        let mut run = f.run(simple_model(None), Some("unsupported/no-network"));
        assert_eq!(run.execute().outcome, Outcome::Failed);
        assert_eq!(run.meters[0].requests.load(Ordering::SeqCst), 1);
        run.model_override = Some("mock/keyword".into());
        assert_eq!(run.execute().outcome, Outcome::Exhausted);
        assert_eq!(f.model_events().len(), 0);
    }

    #[test]
    fn earliest_ancestor_deadline_and_smallest_remaining_tokens_win() {
        let f = Fixture::new();
        let mut run = f.run(simple_model(Some(100)), None);
        run.meters[0].tokens.store(20, Ordering::SeqCst);
        let ancestor = Arc::new(Meter {
            max_requests: None,
            max_tokens: Some(50),
            deadline: Some(Instant::now() + Duration::from_millis(50)),
            requests: AtomicU64::new(0),
            tokens: AtomicU64::new(30),
            ..Meter::new(&ritual::Mana::default())
        });
        run.meters.push(ancestor);
        let (timeout, tokens) = run.request_limits();
        assert!(timeout.unwrap() <= Duration::from_millis(50));
        assert_eq!(tokens, Some(20));
        let expired = Arc::new(Meter {
            max_requests: None,
            max_tokens: None,
            deadline: Some(Instant::now() - Duration::from_millis(1)),
            requests: AtomicU64::new(0),
            tokens: AtomicU64::new(0),
            ..Meter::new(&ritual::Mana::default())
        });
        run.meters.push(expired);
        assert!(matches!(run.check_live(), Err(Fail::Exhausted(_))));
        assert_eq!(run.execute().outcome, Outcome::Exhausted);
        assert!(f.model_events().is_empty());
    }
    #[test]
    fn interrupted_item_preserves_prior_effects() {
        let mut f = Fixture::new();
        let mailbox = f.root.join("mail");
        std::fs::create_dir_all(mailbox.join("Inbox")).unwrap();
        std::fs::write(mailbox.join("Inbox/001.eml"), "Subject: receipt\n\nbody").unwrap();
        Arc::get_mut(&mut f.core).unwrap().cfg.mail_root =
            Some(mailbox.to_string_lossy().into_owned());
        let def = definition(
            json!({"ritual":"partial","model":"mock/keyword","mana":{"requests":0},
            "requires":[{"reagent":"mail","action":"search"},{"reagent":"mail","action":"move"}],
            "steps":[{"id":"selected","operation":"mail.search","arguments":{"folder":"Inbox"}},
              {"id":"batch","each":"message in steps.selected.output","steps":[
                {"id":"move","operation":"mail.move","arguments":{"message":"${message.id}","folder":"Receipts"}},
                {"id":"infer","model":{"prompt":"receipt"}}]}]}),
        );
        let mut run = f.run(def.clone(), None);
        run.grants = Arc::new(
            def.requires
                .iter()
                .flat_map(ritual::Requirement::atoms)
                .collect(),
        );
        let fin = run.execute();
        assert_eq!(fin.outcome, Outcome::Exhausted);
        assert!(mailbox.join("Receipts/001.eml").exists());
        assert_eq!(fin.result["partial"]["batch"]["counts"]["remaining"], 1);
        assert_eq!(
            fin.result["partial"]["batch"]["items"][0]["interrupted"],
            true
        );
        assert_eq!(
            fin.result["partial"]["batch"]["items"][0]["effects"][0]["state"],
            "applied"
        );
    }

    #[test]
    fn ancestor_tool_and_item_limits_are_not_free() {
        let f = Fixture::new();
        let mut run = f.run(simple_model(None), None);
        let limit = ritual::Mana {
            tool_calls: Some(1),
            items: Some(1),
            ..Default::default()
        };
        run.meters.push(Arc::new(Meter::new(&limit)));
        assert!(run.admit_tools(2, "s").is_err());
        assert_eq!(run.meters[0].tool_calls.load(Ordering::SeqCst), 0);
        run.admit_tools(1, "s").unwrap();
        assert!(run.admit_tools(1, "s").is_err());
        run.admit_item("s").unwrap();
        assert!(run.admit_item("s").is_err());
    }

    #[test]
    fn declared_return_schema_is_enforced() {
        let f = Fixture::new();
        let mut def = simple_model(None);
        def.output_schema = Some(json!({"type":"object","required":["missing"]}));
        assert_eq!(f.run(def, None).execute().outcome, Outcome::Failed);
    }
    #[test]
    fn deterministic_children_work_under_zero_model_budget() {
        let f = Fixture::new();
        let child = definition(
            json!({"ritual":"sum","reagents":{"data":{"select":["sum_integers"]}},"steps":[{"id":"s","operation":"data.sum_integers","arguments":{"values":[2,3]}}],"return":{"total":"${steps.s.output}"}}),
        );
        f.save(&child);
        let parent = definition(
            json!({"ritual":"parent","mana":{"requests":0},"steps":[{"id":"c","ritual":"sum","version":1}],"return":{"total":"${steps.c.output.total}"}}),
        );
        let mut run = f.run(parent, None);
        let done = run.execute();
        assert_eq!(done.outcome, Outcome::Returned);
        assert_eq!(done.result, json!({"total":5}));
        assert_eq!(run.meters[0].requests.load(Ordering::SeqCst), 0);
        assert!(f.model_events().is_empty());
    }
    #[test]
    fn job_guard_reaches_children_and_blocks_held_writes_before_petition_creation() {
        let f = Fixture::new();
        let child = definition(
            json!({"ritual":"writer","steps":[{"id":"write","operation":"mail.move","arguments":{"message":"001","folder":"Inbox"},"hold":true}]}),
        );
        f.save(&child);
        let parent =
            definition(json!({"ritual":"parent","steps":[{"id":"child","ritual":"writer"}]}));
        let manifest:crate::jobs::Manifest=serde_json::from_value(json!({"job":"guard-test","ritual":"parent","items":[{"id":"1","version":"v1","args":{}}]})).unwrap();
        let claim = {
            let mut db = f.core.db.lock().unwrap();
            crate::jobs::create(&mut db, &manifest, &json!({}), crate::util::now_ms(), "owner").unwrap();
            crate::jobs::claim(
                &mut db,
                "guard-test",
                "worker",
                1,
                60000,
                crate::util::now_ms(),
            )
            .unwrap()
            .remove(0)
        };
        let mut run = f.run(parent, None);
        run.job_claim = Some(claim);
        let done = run.execute();
        assert_eq!(done.outcome, Outcome::Failed);
        assert!(done.error.unwrap().contains("shared job workers cannot"));
        let n: i64 = f
            .core
            .db
            .lock()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM petitions", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 0);
    }

    #[test]
    fn abstention_cannot_flow_into_a_write() {
        let f = Fixture::new();
        let def = definition(json!({"ritual":"abstain","model":"mock/keyword","steps":[
            {"id":"a","model":{"prompt":"x","abstain_if":"true"}},
            {"id":"write","operation":"mail.move","arguments":{"message":"001","folder":"Inbox"},"hold":true}]}));
        let done = f.run(def, None).execute();
        assert_eq!(done.outcome, Outcome::Failed);
        assert!(done.error.unwrap().contains("abstained result"));
        let count: i64 = f
            .core
            .db
            .lock()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM petitions", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 0);
    }

    /// A ritual saved before the compile rules on withheld output, run as
    /// it is: the run-time rule alone must stop it.
    #[test]
    fn a_withheld_read_stops_a_ritual_the_compiler_would_now_refuse() {
        let held = |id: &str| json!({"id": id, "operation": "mail.move", "hold": true,
            "arguments": {"message": "001", "folder": "Inbox"}});
        let abstaining_loop = json!({"id": "loop", "each": "t in [\"a\"]", "steps": [
            {"id": "ask", "model": {"prompt": "x", "abstain_if": "true"}}]});

        // Data: no retry, no fallback, and nothing after it.
        let f = Fixture::new();
        let def = definition(json!({"ritual": "read-after-loop", "model": "mock/keyword", "steps": [
            abstaining_loop.clone(),
            {"id": "note", "operation": "data.trim", "retry": 2,
             "arguments": {"text": "${steps.loop.output.0.outputs.ask}"},
             "fallback": [held("w1")]},
            held("w2")]}));
        let done = f.run(def, None).execute();
        assert_eq!(done.outcome, Outcome::Failed);
        let error = done.error.unwrap();
        assert!(error.contains("withheld") && error.contains("steps.loop.values"), "{error}");
        assert_eq!(petition_count(&f), 0, "a withheld read reached a fallback or a later step");

        // A condition with no `unknown:` branch: neither branch, nothing after.
        let f = Fixture::new();
        let def = definition(json!({"ritual": "condition-after-loop", "model": "mock/keyword", "steps": [
            abstaining_loop,
            {"if": "steps.loop.output.0.outputs.ask != 'spam'", "then": [held("w1")], "else": [held("w2")]},
            held("w3")]}));
        let done = f.run(def, None).execute();
        assert_eq!(done.outcome, Outcome::Failed);
        assert!(done.error.unwrap().contains("unknown"));
        assert_eq!(petition_count(&f), 0, "an undecided condition ran a branch or a later step");
    }

    #[test]
    fn checkpoints_from_an_older_core_are_stripped_on_load() {
        // An older core checkpointed an abstained step and item with what
        // the model said.
        let map: BTreeMap<String, Value> = BTreeMap::from([
            ("top#ask".to_string(), json!({"status": "abstained", "kind": "model", "output": {"category": "injected"}})),
            ("top#plain".to_string(), json!({"status": "returned", "kind": "pure", "output": "kept"})),
            ("top#picked".to_string(), json!({"status": "returned", "kind": "pure", "output":
                {"item": "sender-chosen", "status": "abstained", "error": null,
                 "outputs": {"ask": {"category": "injected"}}, "steps": {"ask": "abstained"},
                 "effects": [], "interrupted": false}})),
            ("top#done".to_string(), json!({"status": "returned", "kind": "each", "output": [
                {"item": "sender-chosen", "status": "abstained", "error": null,
                 "outputs": {"ask": {"category": "injected"}}, "steps": {"ask": "abstained"},
                 "effects": [], "interrupted": false}]})),
            ("each:loop#00000000".to_string(), json!({
                "item": "sender-chosen", "status": "abstained", "error": null,
                "outputs": {"ask": {"category": "injected"}}, "steps": {"ask": "abstained"},
                "effects": [], "interrupted": false})),
            ("each:loop#00000001".to_string(), json!({
                "item": "1", "status": "returned", "error": null,
                "outputs": {"ask": {"category": "kept"}}, "steps": {"ask": "returned"},
                "effects": [], "interrupted": false})),
        ]);
        let (steps, abstained) = checkpointed_top(&map);
        assert!(abstained);
        assert_eq!(steps["ask"].output, Value::Null);
        assert_eq!(steps["plain"].output, json!("kept"));
        let items = checkpointed_items(&map, "loop");
        assert_eq!(items.len(), 2);
        assert!(items[0].outputs.is_empty());
        assert_eq!(items[1].outputs["ask"]["category"], "kept");
        assert_eq!(items[0].item, "0");
        assert_eq!(steps["done"].output[0]["item"], "0");
        let all = serde_json::to_string(&(&steps, &items)).unwrap();
        assert!(!all.contains("injected") && !all.contains("sender-chosen"), "{all}");
    }

    #[test]
    fn a_failed_run_keeps_no_abstained_output_in_its_partial_result() {
        let f = Fixture::new();
        let def = definition(json!({"ritual": "partial", "model": "mock/keyword", "steps": [
            {"id": "loop", "each": "t in [\"a\"]", "steps": [
                {"id": "ask", "model": {"prompt": "marker-in-prompt", "abstain_if": "true"}}]},
            {"id": "sub", "model": {"prompt": "x", "abstain_if": "true"}},
            {"id": "bad", "operation": "data.parse_json", "arguments": {"text": "not json"}}]}));
        let done = f.run(def, None).execute();
        assert_ne!(done.outcome, Outcome::Returned);
        let partial = done.result.to_string();
        assert!(partial.contains("partial"), "{partial}");
        assert!(!partial.contains("mock"), "abstained output in the partial result: {partial}");
        assert!(partial.contains("abstained"), "{partial}");
    }

    fn simulated_fixture(f: &mut Fixture, requires: Value) -> (Ritual, std::path::PathBuf) {
        let mailbox = f.root.join("mail");
        std::fs::create_dir_all(mailbox.join("Inbox")).unwrap();
        std::fs::write(mailbox.join("Inbox/001.eml"), "Subject: receipt\n\nbody").unwrap();
        Arc::get_mut(&mut f.core).unwrap().cfg.mail_root =
            Some(mailbox.to_string_lossy().into_owned());
        let def = definition(json!({"ritual":"held-sim","requires":requires,
            "steps":[{"id":"selected","operation":"mail.search","arguments":{"folder":"Inbox"}},
              {"id":"batch","each":"message in steps.selected.output","steps":[
                {"id":"move","operation":"mail.move","hold":true,
                 "arguments":{"message":"${message.id}","folder":"Receipts"},
                 "verify":{"observe":"mail.locate","arguments":{"message":"${message.id}"},"expect":{"folder":"Receipts"}}}]}]}));
        (def, mailbox)
    }

    fn simulated_run(f: &Fixture, def: Ritual) -> Run {
        let mut run = f.run(def.clone(), None);
        run.grants = Arc::new(
            def.requires
                .iter()
                .flat_map(ritual::Requirement::atoms)
                .collect(),
        );
        run.io = Arc::new(crate::io::Gated::simulate(Arc::new(crate::io::Live)));
        run
    }

    fn petition_count(f: &Fixture) -> i64 {
        f.core
            .db
            .lock()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM petitions", [], |r| r.get(0))
            .unwrap()
    }

    #[test]
    fn simulated_run_never_performs_or_holds_an_mcp_write() {
        let mut f = Fixture::new();
        let marker = f.root.join("server-started");
        Arc::get_mut(&mut f.core).unwrap().cfg.mcp_reagents.insert(
            "ext".into(),
            crate::util::McpReagentConfig {
                command: vec!["touch".into(), marker.to_string_lossy().into_owned()],
                tools: [(
                    "send".to_string(),
                    crate::util::McpToolConfig { effect: "write".into(), description: None, targets: None },
                )]
                .into_iter()
                .collect(),
                ..Default::default()
            },
        );
        let def = definition(json!({"ritual":"mcp-sim",
            "requires":[{"reagent":"ext","action":"send"}],
            "steps":[{"id":"send","operation":"ext.send","arguments":{"to":"x"}},
                     {"id":"held","operation":"ext.send","hold":true,"unbound":true,"arguments":{"to":"y"}}]}));
        let mut run = simulated_run(&f, def);
        let id = run.id.clone();
        let fin = run.execute();
        assert_eq!(fin.outcome, Outcome::Returned, "{:?}", fin.error);
        assert!(!marker.exists(), "the MCP server was started");
        assert_eq!(petition_count(&f), 0);
        let fences: i64 = f
            .core
            .db
            .lock()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM effect_fence WHERE summon=?1", [&id], |r| r.get(0))
            .unwrap();
        assert_eq!(fences, 0);
    }

    #[test]
    fn simulated_hold_files_no_petition_and_records_would_hold() {
        let mut f = Fixture::new();
        let (def, mailbox) = simulated_fixture(
            &mut f,
            json!([{"reagent":"mail","action":"search"},{"reagent":"mail","action":"locate"},
                   {"reagent":"mail","action":"move","on":{"folder":"Inbox"},"into":{"folder":["Receipts"]}}]),
        );
        let mut run = simulated_run(&f, def);
        let id = run.id.clone();
        let fin = run.execute();
        assert_eq!(fin.outcome, Outcome::Returned, "{:?}", fin.error);
        assert_eq!(petition_count(&f), 0);
        assert!(mailbox.join("Inbox/001.eml").exists());
        assert!(!mailbox.join("Receipts/001.eml").exists());
        let events: Vec<(String, String, Value)> = {
            let db = f.core.db.lock().unwrap();
            let mut q = db
                .prepare("SELECT kind,text,data FROM events WHERE summon=?1 ORDER BY seq")
                .unwrap();
            q.query_map([&id], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })
            .unwrap()
            .map(|r| {
                let (k, t, d) = r.unwrap();
                (k, t, serde_json::from_str(&d).unwrap())
            })
            .collect()
        };
        assert!(events.iter().all(|e| e.0 != "held"));
        let op = events
            .iter()
            .find(|e| e.0 == "op" && e.2["operation"] == "mail.move")
            .expect("move op event");
        assert_eq!(op.2["state"], "simulated");
        assert_eq!(op.2["would_hold"], true);
        let check = events.iter().find(|e| e.0 == "check").expect("check event");
        assert_eq!(check.1, "move check skipped: simulated");
        assert!(events.iter().all(|e| !e.1.contains("verified")));
        let reads = events
            .iter()
            .find(|e| e.0 == "op" && e.2["operation"] == "mail.search")
            .unwrap();
        assert_eq!(reads.2["state"], "applied");
    }

    #[test]
    fn simulated_hold_still_refuses_an_ungranted_write() {
        let mut f = Fixture::new();
        let (def, mailbox) = simulated_fixture(
            &mut f,
            json!([{"reagent":"mail","action":"search"},{"reagent":"mail","action":"locate"}]),
        );
        let fin = simulated_run(&f, def).execute();
        assert_ne!(fin.outcome, Outcome::Returned);
        assert_eq!(petition_count(&f), 0);
        assert!(mailbox.join("Inbox/001.eml").exists());
        assert!(!mailbox.join("Receipts/001.eml").exists());
    }

    #[test]
    fn each_keep_limits_item_outputs_to_named_steps() {
        let f = Fixture::new();
        let def = definition(json!({
            "ritual": "keep-some",
            "reagents": {"data": {"select": ["arithmetic", "trim"]}},
            "mana": {"requests": 0, "tool_calls": 20, "time": "10s"},
            "steps": [{
                "id": "batch",
                "each": "x in [1, 2]",
                "keep": ["mul"],
                "steps": [
                    {"id": "big", "operation": "data.trim", "arguments": {"text": "  lots of text  "}},
                    {"id": "mul", "operation": "data.arithmetic",
                     "arguments": {"left": "${x}", "right": 10, "operator": "multiply"}}
                ]
            }],
            "return": {"items": "${steps.batch.output}"}
        }));
        let fin = f.run(def, None).execute();
        assert_eq!(fin.outcome, Outcome::Returned, "{:?}", fin.error);
        for (it, want) in fin.result["items"].as_array().unwrap().iter().zip([10, 20]) {
            assert_eq!(it["outputs"], json!({"mul": want}));
            // Step statuses are still recorded for every step.
            assert!(it["steps"].get("big").is_some());
        }
    }

    #[test]
    fn parallel_each_preserves_order_and_enforces_atomic_limits() {
        let f = Fixture::new();
        let def = definition(json!({
            "ritual": "par-mul",
            "reagents": {"data": {"select": ["arithmetic"]}},
            "mana": {"requests": 0, "tool_calls": 10, "time": "10s"},
            "steps": [{
                "id": "batch",
                "each": "x in [1, 2, 3, 4]",
                "parallel": 3,
                "steps": [{
                    "id": "mul",
                    "operation": "data.arithmetic",
                    "arguments": {"left": "${x}", "right": 10, "operator": "multiply"}
                }]
            }],
            "return": {"items": "${steps.batch.output}"}
        }));
        let mut run = f.run(def, None);
        let fin = run.execute();
        assert_eq!(fin.outcome, Outcome::Returned, "{:?}", fin.error);
        let items = fin.result["items"].as_array().unwrap();
        let outs: Vec<i64> = items
            .iter()
            .map(|it| it["outputs"]["mul"].as_i64().unwrap())
            .collect();
        assert_eq!(outs, vec![10, 20, 30, 40]);

        // The pure body spent nothing.
        assert_eq!(run.meters[0].tool_calls.load(Ordering::SeqCst), 0);
        assert_eq!(run.meters[0].items.load(Ordering::SeqCst), 0);

        // Atomic limit: 4 model items with parallel=4 and items=2 must never
        // pass 2 items or 2 requests.
        let capped = definition(json!({
            "ritual": "par-cap", "model": "mock/keyword",
            "mana": {"requests": 2, "items": 2, "time": "10s"},
            "steps": [{
                "id": "batch",
                "each": "x in [1, 2, 3, 4]",
                "parallel": 4,
                "steps": [{"id": "say", "model": {"prompt": "your receipt ${x}"}}]
            }]
        }));
        let mut run2 = f.run(capped, None);
        let fin2 = run2.execute();
        assert_eq!(fin2.outcome, Outcome::Exhausted);
        assert!(run2.meters[0].items.load(Ordering::SeqCst) <= 2);
        assert!(run2.meters[0].requests.load(Ordering::SeqCst) <= 2);
    }

    #[test]
    fn pure_retries_are_free_and_fallback_recovers_after_exhausting_retries() {
        let f = Fixture::new();
        let def = definition(json!({
            "ritual": "retry-fb",
            "reagents": {"data": {"select": ["parse_json", "arithmetic"]}},
            "mana": {"requests": 0, "tool_calls": 5, "time": "10s"},
            "steps": [{
                "id": "parsed",
                "operation": "data.parse_json",
                "arguments": {"text": "not json"},
                "retry": 2,
                "fallback": [{
                    "id": "fb",
                    "operation": "data.arithmetic",
                    "arguments": {"left": 40, "right": 2, "operator": "add"}
                }]
            }],
            "return": {"val": "${steps.parsed.output}"}
        }));
        let mut run = f.run(def, None);
        let fin = run.execute();
        assert_eq!(fin.outcome, Outcome::Returned, "{:?}", fin.error);
        assert_eq!(fin.result["val"], json!(42));
        // 3 attempts (1 + retry 2) and the fallback are all pure: no tool calls.
        assert_eq!(run.meters[0].tool_calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn file_size_bounds_are_catchable_failures_and_stat_hashes_big_files() {
        let f = Fixture::new();
        let dir = f.root.join("big-files");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("small.txt"), "0123456789").unwrap();
        let big: Vec<u8> = (0..(3 * 1048576 / 2)).map(|i| (i % 251) as u8).collect();
        std::fs::write(dir.join("big.bin"), &big).unwrap();
        let root = dir.to_string_lossy().into_owned();
        // read_text over max_bytes is caught by `fallback:`, and an `each`
        // with `on_failure: continue` goes on past it; stat of a >1 MiB file
        // returns its streamed digest.
        let def = definition(json!({
            "ritual": "size-bounds",
            "reagents": {"data": {"select": ["arithmetic"]}},
            "requires": [
                {"reagent":"file","action":"read_text","on":{"root":&root}},
                {"reagent":"file","action":"stat","on":{"root":&root}}
            ],
            "mana": {"requests": 0, "tool_calls": 10, "time": "30s"},
            "steps": [
                {
                    "id": "head",
                    "operation": "file.read_text",
                    "arguments": {"root": &root, "path": "small.txt", "max_bytes": 4},
                    "fallback": [{
                        "id": "fb",
                        "operation": "data.arithmetic",
                        "arguments": {"left": 40, "right": 2, "operator": "add"}
                    }]
                },
                {"id": "batch", "each": "p in [\"small.txt\", \"big.bin\"]", "on_failure": "continue", "steps": [
                    {"id": "read", "operation": "file.read_text",
                     "arguments": {"root": &root, "path": "${p}", "max_bytes": 1048576}}
                ]},
                {"id": "st", "operation": "file.stat", "arguments": {"root": &root, "path": "big.bin"}}
            ],
            "return": {"head": "${steps.head.output}", "batch": "${steps.batch.output}", "st": "${steps.st.output}"}
        }));
        let mut run = granted(&f, def);
        let fin = run.execute();
        assert_eq!(fin.outcome, Outcome::Returned, "{:?} {}", fin.error, fin.result);
        assert_eq!(fin.result["head"], json!(42));
        let items = &fin.result["batch"];
        assert_eq!(items[0]["status"], "returned", "{}", fin.result);
        assert_eq!(items[1]["status"], "failed", "{}", fin.result);
        assert!(
            items[1]["error"].as_str().unwrap_or_default().contains("over max_bytes 1048576"),
            "{}",
            fin.result
        );
        assert_eq!(fin.result["st"]["bytes"], json!(big.len()));
        assert_eq!(fin.result["st"]["sha256"], json!(crate::util::sha256_hex(&big)));
    }

    #[test]
    fn preflight_prompt_sizing_rejects_oversized_prompt_before_dispatch() {
        let f = Fixture::new();
        let long_prompt = "x".repeat(400);
        let def = definition(json!({
            "ritual": "oversized-prompt",
            "model": "mock/keyword",
            "mana": {"requests": 1, "tokens": 20, "time": "10s"},
            "steps": [{
                "id": "ask",
                "model": {
                    "prompt": long_prompt
                }
            }],
            "return": {"ans": "${steps.ask.output}"}
        }));
        let mut run = f.run(def, None);
        let fin = run.execute();
        assert_eq!(fin.outcome, Outcome::Exhausted, "{:?}", fin.error);
        assert!(
            fin.error
                .as_deref()
                .is_some_and(|e| e.contains("estimated prompt size")),
            "{:?}",
            fin.error
        );
        // Refused before admitting a model request.
        assert_eq!(run.meters[0].requests.load(Ordering::SeqCst), 0);
        assert_eq!(run.meters[0].tokens.load(Ordering::SeqCst), 0);
    }

    // ---------------------------------------------------------------- sight

    use crate::reagents::sight_reagent::issue_key;
    use summonr_test_support::{JPEG_1X1, PNG_1X1};

    /// A ritual whose `look` model step sees `images`, after the steps in
    /// `before` (default: read `a.png` beneath `root`).
    fn sight_ritual(root: &str, model: &str, before: Option<Value>, images: Value) -> Ritual {
        let before = before.unwrap_or_else(|| {
            json!([{"id":"page","operation":"sight.read_image","arguments":{"root":root,"path":"a.png"}}])
        });
        let mut steps = before.as_array().unwrap().clone();
        steps.push(json!({"id":"look","model":{"prompt":"what is this","images":images}}));
        definition(json!({
            "ritual":"sight-imp","model":model,
            "inputs":{"h":{"type":"object"},"hs":{"type":"list"}},
            "requires":[
                {"reagent":"sight","action":"read_image","on":{"root":root}},
                {"reagent":"file","action":"write_text","on":{"root":root}}
            ],
            "steps":steps,
            "return":{"seen":"${steps.look.output}"},
        }))
    }

    /// A `scans` directory holding `a.png` and `b.jpg`.
    fn image_dir(f: &Fixture) -> (PathBuf, String) {
        let dir = f.root.join("scans");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.png"), PNG_1X1).unwrap();
        std::fs::write(dir.join("b.jpg"), JPEG_1X1).unwrap();
        let root = dir.to_string_lossy().into_owned();
        (dir, root)
    }

    fn granted(f: &Fixture, def: Ritual) -> Run {
        let mut run = f.run(def.clone(), None);
        run.grants = Arc::new(def.requires.iter().flat_map(ritual::Requirement::atoms).collect());
        run
    }

    fn handle(root: &str, path: &str, data: &[u8]) -> Value {
        json!({"kind":"image","root":root,"path":path,"sha256":crate::util::sha256_hex(data),
               "mime":"image/png","bytes":data.len(),"width":1,"height":1})
    }

    fn all_event_text(f: &Fixture) -> String {
        let db = f.core.db.lock().unwrap();
        let mut q = db.prepare("SELECT data FROM events").unwrap();
        q.query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .map(Result::unwrap)
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn requests(run: &Run) -> u64 {
        run.meters[0].requests.load(Ordering::SeqCst)
    }

    #[test]
    fn image_step_sends_parts_and_records_digests() {
        let f = Fixture::new();
        let (_, root) = image_dir(&f);
        let before = json!([
            {"id":"page","operation":"sight.read_image","arguments":{"root":&root,"path":"a.png"}},
            {"id":"photo","operation":"sight.read_image","arguments":{"root":&root,"path":"b.jpg"}}
        ]);
        let def = sight_ritual(&root, "mock/keyword", Some(before), json!(["${steps.page.output}", "${steps.photo.output}"]));
        let mut run = granted(&f, def);
        let fin = run.execute();
        assert_eq!(fin.outcome, Outcome::Returned, "{:?}", fin.error);
        assert_eq!(requests(&run), 1);
        let (png, jpg) = (crate::util::sha256_hex(PNG_1X1), crate::util::sha256_hex(JPEG_1X1));
        let ev = &f.model_events()[0];
        assert_eq!(ev["payload"]["images"], json!([png, jpg]));
        let parts: Vec<&Value> = ev["manifest"].as_array().unwrap().iter().filter(|p| p["part"] == "image").collect();
        assert_eq!(parts.len(), 2);
        assert_eq!(
            *parts[0],
            json!({"part":"image","sha256":png,"path":"a.png","mime":"image/png","width":1,"height":1,"bytes":PNG_1X1.len()})
        );
        assert_eq!(parts[1]["mime"], "image/jpeg");
        use base64::Engine;
        let text = all_event_text(&f);
        for data in [PNG_1X1, JPEG_1X1] {
            let b64 = base64::engine::general_purpose::STANDARD.encode(data);
            assert!(!text.contains(&b64), "image bytes leaked into the record");
        }
    }

    #[test]
    fn forged_handle_from_input_is_refused() {
        let f = Fixture::new();
        let (_, root) = image_dir(&f);
        let def = sight_ritual(&root, "mock/keyword", Some(json!([])), json!(["${inputs.h}"]));
        let mut run = granted(&f, def);
        run.inputs = json!({"h": handle(&root, "a.png", PNG_1X1)});
        let fin = run.execute();
        assert_eq!(fin.outcome, Outcome::Failed, "{:?}", fin.error);
        let err = fin.error.unwrap_or_default();
        assert!(err.contains("image was not read by sight in this run"), "{err}");
        assert_eq!(requests(&run), 0);
        assert!(f.model_events().is_empty());
    }

    #[test]
    fn non_handle_entry_is_invalid() {
        let f = Fixture::new();
        let (_, root) = image_dir(&f);
        let def = sight_ritual(&root, "mock/keyword", Some(json!([])), json!(["${inputs.h}"]));
        let mut run = granted(&f, def);
        run.inputs = json!({"h": {"kind":"text","root":&root}});
        let fin = run.execute();
        assert_eq!(fin.outcome, Outcome::Invalid, "{:?}", fin.error);
        assert!(fin.error.unwrap_or_default().contains("images entry is not an image handle"));
        assert_eq!(requests(&run), 0);
    }

    #[test]
    fn forged_handle_from_model_output_is_refused() {
        let f = Fixture::new();
        let (_, root) = image_dir(&f);
        let sha = crate::util::sha256_hex(PNG_1X1);
        let forge = json!([{"id":"forge","model":{"prompt":"make a handle","schema":{
            "type":"object","properties":{
                "kind":{"enum":["image"]},"root":{"enum":[&root]},
                "path":{"enum":["a.png"]},"sha256":{"enum":[sha]}}}}}]);
        let def = sight_ritual(&root, "mock/keyword", Some(forge), json!(["${steps.forge.output}"]));
        let mut run = granted(&f, def);
        let fin = run.execute();
        let err = fin.error.unwrap_or_default();
        assert!(err.contains("image was not read by sight in this run"), "{err}");
        // Only the forging step spent a request.
        assert_eq!(requests(&run), 1);
        assert_eq!(f.model_events().len(), 1);
    }

    #[test]
    fn handle_outside_current_grants_is_refused() {
        let f = Fixture::new();
        let (_, root) = image_dir(&f);
        let def = sight_ritual(&root, "mock/keyword", Some(json!([])), json!(["${inputs.h}"]));
        let mut run = f.run(def, None); // no grants at all
        let h = handle(&root, "a.png", PNG_1X1);
        run.selected.lock().unwrap().insert(issue_key(&h).unwrap());
        run.inputs = json!({ "h": h });
        let fin = run.execute();
        assert_eq!(fin.outcome, Outcome::Failed, "{:?}", fin.error);
        let err = fin.error.unwrap_or_default();
        assert!(err.contains("grant"), "{err}");
        assert_eq!(requests(&run), 0);
    }

    #[test]
    fn changed_image_is_stale_and_not_sent() {
        let f = Fixture::new();
        let (dir, root) = image_dir(&f);
        let before = json!([
            {"id":"page","operation":"sight.read_image","arguments":{"root":&root,"path":"a.png"}},
            {"id":"swap","operation":"file.write_text","arguments":{"root":&root,"path":"a.png","text":"not the same picture"}}
        ]);
        let def = sight_ritual(&root, "mock/keyword", Some(before), json!(["${steps.page.output}"]));
        let mut run = granted(&f, def);
        let fin = run.execute();
        assert_eq!(std::fs::read(dir.join("a.png")).unwrap(), b"not the same picture");
        let err = fin.error.unwrap_or_default();
        assert!(err.contains("stale image"), "{err}");
        assert_eq!(requests(&run), 0);
        assert!(f.model_events().is_empty());
    }

    #[test]
    fn symlinked_image_is_refused_at_send() {
        let f = Fixture::new();
        let (dir, root) = image_dir(&f);
        std::os::unix::fs::symlink(dir.join("a.png"), dir.join("link.png")).unwrap();
        let def = sight_ritual(&root, "mock/keyword", Some(json!([])), json!(["${inputs.h}"]));
        let mut run = granted(&f, def);
        // As if issued for a regular file later replaced by a symlink.
        let h = handle(&root, "link.png", PNG_1X1);
        run.selected.lock().unwrap().insert(issue_key(&h).unwrap());
        run.inputs = json!({ "h": h });
        let fin = run.execute();
        assert_eq!(fin.outcome, Outcome::Failed, "{:?}", fin.error);
        let err = fin.error.unwrap_or_default();
        assert!(err.contains("stale image"), "{err}");
        assert_eq!(requests(&run), 0);
    }

    #[test]
    fn too_many_images_refused() {
        let f = Fixture::new();
        let (_, root) = image_dir(&f);
        // A single reference to a list is counted after flattening.
        let def = sight_ritual(&root, "mock/keyword", Some(json!([])), json!("${inputs.hs}"));
        let mut run = granted(&f, def);
        let h = handle(&root, "a.png", PNG_1X1);
        run.inputs = json!({ "hs": vec![h; 9] });
        let fin = run.execute();
        assert_eq!(fin.outcome, Outcome::Invalid, "{:?}", fin.error);
        assert!(fin.error.unwrap_or_default().contains("at most 8"));
        assert_eq!(requests(&run), 0);
    }

    #[test]
    fn config_lowers_limits() {
        let mut f = Fixture::new();
        let (_, root) = image_dir(&f);
        Arc::get_mut(&mut f.core).unwrap().cfg.sight = Some(crate::util::SightConfig {
            max_bytes: None,
            max_per_step: Some(1),
        });
        let two = json!(["${steps.page.output}", "${steps.page.output}"]);
        let mut run = granted(&f, sight_ritual(&root, "mock/keyword", None, two));
        let fin = run.execute();
        assert_eq!(fin.outcome, Outcome::Invalid, "{:?}", fin.error);
        assert!(fin.error.unwrap_or_default().contains("at most 1"));
        assert_eq!(requests(&run), 0);
        drop(run);

        Arc::get_mut(&mut f.core).unwrap().cfg.sight = Some(crate::util::SightConfig {
            max_bytes: Some(10),
            max_per_step: None,
        });
        let mut run = granted(&f, sight_ritual(&root, "mock/keyword", None, json!(["${steps.page.output}"])));
        let fin = run.execute();
        // The handle already records more bytes than the lowered limit.
        assert_eq!(fin.outcome, Outcome::Invalid, "{:?}", fin.error);
        assert!(fin.error.unwrap_or_default().contains("10-byte limit"));
        assert_eq!(requests(&run), 0);
    }

    #[test]
    fn oversize_handle_is_invalid_without_reading() {
        let mut f = Fixture::new();
        let (_, root) = image_dir(&f);
        Arc::get_mut(&mut f.core).unwrap().cfg.sight = Some(crate::util::SightConfig {
            max_bytes: Some(10),
            max_per_step: None,
        });
        let def = sight_ritual(&root, "mock/keyword", Some(json!([])), json!(["${inputs.h}"]));
        let mut run = granted(&f, def);
        // No such file: reading it would report a stale image instead.
        let h = handle(&root, "missing.png", PNG_1X1);
        run.selected.lock().unwrap().insert(issue_key(&h).unwrap());
        run.inputs = json!({ "h": h });
        let fin = run.execute();
        assert_eq!(fin.outcome, Outcome::Invalid, "{:?}", fin.error);
        let err = fin.error.unwrap_or_default();
        assert!(err.contains("10-byte limit") && !err.contains("stale"), "{err}");
        assert_eq!(requests(&run), 0);
    }

    #[test]
    fn grown_image_is_stale_not_exhausted() {
        let mut f = Fixture::new();
        let (_, root) = image_dir(&f);
        Arc::get_mut(&mut f.core).unwrap().cfg.sight = Some(crate::util::SightConfig {
            max_bytes: Some(100),
            max_per_step: None,
        });
        let before = json!([
            {"id":"page","operation":"sight.read_image","arguments":{"root":&root,"path":"a.png"}},
            {"id":"swap","operation":"file.write_text","arguments":{"root":&root,"path":"a.png","text":"x".repeat(200)}}
        ]);
        let def = sight_ritual(&root, "mock/keyword", Some(before), json!(["${steps.page.output}"]));
        let mut run = granted(&f, def);
        let fin = run.execute();
        assert_eq!(fin.outcome, Outcome::Failed, "{:?}", fin.error);
        assert!(fin.error.unwrap_or_default().contains("stale image"));
        assert_eq!(requests(&run), 0);
    }

    #[test]
    fn keep_going_batch_continues_past_a_stale_image() {
        let mut f = Fixture::new();
        let (_, root) = image_dir(&f);
        Arc::get_mut(&mut f.core).unwrap().cfg.sight = Some(crate::util::SightConfig {
            max_bytes: Some(1000),
            max_per_step: None,
        });
        // Each item reads its file, then a.png grows past the limit: the
        // a.png item goes stale (not exhausted), the b.jpg item is still sent.
        let def = definition(json!({
            "ritual":"sight-batch","model":"mock/keyword",
            "inputs":{"files":{"type":"list"}},
            "requires":[
                {"reagent":"sight","action":"read_image","on":{"root":&root}},
                {"reagent":"file","action":"write_text","on":{"root":&root}}
            ],
            "steps":[{"id":"batch","each":"f in inputs.files","on_failure":"continue","steps":[
                {"id":"page","operation":"sight.read_image","arguments":{"root":&root,"path":"${f}"}},
                {"id":"swap","operation":"file.write_text","arguments":{"root":&root,"path":"a.png","text":"x".repeat(2000)}},
                {"id":"look","model":{"prompt":"what is this","images":["${steps.page.output}"]}}
            ]}],
            "return":{"batch":"${steps.batch.output}"},
        }));
        let mut run = granted(&f, def);
        run.inputs = json!({"files":["a.png","b.jpg"]});
        let fin = run.execute();
        assert_eq!(requests(&run), 1, "{:?} {}", fin.error, fin.result);
        assert_eq!(f.model_events().len(), 1);
        let items = &fin.result["batch"];
        assert_eq!(items[0]["status"], "failed", "{}", fin.result);
        assert!(items[0]["error"].as_str().unwrap_or_default().contains("stale image"), "{}", fin.result);
        assert_eq!(items[1]["status"], "returned", "{}", fin.result);
        assert_eq!(f.model_events()[0]["payload"]["images"], json!([crate::util::sha256_hex(JPEG_1X1)]));
    }

    #[test]
    fn oversize_image_in_each_continue_is_invalid_and_batch_goes_on() {
        let mut f = Fixture::new();
        let (dir, root) = image_dir(&f);
        std::fs::write(dir.join("big.png"), vec![0u8; 2000]).unwrap();
        Arc::get_mut(&mut f.core).unwrap().cfg.sight = Some(crate::util::SightConfig {
            max_bytes: Some(1000),
            max_per_step: None,
        });
        let def = definition(json!({
            "ritual":"sight-batch","model":"mock/keyword",
            "inputs":{"files":{"type":"list"}},
            "requires":[{"reagent":"sight","action":"read_image","on":{"root":&root}}],
            "steps":[{"id":"batch","each":"f in inputs.files","on_failure":"continue","steps":[
                {"id":"page","operation":"sight.read_image","arguments":{"root":&root,"path":"${f}"}},
                {"id":"look","model":{"prompt":"what is this","images":["${steps.page.output}"]}}
            ]}],
            "return":{"batch":"${steps.batch.output}"},
        }));
        let mut run = granted(&f, def);
        run.inputs = json!({"files":["big.png","b.jpg"]});
        let fin = run.execute();
        assert_eq!(fin.outcome, Outcome::Returned, "{:?} {}", fin.error, fin.result);
        let items = &fin.result["batch"];
        assert_eq!(items[0]["status"], "invalid", "{}", fin.result);
        assert!(items[0]["error"].as_str().unwrap_or_default().contains("1000-byte limit"), "{}", fin.result);
        assert_eq!(items[1]["status"], "returned", "{}", fin.result);
        assert_eq!(requests(&run), 1);
    }

    #[test]
    fn mock_drill_with_images_needs_no_backend() {
        let mut f = Fixture::new();
        let (_, root) = image_dir(&f);
        // Nothing listens here: any vision probe or chat would fail the run.
        Arc::get_mut(&mut f.core).unwrap().cfg.ollama_url = Some("http://127.0.0.1:9".into());
        let def = sight_ritual(&root, "ollama/llava", None, json!(["${steps.page.output}"]));
        let mut run = granted(&f, def);
        let answers = BTreeMap::from([("look".to_string(), vec![json!("a page")])]);
        run.io = Arc::new(crate::io::Gated::simulate(Arc::new(crate::io::Scripted::new(
            answers,
            Arc::new(crate::io::Live),
        ))));
        let fin = run.execute();
        assert_eq!(fin.outcome, Outcome::Returned, "{:?}", fin.error);
        assert_eq!(fin.result["seen"], "a page");
    }

    #[test]
    fn step_without_images_unchanged() {
        let f = Fixture::new();
        let mut run = f.run(simple_model(None), None);
        assert_eq!(run.execute().outcome, Outcome::Returned);
        let ev = &f.model_events()[0];
        assert_eq!(
            ev["payload"],
            json!({"backend":"mock","model":"keyword","system":"","user":"hello","format":null,"options":{}})
        );
        assert_eq!(ev["manifest"], json!([{"part":"task","chars":5}]));
    }

    #[test]
    fn decimal_input_integer_value_compares_in_if() {
        let f = Fixture::new();
        let def = ritual::parse_file(
            r#"
ritual: decimal-if
inputs:
  o:
    type: object
    schema:
      type: object
      required: [score]
      additionalProperties: false
      properties:
        score: {type: number}
reagents:
  data: {select: [select]}
steps:
  - if: inputs.o.score > 0.5
    then:
      - id: hit
        operation: data.select
        arguments: {condition: true, then: "ran", else: "no"}
return:
  hit: "${steps.hit.output}"
"#,
        )
        .unwrap();
        ritual::validate(&def, &|_, _| None, &crate::reagent::tool, 3).unwrap();
        let mut run = f.run(def, None);
        run.inputs = json!({"o": {"score": 1}});
        let fin = run.execute();
        assert_eq!(fin.outcome, Outcome::Returned, "{:?}", fin.error);
        assert_eq!(fin.result["hit"], "ran");
    }

    #[test]
    fn abstain_if_compares_integer_output_against_float() {
        let f = Fixture::new();
        let def = ritual::parse_file(
            r#"
ritual: decimal-abstain
model: mock/keyword
steps:
  - id: score
    model:
      prompt: "score it"
      schema:
        type: object
        required: [score]
        additionalProperties: false
        properties:
          score: {type: number}
      abstain_if: output.score < 0.5
return:
  score: "${steps.score.output.score}"
"#,
        )
        .unwrap();
        ritual::validate(&def, &|_, _| None, &crate::reagent::tool, 3).unwrap();

        let mut run = f.run(def.clone(), None);
        let answers = BTreeMap::from([("score".to_string(), vec![json!({"score": 1})])]);
        run.io = Arc::new(crate::io::Scripted::new(answers, Arc::new(crate::io::Live)));
        let fin = run.execute();
        assert_eq!(fin.outcome, Outcome::Returned, "{:?}", fin.error);
        assert_eq!(fin.result["score"], 1);

        let mut low = f.run(def, None);
        let low_answers = BTreeMap::from([("score".to_string(), vec![json!({"score": 0})])]);
        low.io = Arc::new(crate::io::Scripted::new(
            low_answers,
            Arc::new(crate::io::Live),
        ));
        let fin_low = low.execute();
        assert_eq!(fin_low.outcome, Outcome::Abstained, "{:?}", fin_low.error);
    }

    #[test]
    fn skipped_step_output_path_stays_null_while_non_skipped_null_errors() {
        let f = Fixture::new();
        // Skipped step: descending into its output stays null so conditions work.
        let skipped_def = ritual::parse_file(
            r#"
ritual: skipped-null-ok
reagents:
  data: {select: [select]}
steps:
  - if: false
    then:
      - id: skipped_s
        operation: data.select
        arguments: {condition: true, then: {folder: "A"}, else: {folder: "B"}}
  - if: steps.skipped_s.output.folder == null
    then:
      - id: ok
        operation: data.select
        arguments: {condition: true, then: "yes", else: "no"}
return:
  ok: "${steps.ok.output}"
"#,
        )
        .unwrap();
        ritual::validate(&skipped_def, &|_, _| None, &crate::reagent::tool, 3).unwrap();
        let fin = f.run(skipped_def, None).execute();
        assert_eq!(fin.outcome, Outcome::Returned, "{:?}", fin.error);
        assert_eq!(fin.result["ok"], "yes");

        // Non-skipped step whose output is null: descending into it is an error.
        let ran_null_def = ritual::parse_file(
            r#"
ritual: ran-null-err
reagents:
  data: {select: [get, select]}
steps:
  - id: ran_null
    operation: data.get
    arguments: {value: {}, path: /missing, default: null}
  - if: steps.ran_null.output.folder == null
    then:
      - id: ok
        operation: data.select
        arguments: {condition: true, then: "yes", else: "no"}
return:
  ok: "${steps.ok.output}"
"#,
        )
        .unwrap();
        let fin_err = f.run(ran_null_def, None).execute();
        assert_eq!(fin_err.outcome, Outcome::Failed, "{:?}", fin_err.error);
        let msg = fin_err.error.unwrap_or_default();
        assert!(msg.contains("steps.ran_null.output.folder"), "{msg}");
        assert!(msg.contains("null"), "{msg}");
    }

    #[test]
    fn mixed_template_with_runtime_null_is_refused() {
        let f = Fixture::new();
        let def = ritual::parse_file(
            r#"
ritual: mixed-null-err
model: mock/keyword
reagents:
  data: {select: [get]}
steps:
  - id: t
    operation: data.get
    arguments: {value: {}, path: /missing, default: null}
  - id: ask
    model:
      prompt: "score ${steps.t.output}"
return:
  ans: "${steps.ask.output}"
"#,
        )
        .unwrap();
        let fin = f.run(def, None).execute();
        assert_eq!(fin.outcome, Outcome::Failed, "{:?}", fin.error);
        let msg = fin.error.unwrap_or_default();
        assert!(msg.contains("${steps.t.output}"), "{msg}");
        assert!(msg.contains("is null"), "{msg}");
        assert!(msg.contains("data.get"), "{msg}");
    }

    #[test]
    fn failed_then_retried_recording_replays_with_same_attempt_count() {
        let f = Fixture::new();
        let def = ritual::parse_file(
            r#"
ritual: retry-rec
model: mock/keyword
mana: {requests: 4, time: 10s}
steps:
  - id: ask
    retry: 2
    model: {prompt: "hello"}
return:
  ans: "${steps.ask.output}"
"#,
        )
        .unwrap();
        let path = f.root.join("retry.json");
        let answers = BTreeMap::from([(
            "ask".to_string(),
            vec![json!({"error": "temporary failure"}), json!("final answer")],
        )]);
        let scripted = Arc::new(crate::io::Scripted::new(answers, Arc::new(crate::io::Live)));
        let rec = Arc::new(crate::io::Recording::new(scripted, path.clone()).unwrap());
        let mut r1 = f.run(def.clone(), None);
        r1.io = rec;
        let fin1 = r1.execute();
        assert_eq!(fin1.outcome, Outcome::Returned, "{:?}", fin1.error);
        assert_eq!(fin1.result["ans"], "final answer");
        assert_eq!(requests(&r1), 2);

        let replay = Arc::new(crate::io::Replay::load(&path).unwrap());
        let mut r2 = f.run(def, None);
        r2.io = replay;
        let fin2 = r2.execute();
        assert_eq!(fin2.outcome, Outcome::Returned, "{:?}", fin2.error);
        assert_eq!(fin2.result["ans"], "final answer");
        assert_eq!(requests(&r2), 2);
    }

    #[test]
    fn parallel_each_identical_prompts_replays_each_items_own_answer() {
        struct PerSiteIo;
        impl crate::io::Io for PerSiteIo {
            fn offline(&self) -> bool {
                true
            }
            fn chat(
                &self,
                _base_url: &str,
                model: &str,
                step: &str,
                _req: crate::backend::ChatReq,
            ) -> Result<crate::backend::ChatResp, String> {
                let mut resp = crate::backend::ChatResp::basic(
                    format!("ans:{step}"),
                    json!({"model": model, "step": step}),
                    "exact",
                );
                resp.prompt_tokens = 1;
                resp.output_tokens = 1;
                Ok(resp)
            }
            fn call(
                &self,
                root: Option<&str>,
                operation: &str,
                args: &Value,
                auth: &crate::reagent::Authority,
            ) -> Result<Value, crate::reagent::Fail> {
                crate::io::Live.call(root, operation, args, auth)
            }
        }

        let f = Fixture::new();
        let def = ritual::parse_file(
            r#"
ritual: par-replay
model: mock/keyword
mana: {requests: 8, items: 16, time: 10s}
steps:
  - id: batch
    each: "x in [0, 1, 2, 3]"
    parallel: 4
    steps:
      - id: ask
        model: {prompt: "identical prompt"}
return:
  batch: "${steps.batch.output}"
"#,
        )
        .unwrap();
        let path = f.root.join("par.json");
        let rec = Arc::new(crate::io::Recording::new(Arc::new(PerSiteIo), path.clone()).unwrap());
        let mut r1 = f.run(def.clone(), None);
        r1.io = rec;
        let fin1 = r1.execute();
        assert_eq!(fin1.outcome, Outcome::Returned, "{:?}", fin1.error);

        // Replay multiple times to verify parallel scheduling never swaps items.
        for _ in 0..3 {
            let replay = Arc::new(crate::io::Replay::load(&path).unwrap());
            let mut r2 = f.run(def.clone(), None);
            r2.io = replay;
            let fin2 = r2.execute();
            assert_eq!(fin2.outcome, Outcome::Returned, "{:?}", fin2.error);
            let items = fin2.result["batch"].as_array().unwrap();
            assert_eq!(items.len(), 4);
            for (i, item) in items.iter().enumerate() {
                assert_eq!(
                    item["outputs"]["ask"],
                    format!("ans:batch[{i}]/ask"),
                    "item {i} got wrong replayed answer: {items:?}"
                );
            }
        }
    }

    // ---------------------------------------------- pure steps spend no mana

    fn spent(run: &Run) -> (u64, u64, u64) {
        let m = &run.meters[0];
        (
            m.tool_calls.load(Ordering::SeqCst),
            m.items.load(Ordering::SeqCst),
            m.requests.load(Ordering::SeqCst),
        )
    }

    #[test]
    fn pure_steps_spend_no_tool_calls_or_items_anywhere() {
        let f = Fixture::new();
        let child = definition(json!({
            "ritual": "pure-child", "mana": {"requests": 0},
            "steps": [{"id": "c", "operation": "data.trim", "arguments": {"text": " c "}},
                      {"id": "cl", "each": "z in [1, 2]",
                       "steps": [{"id": "cz", "operation": "data.arithmetic", "arguments": {"left": "${z}", "right": 1, "operator": "add"}}]}],
            "finally": [{"id": "cf", "operation": "data.trim", "arguments": {"text": " f "}}],
            "return": {"c": "${steps.c.output}"},
        }));
        f.save(&child);
        // Every ceiling at zero: any spend at all would exhaust the run.
        let def = definition(json!({
            "ritual": "all-pure",
            "mana": {"requests": 0, "tool_calls": 0, "items": 0, "time": "30s"},
            "steps": [
                {"id": "t", "operation": "data.trim", "arguments": {"text": " a "}},
                {"id": "dec", "operation": "data.decode_result", "arguments": {"text": "no result here"}},
                {"id": "doubled", "operation": "data.map", "arguments": {"values": [1, 2, 3],
                    "operation": "data.arithmetic", "arguments": {"left": "${item}", "right": 2, "operator": "multiply"}}},
                {"id": "big", "operation": "data.filter", "arguments": {"values": [1, 5, 9], "predicate": "item > 2"}},
                {"id": "sum", "operation": "data.fold", "arguments": {"values": [1, 2, 3], "initial": 0,
                    "operation": "data.arithmetic", "arguments": {"left": "${acc}", "right": "${item}", "operator": "add"}}},
                {"id": "gate", "if": "true",
                 "then": [{"id": "inside_if", "operation": "data.trim", "arguments": {"text": " b "}}]},
                {"id": "parsed", "operation": "data.parse_json", "arguments": {"text": "not json"}, "retry": 2,
                 "fallback": [{"id": "fb", "operation": "data.arithmetic", "arguments": {"left": 40, "right": 2, "operator": "add"}}]},
                {"id": "outer", "each": "x in [1, 2, 3]", "parallel": 2,
                 "steps": [
                    {"id": "xs", "operation": "data.arithmetic", "arguments": {"left": "${x}", "right": 1, "operator": "add"}},
                    {"id": "kid", "ritual": "pure-child", "version": 1},
                    {"id": "inner", "each": "y in [1, 2]",
                     "steps": [{"id": "ys", "operation": "data.trim", "arguments": {"text": " y "}}]}]}
            ],
            "finally": [{"id": "fin", "operation": "data.trim", "arguments": {"text": " z "}}],
            "return": {"doubled": "${steps.doubled.output}", "sum": "${steps.sum.output}", "fb": "${steps.parsed.output}"},
        }));
        let mut run = f.run(def, None);
        let fin = run.execute();
        assert_eq!(fin.outcome, Outcome::Returned, "{:?}", fin.error);
        assert_eq!(fin.result["doubled"], json!([2, 4, 6]));
        assert_eq!(fin.result["sum"], json!(6));
        assert_eq!(fin.result["fb"], json!(42));
        assert_eq!(spent(&run), (0, 0, 0));
    }

    #[test]
    fn work_that_is_not_pure_still_spends_wherever_it_hides() {
        let f = Fixture::new();
        // lot.draw draws entropy: not pure, even under an `if` in a loop.
        let def = definition(json!({
            "ritual": "hidden-draw", "mana": {"requests": 0, "tool_calls": 10, "items": 10, "time": "30s"},
            "steps": [{"id": "loop", "each": "x in [1, 2]", "steps": [
                {"id": "gate", "if": "true", "then": [
                    {"id": "pick", "operation": "lot.draw", "arguments": {"from": [1, 2], "count": 1}}]}]}],
        }));
        let mut run = f.run(def, None);
        run.execute();
        let (tools, items, _) = spent(&run);
        assert_eq!((tools, items), (2, 2), "each draw and each iteration spends");

        // A collection whose inner operation is not data.* is refused, not free.
        let def = definition(json!({
            "ritual": "map-draw", "mana": {"requests": 0, "tool_calls": 10, "time": "30s"},
            "steps": [{"id": "m", "operation": "data.map", "arguments": {"values": [1],
                "operation": "lot.draw", "arguments": {"from": [1, 2], "count": 1}}}],
        }));
        let mut run = f.run(def, None);
        let fin = run.execute();
        assert_eq!(fin.outcome, Outcome::Invalid, "{:?}", fin.error);
        let error = fin.error.unwrap_or_default();
        assert!(error.contains("only data operations"), "{error}");
    }

    #[test]
    fn a_pure_loop_around_a_child_that_is_not_pure_charges_every_ancestor() {
        let f = Fixture::new();
        let child = definition(json!({
            "ritual": "drawing-child", "model": "mock/keyword",
            "steps": [{"id": "pure_part", "operation": "data.trim", "arguments": {"text": " c "}},
                      {"id": "ask", "model": {"prompt": "your receipt"}},
                      {"id": "pick", "operation": "lot.draw", "arguments": {"from": [1, 2], "count": 1}}],
        }));
        f.save(&child);
        let def = definition(json!({
            "ritual": "pure-looking", "mana": {"requests": 10, "tool_calls": 10, "items": 10, "time": "30s"},
            "steps": [{"id": "loop", "each": "x in [1, 2, 3]", "steps": [
                {"id": "t", "operation": "data.trim", "arguments": {"text": " a "}},
                {"id": "kid", "ritual": "drawing-child", "version": 1}]}],
        }));
        let mut run = f.run(def, None);
        // An ancestor above the root, as a caller's meter would be.
        let ancestor = Arc::new(Meter::new(&ritual::Mana { tool_calls: Some(2), ..Default::default() }));
        run.meters.push(ancestor.clone());
        let fin = run.execute();
        assert_eq!(fin.outcome, Outcome::Exhausted, "{:?}", fin.error);
        assert_eq!(ancestor.tool_calls.load(Ordering::SeqCst), 2);
        let (tools, items, requests) = spent(&run);
        assert_eq!(tools, 2, "the child's draws reach the parent's meter");
        assert_eq!(items, 3, "the body calls a child that is not pure, so iterations spend");
        assert_eq!(requests, 3);
    }

    #[test]
    fn pure_loops_are_bounded_by_the_data_limit_when_nothing_else_is_set() {
        let f = Fixture::new();
        let list: Vec<u64> = (0..10_000).collect();
        let each = |var: &str| format!("{var} in {}", serde_json::to_string(&list).unwrap());
        let def = definition(json!({
            "ritual": "pure-forever", "mana": {"requests": 0},
            "steps": [{"id": "outer", "each": each("x"), "steps": [
                {"id": "inner", "each": each("y"), "steps": [
                    {"id": "add", "operation": "data.arithmetic", "arguments": {"left": "${x}", "right": "${y}", "operator": "add"}}]}]}],
        }));
        let started = Instant::now();
        let mut run = f.run(def, None);
        let fin = run.execute();
        assert_eq!(fin.outcome, Outcome::Invalid, "{:?}", fin.error);
        let error = fin.error.unwrap_or_default();
        assert!(error.contains("limits.data_bytes") && error.contains("pure body"), "{error}");
        assert!(started.elapsed() < Duration::from_secs(120));
        assert_eq!(spent(&run), (0, 0, 0));
    }

    #[test]
    fn pure_loops_stop_at_the_time_limit() {
        // A data limit far enough away that time is what ends it.
        let f = Fixture::with_config("limits:\n  data_bytes: 16777216\n");
        let list: Vec<u64> = (0..10_000).collect();
        let each = |var: &str| format!("{var} in {}", serde_json::to_string(&list).unwrap());
        let def = definition(json!({
            "ritual": "pure-timed", "mana": {"requests": 0, "time": "200ms"},
            "steps": [{"id": "outer", "each": each("x"), "keep": [], "steps": [
                {"id": "inner", "each": each("y"), "keep": [], "steps": [
                    {"id": "add", "operation": "data.arithmetic", "arguments": {"left": "${x}", "right": "${y}", "operator": "add"}}]}]}],
        }));
        let mut run = f.run(def, None);
        let fin = run.execute();
        assert_eq!(fin.outcome, Outcome::Exhausted, "{:?}", fin.error);
        assert!(fin.error.unwrap_or_default().contains("time limit"));
    }

    #[test]
    fn an_exhausted_run_names_what_spent_its_budget() {
        let f = Fixture::new();
        let draw = |id: &str| json!({"id": id, "operation": "lot.draw", "arguments": {"from": [1, 2], "count": 1}});
        let def = definition(json!({
            "ritual": "spenders", "mana": {"requests": 0, "tool_calls": 3, "time": "30s"},
            "steps": [draw("meta"),
                      {"id": "free", "operation": "data.trim", "arguments": {"text": " a "}},
                      {"id": "checks", "each": "p in [1, 2, 3]", "steps": [draw("on_disk")]}],
        }));
        let mut run = f.run(def, None);
        let fin = run.execute();
        assert_eq!(fin.outcome, Outcome::Exhausted, "{:?}", fin.error);
        let error = fin.error.unwrap_or_default();
        assert!(
            error.contains("tool call limit reached (3); most spent by checks/on_disk (2), meta (1)"),
            "{error}"
        );

        let def = definition(json!({
            "ritual": "askers", "model": "mock/keyword", "mana": {"requests": 2},
            "steps": [{"id": "loop", "each": "x in [1, 2, 3]", "steps": [{"id": "ask", "model": {"prompt": "hi"}}]}],
        }));
        let mut run = f.run(def, None);
        let fin = run.execute();
        assert_eq!(fin.outcome, Outcome::Exhausted);
        assert!(fin.error.unwrap_or_default().contains("request limit of 2 reached; most spent by loop/ask (2)"));
    }

    #[test]
    fn spender_sites_drop_loop_indices_only() {
        assert_eq!(super::spender_site("checks[12]/on_disk"), "checks/on_disk");
        assert_eq!(super::spender_site("a[0]/b[3]/c"), "a/b/c");
        assert_eq!(super::spender_site("call>#2:x[y]"), "call>#2:x[y]");
    }

    #[test]
    fn a_wasm_tool_is_free_only_in_a_sealed_sandbox() {
        let sha = "0".repeat(64);
        let f = Fixture::with_config(&format!(
            "wasm_reagents:
  sealed:
    module: /nonexistent.wasm
    sha256: '{sha}'
    tools:
      calc: {{effect: pure}}
  dirs:
    module: /nonexistent.wasm
    sha256: '{sha}'
    preopen_dirs: [ROOT/work]
    tools:
      calc: {{effect: pure}}
  runner:
    module: /nonexistent.wasm
    sha256: '{sha}'
    runtime: /usr/local/bin/my-runner
    tools:
      calc: {{effect: pure}}
costs:
  dirs.calc: \"$1\"
"
        ));
        let cfg = &f.core.cfg;
        assert!(super::op_is_pure(cfg, "sealed.calc"));
        assert!(super::op_is_pure(cfg, "data.trim"));
        for op in ["dirs.calc", "runner.calc"] {
            assert!(!super::op_is_pure(cfg, op), "{op} reaches the host");
            let (reagent, tool) = op.split_once('.').unwrap();
            let meta = crate::reagent::tool_meta(Some(cfg), reagent, tool).unwrap();
            assert_eq!(meta.effect, "write", "{op}: an unsealed `pure` fails closed");
        }
        // Not pure, so its declared price applies.
        let def = definition(json!({"ritual": "priced-dirs", "mana": {"requests": 0, "cost": "$0.50"},
            "steps": [{"id": "c", "operation": "dirs.calc", "arguments": {}}]}));
        let run = f.run(def, None);
        let refused = run.charge_price("c", "dirs.calc", &json!({})).unwrap_err();
        assert!(matches!(refused, Fail::Exhausted(_)), "{refused:?}");
    }

    #[test]
    fn bb_r19_0006_taint_checks_fail_closed_and_hold_preserves_parent_outputs() {
        let scope = Scope {
            inputs: json!({}),
            frames: vec![Frame::default()],
            input_tainted: HashSet::new(),
            caller_abstained: false,
            input_abstain: HashSet::new(),
            input_partial_failure: HashSet::new(),
            input_secret: HashSet::new(),
            withheld_read: WithheldRead::default(),
            data_bytes: 1024 * 1024,
        };

        // 1. Malformed template syntax must fail CLOSED (true) for all three IFC checks.
        let malformed = json!("${steps.model_out.output");
        assert!(scope.value_is_model_tainted(&malformed));
        assert!(scope.value_is_abstain_marked(&malformed));
        assert!(scope.value_is_partial_failure(&malformed));

        // 2. Deeply nested JSON (>64 levels) must fail CLOSED without stack overflow.
        let mut deep = json!("safe");
        for _ in 0..80 {
            deep = json!([deep]);
        }
        assert!(scope.value_is_model_tainted(&deep));
        assert!(scope.value_is_abstain_marked(&deep));
        assert!(scope.value_is_partial_failure(&deep));

        // 3. Valid untainted template remains false.
        let clean = json!("hello ${inputs.name}");
        assert!(!scope.value_is_model_tainted(&clean));
        assert!(!scope.value_is_abstain_marked(&clean));
        assert!(!scope.value_is_partial_failure(&clean));

        // 4. Held write inside a nested `each` loop preserves enclosing parent-frame outputs.
        let f = Fixture::new();
        let root = f.root.join("work");
        std::fs::create_dir_all(&root).unwrap();
        let root_str = root.to_string_lossy().to_string();
        let def = definition(json!({
            "ritual": "nested-hold-parent-outputs",
            "reagents": {"file": {"select": ["write_text"]}, "data": {"select": ["trim"]}},
            "steps": [
                {"id": "outer_step", "operation": "data.trim", "arguments": {"text": " parent_val "}},
                {
                    "id": "loop",
                    "each": "x in [\"a\"]",
                    "steps": [
                        {
                            "id": "w",
                            "operation": "file.write_text",
                            "hold": true,
                            "arguments": {"root": root_str, "path": "out.txt", "text": "${x}"}
                        }
                    ]
                }
            ]
        }));
        let mut run = f.run(def, None);
        run.grants = Arc::new(vec![crate::reagent::need(
            "file",
            "write_text",
            &[("root", &root_str)],
            &[],
        )]);
        let fin = run.execute();
        assert_eq!(fin.outcome, Outcome::Returned, "{:?}", fin.error);
        let db = f.core.db.lock().unwrap();
        let because_raw: String = db
            .query_row("SELECT because FROM petitions LIMIT 1", [], |r| r.get(0))
            .unwrap();
        let because: Value = serde_json::from_str(&because_raw).unwrap();
        assert_eq!(
            because["outer_step"],
            json!("parent_val"),
            "held write in nested loop must preserve outer_step in because: {because}"
        );
    }

#[test]
fn malformed_meter_limits_refuse_work() {
    for (mana, field) in [
        (crate::ritual::Mana { time: Some("tomorrow".into()), ..Default::default() }, "time"),
        (crate::ritual::Mana { cost: Some("cheap".into()), ..Default::default() }, "cost"),
    ] {
        let meter = super::Meter::new(&mana);
        for error in [meter.check().unwrap_err(), meter.check_usage().unwrap_err()] {
            assert!(error.message().contains(field), "{error:?}");
        }
    }
}
