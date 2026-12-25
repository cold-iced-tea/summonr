    use super::*;
    use std::net::TcpStream;

    #[test]
    fn pact_tools_listed() {
        let names: Vec<String> = tools().as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap().to_string()).collect();
        for n in ["list_pacts", "describe_pact", "call_pact", "check_pact_call"] {
            assert!(names.contains(&n.to_string()), "{n}");
        }
        let call = tools().as_array().unwrap().iter().find(|t| t["name"] == "call_pact").unwrap().clone();
        assert!(call["description"].as_str().unwrap().contains("owner"), "{call}");
    }

    #[test]
    fn projected_tool_maps_object() {
        let entry = json!({"ritual": "check-quote", "description": "", "input_decls": {"delivery": {"type": "object"}}, "output_schema": {"type": "object", "required": ["ok"], "properties": {"ok": {"type": "boolean"}}}});
        let tool = projected_ritual_tool(&entry).unwrap();
        assert_eq!(tool["outputSchema"]["properties"]["result"]["required"], json!(["ok"]));
        assert_eq!(tool["outputSchema"]["required"], json!(["run_id", "ritual", "state"]));

        let local: std::net::SocketAddr = "127.0.0.1:7733".parse().unwrap();
        assert!(host_allowed("localhost", Some(local), None, &[]));
        assert!(host_allowed("lab.local:7733", Some(local), None, &["lab.local".into()]));
        assert!(!host_allowed("evil.example", Some(local), None, &["lab.local".into()]));
    }

    #[test]
    fn projected_tool_maps_object_input_schema() {
        let entry = json!({"ritual": "check-quote", "description": "", "input_decls": {"delivery": {"type": "object"}}});
        let tool = projected_ritual_tool(&entry).unwrap();
        assert_eq!(tool["inputSchema"]["properties"]["delivery"]["type"], "object");
    }

    fn paths() -> Paths {
        let root = std::env::temp_dir().join(crate::util::new_id("summonr-mcp"));
        Paths {
            runtime: root.join("run"),
            state: root.join("state"),
            config: root.join("config"),
        }
    }

    #[test]
    fn handshake_and_tool_listing_need_no_core() {
        let p = paths();
        let init = handle(&crate::link::factory(&p, None, None).unwrap(), &json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-03-26"}})).unwrap();
        assert_eq!(
            init["result"]["protocolVersion"], "2025-03-26",
            "a supported version is echoed"
        );
        let init = handle(&crate::link::factory(&p, None, None).unwrap(), &json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2099-01-01"}})).unwrap();
        assert_eq!(
            init["result"]["protocolVersion"], VERSIONS[0],
            "an unknown version falls back"
        );
        assert!(handle(
            &crate::link::factory(&p, None, None).unwrap(),
            &json!({"jsonrpc": "2.0", "method": "notifications/initialized"})
        )
        .is_none());
        let list = handle(
            &crate::link::factory(&p, None, None).unwrap(),
            &json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
        )
        .unwrap();
        let names: Vec<&str> = list["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert!(names.contains(&"run_ritual"));
        // Authority stays with the user: nothing here can grant, approve, or inscribe.
        for forbidden in ["grant", "permit", "approve", "inscribe", "allow"] {
            assert!(
                !names.iter().any(|n| n.contains(forbidden)),
                "{forbidden} must not be exposed"
            );
        }
        let unknown = handle(
            &crate::link::factory(&p, None, None).unwrap(),
            &json!({"jsonrpc": "2.0", "id": 3, "method": "resources/list"}),
        )
        .unwrap();
        assert_eq!(unknown["error"]["code"], -32601);
    }

    #[test]
    fn compact_results_surface_held_actions_and_remaining_work() {
        let d = json!({
            "petitions":[{"id":"p-1","status":"pending"}],
            "id": "s-1", "ritual": "r", "status": "ended", "outcome": "exhausted", "done": 1, "total": 3, "error": "mana exhausted",
            "result": {"partial": {"triage": {"counts": {"remaining": 2}, "items": [
                {"item": "m1", "status": "returned", "outputs": {"classify": {"folder": "Receipts"}},
                 "effects": [{"operation": "mail.move", "state": "held", "petition": "p-1"}]},
            ]}}},
        });
        let c = compact(&d);
        assert_eq!(c["state"], "exhausted");
        assert_eq!(c["result"], d["result"]);
        assert_eq!(
            c["result"]["partial"]["triage"]["items"][0]["effects"][0]["state"],
            "held"
        );
        assert!(c["next"].as_str().unwrap().contains("held for approval"));
        let running = compact(
            &json!({"id": "s-2", "ritual": "r", "status": "running", "done": 0, "total": 0}),
        );
        assert_eq!(running["state"], "running");
        assert!(running.get("result").is_none());
    }
    #[test]
    fn task_values_survive_without_reinterpretation_or_truncation() {
        let value = json!({"names":["a","b"],"nested":[{"x":1}],"text":"x".repeat(2000),"multiple":{"a":1,"b":2}});
        let d = json!({"id":"s","status":"ended","outcome":"returned","result":value});
        assert_eq!(compact(&d)["result"], value);
    }
    #[test]
    fn invalid_tools_and_inputs_do_not_start_a_core() {
        let p = paths();
        let l = crate::link::factory(&p, None, None).unwrap();
        assert!(call_tool(&l, "unknown", &json!({})).is_err());
        assert!(call_tool(&l, "run_ritual", &json!({"name":"x","wait_seconds":301})).is_err());
        assert!(call_tool(&l, "preview_ritual", &json!({"name":"/private/file"})).is_err());
        assert!(!p.state.exists());
    }
    #[test]
    fn task_claims_cannot_fabricate_pending_approval() {
        let d = json!({"id":"s","status":"ended","outcome":"returned","result":{"held":true},"petitions":[]});
        assert!(compact(&d).get("next").is_none());
        let d = json!({"id":"s","status":"ended","outcome":"returned","result":{},"effects":[{"state":"held"}],"petitions":[{"status":"applied"}]});
        assert!(compact(&d).get("next").is_none());
    }

    // ------------------------------------------------- concurrency (finding 2)

    struct Lines(std::sync::mpsc::Sender<String>, Vec<u8>);
    impl Write for Lines {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.1.extend_from_slice(buf);
            while let Some(n) = self.1.iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = self.1.drain(..=n).collect();
                let _ = self.0.send(String::from_utf8_lossy(&line).trim_end().to_string());
            }
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// A core serving an isolated home whose Ollama never answers, with a
    /// one-step ritual `stall` saved; plus a running `serve_lines`.
    fn stalled() -> (
        Paths,
        std::io::PipeWriter,
        std::sync::mpsc::Receiver<String>,
        Arc<crate::core::Core>,
    ) {
        let hang = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = hang.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let mut held = Vec::new();
            for s in hang.incoming().flatten() {
                held.push(s);
            }
        });
        let p = paths();
        std::fs::create_dir_all(&p.config).unwrap();
        std::fs::write(p.config.join("config.yaml"), format!("ollama_url: \"http://127.0.0.1:{port}\"\n")).unwrap();
        let core = crate::core::Core::open(p.clone()).unwrap();
        let _principal = crate::core::principal::PrincipalGuard::enter(crate::core::principal::PrincipalId::Owner);
        let ritual = p.config.join("stall.yaml");
        std::fs::write(&ritual, "ritual: stall\nmodel: ollama/x\nsteps:\n  - id: say\n    model: {prompt: hi}\nreturn: {said: \"${steps.say.output}\"}\n").unwrap();
        core.dispatch("inscribe", json!({"path": ritual.to_str().unwrap()})).unwrap();
        let serving = core.clone();
        std::thread::spawn(move || serving.serve());
        for _ in 0..200 {
            if std::os::unix::net::UnixStream::connect(p.socket()).is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let (reader, writer) = std::io::pipe().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let out: Shared = Arc::new(Mutex::new(Box::new(Lines(tx, Vec::new()))));
        let paths = p.clone();
        let link = crate::link::factory(&paths, None, None).unwrap();
        std::thread::spawn(move || serve_lines(&link, BufReader::new(reader), out));
        (p, writer, rx, core)
    }

    fn send(w: &mut std::io::PipeWriter, v: Value) {
        writeln!(w, "{v}").unwrap();
    }

    fn reply_for(rx: &std::sync::mpsc::Receiver<String>, id: i64, within: Duration) -> Option<Value> {
        let end = std::time::Instant::now() + within;
        while let Some(left) = end.checked_duration_since(std::time::Instant::now()) {
            let line = rx.recv_timeout(left).ok()?;
            let v: Value = serde_json::from_str(&line).expect("every stdout line is whole JSON");
            if v["id"] == id {
                return Some(v);
            }
        }
        None
    }

    #[test]
    fn stop_run_answers_while_run_ritual_waits() {
        let _principal = crate::core::principal::PrincipalGuard::enter(crate::core::principal::PrincipalId::Owner);
        let (p, mut w, rx, core) = stalled();
        send(&mut w, json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"run_ritual","arguments":{"name":"stall","inputs":{},"wait_seconds":30}}}));
        std::thread::sleep(Duration::from_millis(300));
        send(&mut w, json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"list_rituals","arguments":{}}}));
        assert!(reply_for(&rx, 3, Duration::from_secs(2)).is_some(), "list_rituals must answer while run_ritual waits");
        let running = core.dispatch("list", json!({})).unwrap();
        let id = running.as_array().unwrap().iter().find(|s| s["ritual"] == "stall").unwrap()["id"].as_str().unwrap().to_string();
        send(&mut w, json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"stop_run","arguments":{"run_id":id}}}));
        let stopped = reply_for(&rx, 4, Duration::from_secs(2)).expect("stop_run must answer while run_ritual waits");
        assert_eq!(stopped["result"]["structuredContent"]["stopping"], true, "{stopped}");
        core.stop.store(true, std::sync::atomic::Ordering::SeqCst);
        let _ = std::fs::remove_dir_all(p.state.parent().unwrap());
    }

    #[test]
    fn parse_error_reply_is_a_whole_line() {
        let _principal = crate::core::principal::PrincipalGuard::enter(crate::core::principal::PrincipalId::Owner);
        let (p, mut w, rx, core) = stalled();
        send(&mut w, json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"run_ritual","arguments":{"name":"stall","inputs":{},"wait_seconds":30}}}));
        std::thread::sleep(Duration::from_millis(200));
        writeln!(w, "{{bad json").unwrap();
        let line = rx.recv_timeout(Duration::from_secs(2)).expect("a parse error is answered at once");
        let v: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(v["error"]["code"], -32700, "{v}");
        core.stop.store(true, std::sync::atomic::Ordering::SeqCst);
        let _ = std::fs::remove_dir_all(p.state.parent().unwrap());
    }

    #[test]
    fn calls_beyond_the_limit_are_refused_as_busy() {
        let _principal = crate::core::principal::PrincipalGuard::enter(crate::core::principal::PrincipalId::Owner);
        let (p, mut w, rx, core) = stalled();
        for id in 0..MAX_CONCURRENT_CALLS as i64 {
            send(&mut w, json!({"jsonrpc":"2.0","id":100 + id,"method":"tools/call","params":{"name":"run_ritual","arguments":{"name":"stall","inputs":{},"wait_seconds":30}}}));
        }
        std::thread::sleep(Duration::from_millis(300));
        send(&mut w, json!({"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"list_rituals","arguments":{}}}));
        let busy = reply_for(&rx, 9, Duration::from_secs(2)).expect("an over-limit call is answered at once");
        assert!(busy["error"]["message"].as_str().unwrap().contains("busy"), "{busy}");
        core.stop.store(true, std::sync::atomic::Ordering::SeqCst);
        let _ = std::fs::remove_dir_all(p.state.parent().unwrap());
    }


    #[test]
    fn id_less_tool_call_is_ignored_and_never_blocks() {
        let _principal = crate::core::principal::PrincipalGuard::enter(crate::core::principal::PrincipalId::Owner);
        let (p, mut w, rx, core) = stalled();
        send(&mut w, json!({"jsonrpc":"2.0","method":"tools/call","params":{"name":"run_ritual","arguments":{"name":"stall","inputs":{},"wait_seconds":30}}}));
        send(&mut w, json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"list_rituals","arguments":{}}}));
        assert!(reply_for(&rx, 3, Duration::from_secs(2)).is_some(), "the reader must not be blocked");
        let runs = core.dispatch("list", json!({})).unwrap();
        assert!(runs.as_array().unwrap().is_empty(), "an unanswerable tool call must not start work: {runs}");
        core.stop.store(true, std::sync::atomic::Ordering::SeqCst);
        let _ = std::fs::remove_dir_all(p.state.parent().unwrap());
    }

    #[test]
    fn worker_panic_frees_its_slot_and_answers() {
        let (tx, rx) = std::sync::mpsc::channel();
        let out: Shared = Arc::new(Mutex::new(Box::new(Lines(tx, Vec::new()))));
        let in_flight = Arc::new(AtomicUsize::new(1));
        answer_call(&out, &in_flight, json!(7), || panic!("handler bug"));
        assert_eq!(in_flight.load(Ordering::SeqCst), 0);
        let v: Value = serde_json::from_str(&rx.recv_timeout(Duration::from_secs(1)).unwrap()).unwrap();
        assert_eq!(v["id"], 7);
        assert_eq!(v["error"]["code"], -32603, "{v}");
    }


    #[test]
    fn mcp_as_familiar_lists_only_allowed_rituals() {
        let _principal = crate::core::principal::PrincipalGuard::enter(crate::core::principal::PrincipalId::Owner);
        let (p, mut w, _rx, core) = stalled();
        drop(w.flush());
        // A second ritual the familiar is not allowed to see.
        let other = p.config.join("other.yaml");
        std::fs::write(&other, "ritual: other\nmodel: mock/keyword\nsteps:\n  - id: say\n    model: {prompt: hi}\n").unwrap();
        core.dispatch("inscribe", json!({"path": other.to_str().unwrap()})).unwrap();
        core.dispatch("familiar_new", json!({"name": "alpha"})).unwrap();
        core.dispatch("familiar_allow", json!({"name": "alpha", "rituals": ["stall"]})).unwrap();
        let link = crate::link::factory(&p, Some("alpha"), None).unwrap();
        let reply = handle(&link, &json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"list_rituals","arguments":{}}})).unwrap();
        let names: Vec<String> = reply["result"]["structuredContent"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["name"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(names, ["stall"], "{reply}");
        // And the owner-only path is closed: a familiar cannot see others' runs.
        let r = handle(&link, &json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"check_run","arguments":{"run_id":"s-nope"}}})).unwrap();
        assert_eq!(r["result"]["isError"], true, "{r}");
        // Projected per-ritual tools on `tools/list` also respect the familiar's allowlist.
        let listed_tools = handle(&link, &json!({"jsonrpc":"2.0","id":3,"method":"tools/list"})).unwrap();
        let tool_names: Vec<&str> = listed_tools["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();
        assert!(tool_names.contains(&"ritual_stall"), "{tool_names:?}");
        assert!(!tool_names.contains(&"ritual_other"), "{tool_names:?}");
        core.stop.store(true, std::sync::atomic::Ordering::SeqCst);
        let _ = std::fs::remove_dir_all(p.state.parent().unwrap());
    }

    #[test]
    fn per_ritual_tools_project_schema_omit_user_only_and_execute_directly() {
        let _principal = crate::core::principal::PrincipalGuard::enter(crate::core::principal::PrincipalId::Owner);
        let (p, mut w, _rx, core) = stalled();
        drop(w.flush());
        let sum = p.config.join("sum-test.yaml");
        std::fs::write(
            &sum,
            "ritual: sum-test\ndescription: Add two integers\ninputs:\n  a: {type: integer, min: 0}\n  b: {type: integer, default: 5}\n  hold: {type: boolean, default: true, user_only: true}\nreagents:\n  data: {select: [arithmetic]}\nmana: {requests: 0, tool_calls: 2}\nsteps:\n  - id: add\n    operation: data.arithmetic\n    arguments: {left: \"${inputs.a}\", right: \"${inputs.b}\", operator: add}\nreturn: {sum: \"${steps.add.output}\"}\n",
        )
        .unwrap();
        core.dispatch("inscribe", json!({"path": sum.to_str().unwrap()})).unwrap();
        let link = crate::link::factory(&p, None, None).unwrap();
        let listed = handle(&link, &json!({"jsonrpc":"2.0","id":1,"method":"tools/list"})).unwrap();
        let tool = listed["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == "ritual_sum-test")
            .expect("ritual_sum-test must be projected");
        assert_eq!(tool["inputSchema"]["properties"]["a"]["type"], "integer");
        assert_eq!(tool["inputSchema"]["properties"]["a"]["minimum"], 0.0);
        assert_eq!(tool["inputSchema"]["properties"]["b"]["default"], 5);
        assert!(
            tool["inputSchema"]["properties"].get("hold").is_none(),
            "user_only inputs must be omitted from projected MCP schema"
        );
        assert_eq!(tool["inputSchema"]["required"], json!(["a"]));

        let ran = handle(
            &link,
            &json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"ritual_sum-test","arguments":{"a":10}}}),
        )
        .unwrap();
        assert_eq!(ran["result"]["isError"], false, "{ran}");
        assert_eq!(ran["result"]["structuredContent"]["result"]["sum"], 15);
        core.stop.store(true, std::sync::atomic::Ordering::SeqCst);
        let _ = std::fs::remove_dir_all(p.state.parent().unwrap());
    }


    #[test]
    fn mcp_http_refuses_name_and_via() {
        assert!(transport_clauses(Some("http"), Some("codex"), None, None).is_err());
        assert!(transport_clauses(Some("http"), None, Some("lab"), None).is_err());
        assert!(transport_clauses(Some("http"), None, None, Some("/run/summonr-agents/agent.sock")).is_err());
        assert!(transport_clauses(None, None, Some("lab"), Some("/run/summonr-agents/agent.sock")).is_err());
        assert!(transport_clauses(None, None, Some("lab"), None).is_err(), "via needs a name");
        assert!(transport_clauses(None, Some("codex"), Some("lab"), None).is_ok());
        assert!(transport_clauses(Some("stdio"), Some("codex"), None, None).is_ok());
        assert!(transport_clauses(Some("stdio"), None, None, Some("/run/summonr-agents/agent.sock")).is_ok());
        assert!(transport_clauses(Some("http"), None, None, None).is_ok());
    }


    /// Records every core call a tool makes.
    struct Spy(Arc<Mutex<Vec<(String, Value)>>>);
    impl CoreLink for Spy {
        fn call(&mut self, method: &str, params: Value) -> Result<Value, RpcErr> {
            self.0.lock().unwrap().push((method.to_string(), params));
            Ok(json!({"summon": "s-1", "status": "ended", "warnings": [], "effects": [], "ritual": "r", "inputs": {}, "authority": {"missing": []}}))
        }
    }

    #[test]
    fn list_held_actions_preserves_binding_and_unbound_policy() {
        struct HeldActions;
        impl CoreLink for HeldActions {
            fn call(&mut self, method: &str, params: Value) -> Result<Value, RpcErr> {
                assert_eq!(method, "petitions");
                assert_eq!(params, json!({"status":"pending"}));
                Ok(json!([
                    {"id":"p-bound","operation":"git.push","digest":"reviewed-sha","unbound":false,"requires_unbound":false},
                    {"id":"p-explicit","operation":"cmd.write","digest":null,"unbound":true,"requires_unbound":false},
                    {"id":"p-legacy","operation":"cmd.write","digest":null,"unbound":true,"requires_unbound":true}
                ]))
            }
        }
        let link: LinkFactory = Arc::new(|| Ok(Box::new(HeldActions)));
        let request = json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
            "params":{"name":"list_held_actions","arguments":{}}});
        let response = handle(&link, &request).unwrap();
        let held = &response["result"]["structuredContent"]["held"];
        assert_eq!(held[0]["digest"], "reviewed-sha", "{response}");
        assert_eq!(held[0]["unbound"], false);
        assert_eq!(held[1]["unbound"], true);
        assert_eq!(held[1]["requires_unbound"], false);
        assert_eq!(held[2]["digest"], Value::Null);
        assert_eq!(held[2]["requires_unbound"], true);
    }

    #[test]
    fn attune_provider_routes_only_owner_or_signed_sessions() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let spy = seen.clone();
        let link: LinkFactory = Arc::new(move || Ok(Box::new(Spy(spy.clone()))));
        let req = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": "attune_provider", "arguments": {"model": "ollama/m"}}});
        let remote = handle_mcp(&link, &req, true).unwrap();
        assert_eq!(remote["result"]["isError"], true);
        assert_eq!(remote["result"]["structuredContent"]["error"], "not_authorized");
        assert!(seen.lock().unwrap().is_empty());
        let owner = handle(&link, &req).unwrap();
        assert_eq!(owner["result"]["isError"], false);
        assert_eq!(seen.lock().unwrap().as_slice(), [
            ("attune.probe".to_string(), json!({"model": "ollama/m"})),
        ]);
    }

    #[test]
    fn tools_do_not_send_the_agents_directory() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let s2 = seen.clone();
        let link: LinkFactory = Arc::new(move || Ok(Box::new(Spy(s2.clone())) as Box<dyn CoreLink>));
        for (tool, args) in [("run_ritual", json!({"name": "r"})), ("preview_ritual", json!({"name": "r"}))] {
            let _ = call_tool(&link, tool, &args);
        }
        for (method, params) in seen.lock().unwrap().iter() {
            assert!(params.get("cwd").is_none(), "{method} sent cwd: {params}");
        }
        assert!(seen.lock().unwrap().iter().any(|(m, _)| m == "invoke"));
    }

    #[test]
    fn mcp_enforces_expected_hash_limits_and_exposes_return_types_and_record() {
        let _principal = crate::core::principal::PrincipalGuard::enter(crate::core::principal::PrincipalId::Owner);
        let (p, mut w, _rx, core) = stalled();
        drop(w.flush());
        let r_file = p.config.join("classify-conformance.yaml");
        std::fs::write(
            &r_file,
            "ritual: classify-conformance\ndescription: Conformance ritual\nmodel: mock/keyword\ninputs:\n  text: {type: string}\nmana: {requests: 1, tokens: 500, time: 10s}\nsteps:\n  - id: c\n    model:\n      instructions: Classify\n      prompt: \"${inputs.text}\"\n      schema:\n        type: object\n        required: [folder]\n        properties:\n          folder: {type: string, enum: [Receipts, Action]}\nreturn:\n  folder: \"${steps.c.output.folder}\"\n  note: ok\n",
        )
        .unwrap();
        let ins = core.dispatch("inscribe", json!({"path": r_file.to_str().unwrap()})).unwrap();
        let actual_hash = ins["hash"].as_str().unwrap().to_string();
        let link = crate::link::factory(&p, None, None).unwrap();

        // 1. describe_ritual exposes inferred return_types even without explicit output_schema
        let desc = handle(
            &link,
            &json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"describe_ritual","arguments":{"name":"classify-conformance"}}}),
        )
        .unwrap();
        assert_eq!(desc["result"]["isError"], false, "{desc}");
        assert_eq!(
            desc["result"]["structuredContent"]["return_types"],
            json!({"folder": "string", "note": "string"})
        );
        let preview = call_tool(&link, "preview_ritual", &json!({
            "name": "classify-conformance", "inputs": {"text": "receipt"},
        })).unwrap();
        assert_eq!(preview["mana"]["requests"], 1);
        assert_eq!(preview["generation_caps"], json!([{
            "step": "c", "model": "mock/keyword",
            "generation_cap": 500, "generation_cap_source": "mana",
        }]));
        assert_eq!(preview["attunement"], json!([{
            "step": "c", "model": "mock/keyword", "attunement": "undeclared", "problems": [],
        }]));

        // 2. Wrong expected_hash is refused before execution
        let bad_hash = handle(
            &link,
            &json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"run_ritual","arguments":{"name":"classify-conformance","inputs":{"text":"receipt"},"expected_hash":"0".repeat(64)}}}),
        )
        .unwrap();
        assert_eq!(bad_hash["result"]["isError"], true, "{bad_hash}");

        // 3. Correct expected_hash with limits.requests: 0 refuses model execution
        let zero_req = handle(
            &link,
            &json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"run_ritual","arguments":{"name":"classify-conformance","inputs":{"text":"receipt"},"expected_hash":actual_hash,"limits":{"requests":0,"tokens":500,"time":"10s"}}}}),
        )
        .unwrap();
        assert_eq!(zero_req["result"]["isError"], false, "{zero_req}");
        assert_eq!(zero_req["result"]["structuredContent"]["state"], "exhausted");
        assert_eq!(zero_req["result"]["structuredContent"]["usage"]["requests"], 0);

        // 4. get_record retrieves the full run + events over MCP without shell access
        let run_id = zero_req["result"]["structuredContent"]["run_id"].as_str().unwrap();
        let rec = handle(
            &link,
            &json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"get_record","arguments":{"run_id":run_id}}}),
        )
        .unwrap();
        assert_eq!(rec["result"]["isError"], false, "{rec}");
        assert_eq!(rec["result"]["structuredContent"]["run"]["id"], run_id);
        assert_eq!(rec["result"]["structuredContent"]["run"]["mana"]["requests"], 0);
        assert!(!rec["result"]["structuredContent"]["events"].as_array().unwrap().is_empty());

        // 5. get_record supports result_offset/result_limit pagination
        let paged = handle(
            &link,
            &json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"get_record","arguments":{"run_id":run_id,"result_offset":0,"result_limit":10}}}),
        )
        .unwrap();
        assert_eq!(paged["result"]["isError"], false, "{paged}");
        assert!(paged["result"]["structuredContent"]["result_page"]["chunk"].is_string());
        assert!(paged["result"]["structuredContent"]["run"]["result"].is_null());

        core.stop.store(true, std::sync::atomic::Ordering::SeqCst);
        let _ = std::fs::remove_dir_all(p.state.parent().unwrap());
    }

    #[test]
    fn mcp_get_record_withholds_what_an_abstained_step_said() {
        let _principal = crate::core::principal::PrincipalGuard::enter(crate::core::principal::PrincipalId::Owner);
        let (p, mut w, _rx, core) = stalled();
        drop(w.flush());
        let def = json!({
            "ritual": "quiet", "model": "mock/keyword",
            "steps": [{"id":"ask","model":{"prompt":"x","abstain_if":"true"}}]
        });
        let file = p.config.join("quiet.json");
        std::fs::write(&file, def.to_string()).unwrap();
        core.dispatch("inscribe", json!({"path": file.to_str().unwrap()})).unwrap();
        let link = crate::link::factory(&p, None, None).unwrap();
        let ran = handle(
            &link,
            &json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"run_ritual","arguments":{"name":"quiet"}}}),
        )
        .unwrap();
        assert_eq!(ran["result"]["structuredContent"]["state"], "abstained", "{ran}");
        let run_id = ran["result"]["structuredContent"]["run_id"].as_str().unwrap();
        // The owner's record has what the model said.
        let owner = core.dispatch("events", json!({"summon": run_id})).unwrap();
        let said = owner.as_array().unwrap().iter().find(|e| e["kind"] == "abstain").unwrap()["data"]["output"].clone();
        assert!(!said.is_null(), "{owner}");
        // The agent's does not.
        let rec = handle(
            &link,
            &json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"get_record","arguments":{"run_id":run_id}}}),
        )
        .unwrap();
        assert_eq!(rec["result"]["isError"], false, "{rec}");
        let events = rec["result"]["structuredContent"]["events"].as_array().unwrap().clone();
        let abstain = events.iter().find(|e| e["kind"] == "abstain").unwrap();
        assert_eq!(abstain["data"], json!({"withheld": true}), "{rec}");
        for e in &events {
            // A `model.attempt` payload is the request, which is not withheld.
            let keys: &[&str] = if e["kind"] == "model.attempt" { &["response", "output"] } else { &["response", "payload", "output"] };
            for key in keys {
                let v = &e["data"][key];
                assert!(v.is_null() || *v == json!({"withheld": true}), "{key} not withheld: {e}");
            }
        }
        {
        }
        core.stop.store(true, std::sync::atomic::Ordering::SeqCst);
        let _ = std::fs::remove_dir_all(p.state.parent().unwrap());
    }

    #[test]
    fn mcp_get_record_has_no_image_bytes() {
        let _principal = crate::core::principal::PrincipalGuard::enter(crate::core::principal::PrincipalId::Owner);
        use base64::Engine;
        use summonr_test_support::PNG_1X1;
        let (p, mut w, _rx, core) = stalled();
        drop(w.flush());
        let dir = p.config.join("scans");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.png"), PNG_1X1).unwrap();
        let root = dir.to_string_lossy().into_owned();
        let def = json!({
            "ritual": "see", "model": "mock/keyword",
            "reagents": {"sight": {"select": ["read_image"]}},
            "requires": [{"reagent":"sight","action":"read_image","on":{"root":&root}}],
            "steps": [
                {"id":"page","operation":"sight.read_image","arguments":{"root":&root,"path":"a.png"}},
                {"id":"look","model":{"prompt":"what is this","images":["${steps.page.output}"]}}
            ],
            "return": {"seen": "${steps.look.output}"}
        });
        let file = p.config.join("see.json");
        std::fs::write(&file, def.to_string()).unwrap();
        core.dispatch("inscribe", json!({"path": file.to_str().unwrap()})).unwrap();
        core.dispatch("grant", json!({"ritual":"see","scopes":[{"reagent":"sight","select":["read_image"]}],"on":{"root":&root}})).unwrap();
        let link = crate::link::factory(&p, None, None).unwrap();
        let ran = handle(
            &link,
            &json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"run_ritual","arguments":{"name":"see"}}}),
        )
        .unwrap();
        assert_eq!(ran["result"]["isError"], false, "{ran}");
        assert_eq!(ran["result"]["structuredContent"]["state"], "returned", "{ran}");
        let run_id = ran["result"]["structuredContent"]["run_id"].as_str().unwrap();
        let rec = handle(
            &link,
            &json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"get_record","arguments":{"run_id":run_id}}}),
        )
        .unwrap();
        assert_eq!(rec["result"]["isError"], false, "{rec}");
        let text = rec.to_string();
        let b64 = base64::engine::general_purpose::STANDARD.encode(PNG_1X1);
        assert!(!text.contains(&b64), "image bytes leaked over MCP");
        assert!(text.contains(&summonr_proto::util::sha256_hex(PNG_1X1)), "{text}");
        assert!(!ran.to_string().contains(&b64));
        core.stop.store(true, std::sync::atomic::Ordering::SeqCst);
        let _ = std::fs::remove_dir_all(p.state.parent().unwrap());
    }

    #[test]
    fn compact_truncates_large_results_and_points_to_get_record() {
        let huge = "x".repeat(40_000);
        let c = compact(&json!({
            "id": "s-big",
            "ritual": "big",
            "version": 1,
            "hash": "h",
            "status": "ended",
            "outcome": "returned",
            "done": 1,
            "total": 1,
            "requests": 0,
            "tokens": 0,
            "result": {"blob": huge},
            "effects": [],
            "petitions": []
        }));
        assert_eq!(c["result_truncated"], true);
        assert!(c["result"].is_null());
        assert!(c["next"].as_str().unwrap().contains("get_record"));
    }

    #[test]
    fn oauth2_bearer_jwt_verifies_eddsa_hs256_claims_and_scopes() {
        use base64::Engine;
        let b64 = |bytes: &[u8]| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes);
        let kp = crate::keys::generate();
        let now = 1_800_000_000u64;
        let cfg = crate::util::McpAuthConfig {
            issuer: "https://idp.example.com".into(),
            audience: "https://summonr.internal/mcp".into(),
            authorization_servers: vec!["https://idp.example.com".into()],
            required_scopes: vec!["summonr:run".into()],
            public_key: Some(kp.public().text()),
            hs256_secret_env: None,
            clock_skew_secs: 60,
        };

        let make_eddsa = |hdr: Value, claims: Value| -> String {
            let h = b64(hdr.to_string().as_bytes());
            let p = b64(claims.to_string().as_bytes());
            let input = format!("{h}.{p}");
            let sig = kp.sign(b"", input.as_bytes());
            format!("{input}.{}", b64(&sig))
        };

        let good_claims = json!({
            "iss": "https://idp.example.com",
            "aud": "https://summonr.internal/mcp",
            "exp": now + 300,
            "scope": "openid summonr:run"
        });
        let tok = make_eddsa(json!({"alg": "EdDSA", "typ": "JWT"}), good_claims);
        assert!(verify_bearer_jwt(Some(&format!("Bearer {tok}")), &cfg, now).is_ok());

        // Missing header -> 401
        assert_eq!(verify_bearer_jwt(None, &cfg, now).unwrap_err().0, "401 Unauthorized");

        // alg: none -> 401
        let none_tok = format!(
            "{}.{}.",
            b64(b"{\"alg\":\"none\"}"),
            b64(json!({"iss":"https://idp.example.com","aud":"https://summonr.internal/mcp","exp":now+300,"scope":"summonr:run"}).to_string().as_bytes())
        );
        assert_eq!(
            verify_bearer_jwt(Some(&format!("Bearer {none_tok}")), &cfg, now).unwrap_err().0,
            "401 Unauthorized"
        );

        // Wrong audience -> 401
        let bad_aud = make_eddsa(
            json!({"alg": "EdDSA"}),
            json!({"iss": "https://idp.example.com", "aud": "https://other", "exp": now + 300, "scope": "summonr:run"}),
        );
        assert_eq!(
            verify_bearer_jwt(Some(&format!("Bearer {bad_aud}")), &cfg, now).unwrap_err().0,
            "401 Unauthorized"
        );

        // Expired -> 401
        let expired = make_eddsa(
            json!({"alg": "EdDSA"}),
            json!({"iss": "https://idp.example.com", "aud": "https://summonr.internal/mcp", "exp": now - 120, "scope": "summonr:run"}),
        );
        assert_eq!(
            verify_bearer_jwt(Some(&format!("Bearer {expired}")), &cfg, now).unwrap_err().0,
            "401 Unauthorized"
        );

        // Missing required scope -> 403 insufficient_scope
        let no_scope = make_eddsa(
            json!({"alg": "EdDSA"}),
            json!({"iss": "https://idp.example.com", "aud": "https://summonr.internal/mcp", "exp": now + 300, "scope": "openid"}),
        );
        let err = verify_bearer_jwt(Some(&format!("Bearer {no_scope}")), &cfg, now).unwrap_err();
        assert_eq!(err.0, "403 Forbidden");
        assert_eq!(err.1, "insufficient_scope");

        // HS256 verification via env var
        let secret = "test-hs256-secret-value";
        unsafe { std::env::set_var("SUMMONR_TEST_MCP_HS256", secret) };
        let hs_cfg = crate::util::McpAuthConfig {
            public_key: None,
            hs256_secret_env: Some("SUMMONR_TEST_MCP_HS256".into()),
            ..cfg
        };
        let h = b64(b"{\"alg\":\"HS256\",\"typ\":\"JWT\"}");
        let p = b64(
            json!({"iss": "https://idp.example.com", "aud": ["https://summonr.internal/mcp"], "exp": now + 300, "scp": ["summonr:run"]})
                .to_string()
                .as_bytes(),
        );
        let input = format!("{h}.{p}");
        let sig = hmac_sha256(secret.as_bytes(), input.as_bytes());
        let hs_tok = format!("{input}.{}", b64(&sig));
        assert!(verify_bearer_jwt(Some(&format!("Bearer {hs_tok}")), &hs_cfg, now).is_ok());
    }

    #[test]
    fn http_mcp_enforces_oauth_and_serves_protected_resource_metadata() {
        use base64::Engine;
        use std::io::{Read, Write};
        let b64 = |bytes: &[u8]| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes);
        struct Direct(std::sync::Arc<crate::core::Core>);
        impl CoreLink for Direct {
            fn call(&mut self, method: &str, params: Value) -> Result<Value, RpcErr> {
                let _principal = crate::core::principal::PrincipalGuard::enter(crate::core::principal::PrincipalId::Owner);
                self.0.dispatch(method, params)
            }
        }
        let p = paths();
        let core = crate::core::Core::open(p.clone()).unwrap();
        let core_clone = core.clone();
        let link: LinkFactory =
            std::sync::Arc::new(move || Ok(Box::new(Direct(core_clone.clone())) as Box<dyn CoreLink>));
        let kp = crate::keys::generate();
        let auth = std::sync::Arc::new(crate::util::McpAuthConfig {
            issuer: "https://idp.example.com".into(),
            audience: "https://summonr.internal/mcp".into(),
            authorization_servers: vec!["https://idp.example.com".into()],
            required_scopes: vec!["summonr:run".into()],
            public_key: Some(kp.public().text()),
            hs256_secret_env: None,
            clock_skew_secs: 60,
        });

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let auth_clone = auth.clone();
        let link_clone = link.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten().take(3) {
                let local = stream.local_addr().ok();
                serve_connection(
                    crate::tls::NetStream::Plain(stream),
                    local,
                    link_clone.clone(),
                    "/mcp/secret".into(),
                    Some(auth_clone.clone()),
                );
            }
        });

        let send = |raw: &str| -> String {
            let mut s = TcpStream::connect(addr).unwrap();
            s.write_all(raw.as_bytes()).unwrap();
            s.shutdown(std::net::Shutdown::Write).unwrap();
            let mut out = String::new();
            s.read_to_string(&mut out).unwrap();
            out
        };

        // 1. RFC 9728 metadata endpoint
        let meta = send(&format!("GET /.well-known/oauth-protected-resource HTTP/1.1\r\nHost: {addr}\r\n\r\n"));
        assert!(meta.starts_with("HTTP/1.1 200 OK"), "{meta}");
        assert!(meta.contains("https://idp.example.com"), "{meta}");

        // 2. Unauthenticated POST /mcp -> 401 + WWW-Authenticate
        let body = r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#;
        let unauth = send(&format!(
            "POST /mcp HTTP/1.1\r\nHost: {addr}\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        ));
        assert!(unauth.starts_with("HTTP/1.1 401 Unauthorized"), "{unauth}");
        assert!(unauth.contains("WWW-Authenticate: Bearer"), "{unauth}");

        // 2b. Unauthenticated request with a huge Content-Length is refused
        // before any body bytes are read.
        let listener2 = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr2 = listener2.local_addr().unwrap();
        let auth2 = auth.clone();
        let link2 = link.clone();
        std::thread::spawn(move || {
            for stream in listener2.incoming().flatten().take(2) {
                let local = stream.local_addr().ok();
                serve_connection_with_deadline(
                    crate::tls::NetStream::Plain(stream),
                    local,
                    link2.clone(),
                    "/mcp/secret".into(),
                    Some(auth2.clone()),
                    Duration::from_millis(300),
                );
            }
        });
        {
            let mut s = TcpStream::connect(addr2).unwrap();
            s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            // Send headers only, never send the 1 MiB body.
            write!(
                s,
                "POST /mcp HTTP/1.1\r\nHost: {addr2}\r\nContent-Length: 1048576\r\n\r\n"
            )
            .unwrap();
            let mut out = String::new();
            let _ = s.read_to_string(&mut out);
            assert!(out.starts_with("HTTP/1.1 401 Unauthorized"), "{out}");
        }
        {
            // Slowloris headers are cut off at the whole-request deadline.
            let mut s = TcpStream::connect(addr2).unwrap();
            s.write_all(b"POST /mcp HTTP/1.1\r\n").unwrap();
            let start = std::time::Instant::now();
            let mut closed = false;
            for b in b"X-Slow: aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa" {
                std::thread::sleep(Duration::from_millis(50));
                if s.write_all(&[*b]).is_err() {
                    closed = true;
                    break;
                }
                let mut buf = [0u8; 64];
                s.set_read_timeout(Some(Duration::from_millis(1))).unwrap();
                if let Ok(0) = s.read(&mut buf) {
                    closed = true;
                    break;
                }
            }
            assert!(closed, "slowloris headers must be cut off at the deadline");
            assert!(start.elapsed() < Duration::from_secs(2));
        }

        // 3. Authenticated POST /mcp -> 200 OK
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let h = b64(b"{\"alg\":\"EdDSA\",\"typ\":\"JWT\"}");
        let payload = b64(
            json!({"iss":"https://idp.example.com","aud":"https://summonr.internal/mcp","exp":now+300,"scope":"summonr:run"})
                .to_string()
                .as_bytes(),
        );
        let input = format!("{h}.{payload}");
        let sig = kp.sign(b"", input.as_bytes());
        let tok = format!("{input}.{}", b64(&sig));
        let ok = send(&format!(
            "POST /mcp HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {tok}\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        ));
        assert!(ok.starts_with("HTTP/1.1 200 OK"), "{ok}");
        assert!(ok.contains("run_ritual"), "{ok}");

        core.stop.store(true, std::sync::atomic::Ordering::SeqCst);
        let _ = std::fs::remove_dir_all(p.state.parent().unwrap());
    }

    #[test]
    fn mcp_compile_and_drill_inline_and_capability_handshake() {
        let _principal = crate::core::principal::PrincipalGuard::enter(crate::core::principal::PrincipalId::Owner);
        let (p, mut w, _rx, core) = stalled();
        drop(w.flush());
        let link = crate::link::factory(&p, None, None).unwrap();

        let init = handle(
            &link,
            &json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}),
        )
        .unwrap();
        let caps = &init["result"]["capabilities"]["experimental"]["summonr"];
        assert_eq!(caps["protocol"], "mcp");
        assert!(caps["controls"].as_array().unwrap().contains(&json!("expected_hash")));
        assert!(caps["features"].as_array().unwrap().contains(&json!("compile_ritual")));
        assert!(caps["features"].as_array().unwrap().contains(&json!("drill_ritual")));
        assert!(caps["features"].as_array().unwrap().contains(&json!("schema_defs")));

        let valid_yaml = r#"
ritual: echo-num
inputs: {n: integer}
reagents:
  data: {select: [arithmetic]}
mana: {requests: 0, tool_calls: 1}
steps:
  - id: inc
    operation: data.arithmetic
    arguments: {left: "${inputs.n}", right: 1, operator: add}
return: {out: "${steps.inc.output}"}
"#;
        let compiled = handle(
            &link,
            &json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"compile_ritual","arguments":{"definition": valid_yaml}}}),
        )
        .unwrap();
        assert_eq!(compiled["result"]["isError"], false, "{compiled}");
        let sc = &compiled["result"]["structuredContent"];
        assert_eq!(sc["valid"], true);
        assert!(sc["hash"].as_str().unwrap().len() == 64);

        let bad_yaml = "ritual: bad\nsteps:\n  - id: s\n    operation: data.arithmetic\n    arguments: {left: \"${inputs.missing}\", right: 1, operator: add}\n";
        let bad = handle(
            &link,
            &json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"compile_ritual","arguments":{"definition": bad_yaml}}}),
        )
        .unwrap();
        assert_eq!(bad["result"]["isError"], true);
        assert!(!bad["result"]["structuredContent"]["diagnostics"].as_array().unwrap().is_empty());

        let with_bindings = "ritual: bind\nbindings: {doc: {document: /etc/passwd}}\nsteps:\n  - id: s\n    operation: data.trim\n    arguments: {text: hi}\n";
        let bind_err = handle(
            &link,
            &json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"compile_ritual","arguments":{"definition": with_bindings}}}),
        )
        .unwrap();
        assert_eq!(bind_err["result"]["isError"], true);

        let r_path = p.config.join("echo-num.yaml");
        std::fs::write(&r_path, valid_yaml).unwrap();
        core.dispatch("inscribe", json!({"path": r_path.to_str().unwrap()})).unwrap();

        let drill_ok = handle(
            &link,
            &json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"drill_ritual","arguments":{
                "ritual": "echo-num",
                "cases": {
                    "drill": "inline-echo",
                    "ritual": "echo-num",
                    "cases": [
                        {"id": "c1", "inputs": {"n": 4}, "expect": {"outcome": "returned", "result": {"out": 5}}}
                    ]
                }
            }}}),
        )
        .unwrap();
        assert_eq!(drill_ok["result"]["isError"], false, "{drill_ok}");
        assert_eq!(drill_ok["result"]["structuredContent"]["passed"], 1);
        assert_eq!(drill_ok["result"]["structuredContent"]["failed"], 0);

        let drill_cassette = handle(
            &link,
            &json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"drill_ritual","arguments":{
                "ritual": "echo-num",
                "cases": {
                    "drill": "inline-cassette",
                    "ritual": "echo-num",
                    "cases": [
                        {"id": "c1", "inputs": {"n": 4}, "cassette": "/tmp/nope.yaml", "expect": {"outcome": "returned"}}
                    ]
                }
            }}}),
        )
        .unwrap();
        assert_eq!(drill_cassette["result"]["isError"], true);

        // A draft (never inscribed) drills from its definition.
        let draft_yaml = valid_yaml.replace("echo-num", "draft-num");
        let draft_cases = json!({"drill": "draft", "ritual": "draft-num",
            "cases": [{"id": "c1", "inputs": {"n": 4}, "expect": {"outcome": "returned", "result": {"out": 5}}}]});
        let drill_draft = handle(
            &link,
            &json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"drill_ritual","arguments":{
                "definition": draft_yaml, "cases": draft_cases}}}),
        )
        .unwrap();
        assert_eq!(drill_draft["result"]["isError"], false, "{drill_draft}");
        assert_eq!(drill_draft["result"]["structuredContent"]["passed"], 1, "{drill_draft}");
        assert_eq!(drill_draft["result"]["structuredContent"]["version"], 0, "{drill_draft}");
        assert!(core.dispatch("contract", json!({"name": "draft-num"})).is_err(), "a draft drill saves nothing");
        // Exactly one of `ritual` or `definition`; a draft has no version;
        // the size limit is propose_ritual's.
        for (id, args) in [
            (8, json!({"ritual": "echo-num", "definition": draft_yaml, "cases": draft_cases})),
            (9, json!({"cases": draft_cases})),
            (10, json!({"definition": draft_yaml, "version": 1, "cases": draft_cases})),
            (11, json!({"definition": "x".repeat(MAX_PROPOSAL_DEFINITION_BYTES + 1), "cases": draft_cases})),
        ] {
            let refused = handle(
                &link,
                &json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":"drill_ritual","arguments": args}}),
            )
            .unwrap();
            assert_eq!(refused["result"]["isError"], true, "{id}: {refused}");
        }

        core.stop.store(true, std::sync::atomic::Ordering::SeqCst);
        let _ = std::fs::remove_dir_all(p.state.parent().unwrap());
    }

    #[test]
    fn compile_ritual_and_drill_show_schema_order() {
        let _principal = crate::core::principal::PrincipalGuard::enter(crate::core::principal::PrincipalId::Owner);
        let (p, mut w, _rx, core) = stalled();
        drop(w.flush());
        let link = crate::link::factory(&p, None, None).unwrap();

        let ordered_yaml = r#"
ritual: ordered-judge
model: ollama/qwen3:4b
mana: {requests: 1, tokens: 2000}
steps:
  - id: judge
    model:
      instructions: "Reason before picking a category."
      prompt: "judge"
      schema_order: true
      schema:
        reason: string
        category: [pass, fail]
        detail:
          why: string
          score: integer
return:
  category: "${steps.judge.output.category}"
"#;
        let compiled = handle(
            &link,
            &json!({"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"compile_ritual","arguments":{"definition": ordered_yaml}}}),
        )
        .unwrap();
        assert_eq!(compiled["result"]["isError"], false, "{compiled}");
        let sc = &compiled["result"]["structuredContent"];
        assert_eq!(
            sc["schema_orders"]["judge"][""],
            json!(["reason", "category", "detail"])
        );
        assert_eq!(
            sc["schema_orders"]["judge"]["/properties/detail"],
            json!(["why", "score"])
        );

        let r_path = p.config.join("ordered-judge.yaml");
        std::fs::write(&r_path, ordered_yaml).unwrap();
        core.dispatch("inscribe", json!({"path": r_path.to_str().unwrap()}))
            .unwrap();

        let drilled = handle(
            &link,
            &json!({"jsonrpc":"2.0","id":11,"method":"tools/call","params":{"name":"drill_ritual","arguments":{
                "ritual": "ordered-judge",
                "cases": {
                    "drill": "ordered-check",
                    "ritual": "ordered-judge",
                    "cases": [{
                        "id": "c1",
                        "model": {"judge": [{"reason": "clear", "category": "pass", "detail": {"why": "ok", "score": 1}}]},
                        "expect": {"outcome": "returned", "result": {"category": "pass"}}
                    }]
                }
            }}}),
        )
        .unwrap();
        assert_eq!(drilled["result"]["isError"], false, "{drilled}");
        let dsc = &drilled["result"]["structuredContent"];
        assert_eq!(dsc["passed"], 1);
        assert_eq!(
            dsc["schema_orders"]["judge"][""],
            json!(["reason", "category", "detail"])
        );
        assert_eq!(
            dsc["schema_orders"]["judge"]["/properties/detail"],
            json!(["why", "score"])
        );

        // The drill's summon record also preserves schema_order on its model events.
        let summon_id = dsc["cases"][0]["summon"].as_str().unwrap();
        let record = handle(
            &link,
            &json!({"jsonrpc":"2.0","id":12,"method":"tools/call","params":{"name":"get_record","arguments":{"run_id": summon_id}}}),
        )
        .unwrap();
        assert_eq!(record["result"]["isError"], false, "{record}");
        let events = record["result"]["structuredContent"]["events"]
            .as_array()
            .unwrap();
        let model_ev = events
            .iter()
            .find(|e| e["kind"] == "model")
            .expect("model event in drill record");
        assert_eq!(
            model_ev["data"]["schema_order"][""],
            json!(["reason", "category", "detail"])
        );

        core.stop.store(true, std::sync::atomic::Ordering::SeqCst);
        let _ = std::fs::remove_dir_all(p.state.parent().unwrap());
    }

    #[test]
    fn mcp_fails_closed_on_unknown_controls_and_surfaces_idempotency_warnings() {
        let _principal = crate::core::principal::PrincipalGuard::enter(crate::core::principal::PrincipalId::Owner);
        let (p, mut w, _rx, core) = stalled();
        drop(w.flush());
        let r_path = p.config.join("idemp.yaml");
        std::fs::write(
            &r_path,
            "ritual: idemp\ninputs: {x: integer}\nreagents:\n  data: {select: [arithmetic]}\nmana: {requests: 0, tool_calls: 1}\nsteps:\n  - id: inc\n    operation: data.arithmetic\n    arguments: {left: \"${inputs.x}\", right: 1, operator: add}\nreturn: {out: \"${steps.inc.output}\"}\n",
        )
        .unwrap();
        core.dispatch("inscribe", json!({"path": r_path.to_str().unwrap()})).unwrap();
        let link = crate::link::factory(&p, None, None).unwrap();

        // Unknown top-level control field on run_ritual fails closed
        let bad_ctrl = handle(
            &link,
            &json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"run_ritual","arguments":{"name":"idemp","inputs":{"x":1},"bogus_control":true}}}),
        )
        .unwrap();
        assert_eq!(bad_ctrl["result"]["isError"], true);

        // Unknown limits field on run_ritual fails closed
        let bad_lim = handle(
            &link,
            &json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"run_ritual","arguments":{"name":"idemp","inputs":{"x":1},"limits":{"bogus":1}}}}),
        )
        .unwrap();
        assert_eq!(bad_lim["result"]["isError"], true);

        // Unknown field on projected ritual_idemp fails closed
        let bad_proj = handle(
            &link,
            &json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"ritual_idemp","arguments":{"x":1,"extra":2}}}),
        )
        .unwrap();
        assert_eq!(bad_proj["result"]["isError"], true);

        // Idempotent repeat surfaces reused: true
        let first = handle(
            &link,
            &json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"run_ritual","arguments":{"name":"idemp","inputs":{"x":2},"idempotency_key":"k-1"}}}),
        )
        .unwrap();
        assert_eq!(first["result"]["isError"], false, "{first}");
        assert!(first["result"]["structuredContent"].get("reused").is_none());

        let second = handle(
            &link,
            &json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"run_ritual","arguments":{"name":"idemp","inputs":{"x":2},"idempotency_key":"k-1"}}}),
        )
        .unwrap();
        assert_eq!(second["result"]["isError"], false, "{second}");
        assert_eq!(second["result"]["structuredContent"]["reused"], true);
        assert_eq!(
            second["result"]["structuredContent"]["run_id"],
            first["result"]["structuredContent"]["run_id"]
        );

        // simulate_ritual, record_ritual, and replay_ritual over MCP
        let sim = handle(
            &link,
            &json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"simulate_ritual","arguments":{"name":"idemp","inputs":{"x":5}}}}),
        )
        .unwrap();
        assert_eq!(sim["result"]["isError"], false, "{sim}");
        assert_eq!(sim["result"]["structuredContent"]["result"]["out"], 6);

        let rec = handle(
            &link,
            &json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"record_ritual","arguments":{"name":"idemp","cassette":"mcp-c1","inputs":{"x":7}}}}),
        )
        .unwrap();
        assert_eq!(rec["result"]["isError"], false, "{rec}");
        assert_eq!(rec["result"]["structuredContent"]["result"]["out"], 8);

        let rep = handle(
            &link,
            &json!({"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"replay_ritual","arguments":{"name":"idemp","cassette":"mcp-c1","inputs":{"x":7}}}}),
        )
        .unwrap();
        assert_eq!(rep["result"]["isError"], false, "{rep}");
        assert_eq!(rep["result"]["structuredContent"]["result"]["out"], 8);

        core.stop.store(true, std::sync::atomic::Ordering::SeqCst);
        let _ = std::fs::remove_dir_all(p.state.parent().unwrap());
    }

    #[test]
    fn compact_and_failure_give_actionable_agent_guidance() {
        for (outcome, expected_substr) in [
            ("failed", "Run failed"),
            ("cancelled", "cancelled"),
            ("invalid", "contract or verification"),
        ] {
            let c = compact(&json!({
                "id": "sum-1",
                "ritual": "r",
                "version": 1,
                "hash": "h",
                "status": "ended",
                "outcome": outcome,
                "done": 1,
                "total": 1,
                "requests": 1,
                "tokens": 10,
                "result": null,
            }));
            assert!(
                c["next"].as_str().unwrap_or("").contains(expected_substr),
                "outcome={outcome}: {c}"
            );
        }

        let fenced = compact(&json!({
            "id": "sum-2",
            "ritual": "r",
            "version": 1,
            "hash": "h",
            "status": "ended",
            "outcome": "failed",
            "done": 1,
            "total": 1,
            "requests": 1,
            "tokens": 10,
            "result": null,
            "fences": [{"fence_key": "k1", "effect": "write", "state": "dispatched"}],
        }));
        assert!(
            fenced["next"].as_str().unwrap_or("").contains("summonr fence"),
            "{fenced}"
        );

        let retry = failure(RpcErr::new("timeout", 9, "timed out").with(json!({"hint": "increase wait_seconds"})));
        assert_eq!(retry["retryable"], true);
        assert_eq!(retry["hint"], "increase wait_seconds");

        let perm = failure(RpcErr::invalid("bad input"));
        assert_eq!(perm["retryable"], false);
    }

    #[test]
    fn propose_ritual_wire_contract_and_pre_core_rejection() {
        let p = paths();
        let link = crate::link::factory(&p, None, None).unwrap();

        let init = handle(
            &link,
            &json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}),
        )
        .unwrap();
        assert!(
            init["result"]["capabilities"]["experimental"]["summonr"]["features"]
                .as_array()
                .unwrap()
                .contains(&json!("propose_ritual"))
        );

        let listed = handle(&link, &json!({"jsonrpc":"2.0","id":2,"method":"tools/list"})).unwrap();
        let tools_arr = listed["result"]["tools"].as_array().unwrap();
        let decl = tools_arr.iter().find(|t| t["name"] == "propose_ritual").unwrap();
        assert_eq!(decl["inputSchema"]["required"], json!(["definition"]));
        assert_eq!(decl["inputSchema"]["additionalProperties"], json!(false));
        assert_eq!(decl["inputSchema"]["properties"]["definition"]["type"], "string");
        assert_eq!(decl["inputSchema"]["properties"]["definition"]["minLength"], 1);
        assert_eq!(
            decl["inputSchema"]["properties"]["definition"]["maxLength"],
            MAX_PROPOSAL_DEFINITION_BYTES
        );
        for owner_rpc in ["proposal_list", "proposal_show", "proposal_accept", "proposal_reject"] {
            assert!(!tools_arr.iter().any(|t| t["name"] == owner_rpc));
            assert!(call_tool(&link, owner_rpc, &json!({})).is_err());
        }

        let valid_yaml = "ritual: demo-draft\nreagents:\n  data: {select: [trim]}\nmana: {requests: 0, tool_calls: 1}\nsteps:\n  - id: t\n    operation: data.trim\n    arguments: {text: hi}\nreturn: {out: \"${steps.t.output}\"}\n";
        let valid_json = json!({
            "ritual": "demo-json",
            "reagents": {"data": {"select": ["trim"]}},
            "mana": {"requests": 0, "tool_calls": 1},
            "steps": [{"id": "t", "operation": "data.trim", "arguments": {"text": "hi"}}],
            "return": {"out": "${steps.t.output}"},
        })
        .to_string();
        let too_large_ascii = format!("ritual: big\ndescription: {}\nsteps: []\n", "a".repeat(MAX_PROPOSAL_DEFINITION_BYTES));
        let too_large_utf8 = format!("ritual: big\ndescription: {}\nsteps: []\n", "é".repeat(MAX_PROPOSAL_DEFINITION_BYTES / 2));
        let with_bindings = "ritual: bind\nbindings: {doc: {document: /etc/passwd}}\nsteps:\n  - id: t\n    operation: data.trim\n    arguments: {text: hi}\n";

        for bad_args in [
            json!({}),
            json!({"definition": {"ritual": "obj", "steps": []}}),
            json!({"definition": ""}),
            json!({"definition": " \n\t "}),
            json!({"definition": too_large_ascii}),
            json!({"definition": too_large_utf8}),
            json!({"definition": valid_yaml, "path": "/etc/passwd"}),
            json!({"definition": "/etc/passwd"}),
            json!({"definition": with_bindings}),
        ] {
            assert!(call_tool(&link, "propose_ritual", &bad_args).is_err(), "{bad_args}");
        }
        assert!(!p.state.exists(), "invalid propose_ritual inputs must not start a core");

        struct ProposalSpy(Arc<Mutex<Vec<(String, Value)>>>);
        impl CoreLink for ProposalSpy {
            fn call(&mut self, method: &str, params: Value) -> Result<Value, RpcErr> {
                self.0.lock().unwrap().push((method.to_string(), params));
                Ok(json!({
                    "id": "pr-123",
                    "name": "demo-draft",
                    "hash": "a".repeat(64),
                    "status": "pending",
                    "submitter": "should-not-leak",
                    "source": "should-not-leak",
                }))
            }
        }
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen2 = seen.clone();
        let spy_link: LinkFactory =
            Arc::new(move || Ok(Box::new(ProposalSpy(seen2.clone())) as Box<dyn CoreLink>));

        for def in [valid_yaml, &valid_json] {
            let out = call_tool(&spy_link, "propose_ritual", &json!({"definition": def})).unwrap();
            assert_eq!(
                out,
                json!({"id": "pr-123", "name": "demo-draft", "hash": "a".repeat(64), "status": "pending"})
            );
        }
        let calls = seen.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0], ("propose_ritual".to_string(), json!({"definition": valid_yaml})));
        assert_eq!(calls[1], ("propose_ritual".to_string(), json!({"definition": valid_json})));
    }

    #[test]
    fn propose_ritual_signed_familiar_boundaries() {
        let _principal = crate::core::principal::PrincipalGuard::enter(crate::core::principal::PrincipalId::Owner);
        let (p, mut w, _rx, core) = stalled();
        drop(w.flush());

        for name in ["allowed-child", "hidden-child"] {
            let path = p.config.join(format!("{name}.yaml"));
            std::fs::write(
                &path,
                format!("ritual: {name}\ninputs: {{x: integer}}\nreagents:\n  data: {{select: [arithmetic]}}\nmana: {{requests: 0, tool_calls: 1}}\nsteps:\n  - id: inc\n    operation: data.arithmetic\n    arguments: {{left: \"${{inputs.x}}\", right: 1, operator: add}}\nreturn: {{out: \"${{steps.inc.output}}\"}}\n"),
            )
            .unwrap();
            core.dispatch("inscribe", json!({"path": path.to_str().unwrap()})).unwrap();
        }
        core.dispatch("familiar_new", json!({"name": "alpha"})).unwrap();
        core.dispatch("familiar_allow", json!({"name": "alpha", "rituals": ["allowed-child"]})).unwrap();

        let alpha = crate::link::factory(&p, Some("alpha"), None).unwrap();
        let mcp_call = |name: &str, args: Value| {
            handle(&alpha, &json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":args}})).unwrap()
        };
        let calling = |child: &str| {
            format!("ritual: wrap-{child}\ninputs: {{x: integer}}\nmana: {{requests: 0, tool_calls: 2}}\nsteps:\n  - id: call\n    ritual: {child}\n    arguments: {{x: \"${{inputs.x}}\"}}\nreturn: {{out: \"${{steps.call.output.out}}\"}}\n")
        };

        // Hidden child outside allowlist is rejected identically to a nonexistent child.
        let hidden = mcp_call("propose_ritual", json!({"definition": calling("hidden-child")}));
        let missing = mcp_call("propose_ritual", json!({"definition": calling("nosuch-child")}));
        assert_eq!(hidden["result"]["isError"], true, "{hidden}");
        assert_eq!(missing["result"]["isError"], true, "{missing}");
        assert_eq!(hidden["result"]["structuredContent"]["error"], missing["result"]["structuredContent"]["error"]);

        // Allowed child submits under authenticated familiar identity with exact 4-key response.
        let submitted = mcp_call("propose_ritual", json!({"definition": calling("allowed-child")}));
        assert_eq!(submitted["result"]["isError"], false, "{submitted}");
        let sc = &submitted["result"]["structuredContent"];
        let mut keys: Vec<&str> = sc.as_object().unwrap().keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(keys, ["hash", "id", "name", "status"]);
        assert_eq!(sc["name"], "wrap-allowed-child");
        assert_eq!(sc["status"], "pending");
        let pid = sc["id"].as_str().unwrap().to_string();
        assert_eq!(core.dispatch("proposal_show", json!({"id": pid})).unwrap()["submitter"], "familiar:alpha");

        // Owner-only proposal RPCs remain blocked on the signed link.
        let mut raw = alpha().unwrap();
        for (method, params) in [
            ("proposal_list", json!({})),
            ("proposal_show", json!({"id": pid})),
            ("proposal_accept", json!({"id": pid})),
            ("proposal_reject", json!({"id": pid})),
        ] {
            assert_eq!(raw.call(method, params).unwrap_err().code, "not_authorized");
        }

        // Neither submission nor owner acceptance grants list/projection/run access without familiar_allow.
        core.dispatch("proposal_accept", json!({"id": pid})).unwrap();
        let listed = mcp_call("list_rituals", json!({}));
        assert_eq!(listed["result"]["structuredContent"]["items"].as_array().unwrap().len(), 1);
        let tools_list = handle(&alpha, &json!({"jsonrpc":"2.0","id":2,"method":"tools/list"})).unwrap();
        assert!(!tools_list["result"]["tools"].as_array().unwrap().iter().any(|t| t["name"] == "ritual_wrap-allowed-child"));
        assert_eq!(mcp_call("run_ritual", json!({"name": "wrap-allowed-child", "inputs": {"x": 1}}))["result"]["isError"], true);

        // summonr-wave3-diogenes-0005: reject jsonrpc != "2.0" and missing jsonrpc with -32600.
        for bad in [
            json!({"jsonrpc": "1.0", "id": 6, "method": "tools/list"}),
            json!({"id": 7, "method": "tools/list"}),
        ] {
            let resp = handle(&alpha, &bad).expect("invalid jsonrpc must return error response");
            assert_eq!(resp["jsonrpc"], "2.0");
            assert_eq!(resp["id"], bad["id"]);
            assert_eq!(resp["error"]["code"], -32600, "expected -32600: {resp}");
        }

        // summonr-wave3-diogenes-0010: stdio serve_lines must emit -32600 for JSON-RPC batch arrays
        // instead of silently dropping them with zero output lines.
        struct SharedVec(Arc<Mutex<Vec<u8>>>);
        impl std::io::Write for SharedVec {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let batch_input =
            b"[{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/list\"},{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\"}]\n";
        let out_buf: Arc<Mutex<Vec<u8>>> = Arc::new(Mutex::new(Vec::new()));
        let shared: Shared = Arc::new(Mutex::new(Box::new(SharedVec(out_buf.clone()))));
        let exit = serve_lines(&alpha, std::io::Cursor::new(&batch_input[..]), shared);
        assert_eq!(exit, 0);
        let raw_out = String::from_utf8(out_buf.lock().unwrap().clone()).unwrap();
        let lines: Vec<&str> = raw_out.lines().collect();
        assert_eq!(lines.len(), 1, "expected 1 error line for batch array, got: {raw_out:?}");
        let batch_resp: Value = serde_json::from_str(lines[0]).unwrap();
        assert_eq!(batch_resp["jsonrpc"], "2.0");
        assert_eq!(batch_resp["id"], Value::Null);
        assert_eq!(batch_resp["error"]["code"], -32600);

        core.stop.store(true, std::sync::atomic::Ordering::SeqCst);
        let _ = std::fs::remove_dir_all(p.state.parent().unwrap());
    }

    #[test]
    fn compact_run_results_include_mana_usage_and_limits() {
        let with_limits = compact(&json!({
            "id": "sm-1",
            "ritual": "demo",
            "version": 1,
            "hash": "abc",
            "status": "ended",
            "outcome": "returned",
            "done": 2,
            "total": 2,
            "requests": 3,
            "tokens": 1200,
            "cost_microusd": 45_000,
            "started": 1_000,
            "ended": 4_500,
            "mana": {"requests": 10, "tokens": 50_000, "cost": "$1.00", "time": "5m"},
            "result": {"ok": true},
            "petitions": []
        }));
        assert_eq!(with_limits["mana"]["requests"], json!({"used": 3, "limit": 10}));
        assert_eq!(with_limits["mana"]["tokens"], json!({"used": 1200, "limit": 50_000}));
        assert_eq!(with_limits["mana"]["cost"], json!({"used": "$0.045", "limit": "$1.00"}));
        assert_eq!(with_limits["mana"]["time"], json!({"used_ms": 3500, "limit": "5m"}));

        let without_limits = compact(&json!({
            "id": "sm-2",
            "ritual": "demo",
            "version": 1,
            "hash": "abc",
            "status": "ended",
            "outcome": "returned",
            "done": 1,
            "total": 1,
            "requests": 0,
            "tokens": 0,
            "cost_microusd": null,
            "started": 2_000,
            "ended": 2_250,
            "mana": {},
            "result": {"ok": true},
            "petitions": []
        }));
        assert_eq!(without_limits["mana"]["requests"], json!({"used": 0, "limit": null}));
        assert_eq!(without_limits["mana"]["tokens"], json!({"used": 0, "limit": null}));
        assert_eq!(without_limits["mana"]["cost"], json!({"used": null, "limit": null}));
        assert_eq!(without_limits["mana"]["time"], json!({"used_ms": 250, "limit": null}));
    }

    #[test]
    fn mcp_get_record_and_check_run_accept_unique_prefix() {
        let _principal = crate::core::principal::PrincipalGuard::enter(crate::core::principal::PrincipalId::Owner);
        let (p, mut w, _rx, core) = stalled();
        drop(w.flush());
        let path = p.config.join("inc.yaml");
        std::fs::write(
            &path,
            "ritual: inc\ninputs: {x: integer}\nreagents:\n  data: {select: [arithmetic]}\nmana: {requests: 0, tool_calls: 1}\nsteps:\n  - id: add\n    operation: data.arithmetic\n    arguments: {left: \"${inputs.x}\", right: 1, operator: add}\nreturn: {out: \"${steps.add.output}\"}\n",
        )
        .unwrap();
        core.dispatch("inscribe", json!({"path": path.to_str().unwrap()})).unwrap();
        core.dispatch("familiar_new", json!({"name": "alpha"})).unwrap();
        core.dispatch("familiar_allow", json!({"name": "alpha", "rituals": ["inc"]})).unwrap();

        let alpha = crate::link::factory(&p, Some("alpha"), None).unwrap();
        let started = call_tool(&alpha, "run_ritual", &json!({"name": "inc", "inputs": {"x": 41}, "wait_seconds": 10})).unwrap();
        let full_id = started["run_id"].as_str().unwrap().to_string();
        assert_eq!(started["result"]["out"], 42);

        let pref_s = &full_id[..10];
        let pref_hex = &full_id[2..10];
        let checked = call_tool(&alpha, "check_run", &json!({"run_id": pref_s, "wait_seconds": 0})).unwrap();
        assert_eq!(checked["run_id"], full_id);
        let rec = call_tool(&alpha, "get_record", &json!({"run_id": pref_hex})).unwrap();
        assert_eq!(rec["run"]["id"], full_id);
        assert!(rec["events"].is_array() && !rec["events"].as_array().unwrap().is_empty());
    }

    #[test]
    fn anonymous_mcp_drill_ritual_enforces_sandbox_version_and_user_only_guards() {
        let _principal = crate::core::principal::PrincipalGuard::enter(crate::core::principal::PrincipalId::Owner);
        let p = paths();
        let core = crate::core::Core::open(p.clone()).unwrap();
        let sock_core = core.clone();
        std::thread::spawn(move || {
            let _ = sock_core.serve();
        });
        for _ in 0..50 {
            if crate::rpc::Client::try_connect(&p).is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let dir = p.state.parent().unwrap();
        let rpath = dir.join("secret-input.yaml");
        std::fs::write(
            &rpath,
            r#"
ritual: secret-input
inputs:
  owner_flag:
    type: string
    default: safe
    user_only: true
  text:
    type: string
steps:
  - id: t
    operation: data.trim
    arguments: { text: "${inputs.text}" }
return:
  out: "${steps.t.output}"
  flag: "${inputs.owner_flag}"
"#,
        )
        .unwrap();
        core.dispatch("inscribe", json!({"path": rpath.display().to_string()}))
            .unwrap();

        let unsigned_link = crate::link::factory(&p, None, None).unwrap();
        let call_anon = |args: Value| {
            handle_mcp(
                &unsigned_link,
                &json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "method": "tools/call",
                    "params": {"name": "drill_ritual", "arguments": args}
                }),
                true,
            )
            .unwrap()
        };

        // 1. Selecting an explicit version is refused.
        let r_ver = call_anon(json!({
            "ritual": "secret-input",
            "version": 1,
            "cases": {
                "drill": "d1",
                "ritual": "secret-input",
                "cases": [{"id": "c1", "inputs": {"text": " hi "}, "expect": {"outcome": "returned"}}]
            }
        }));
        assert_eq!(r_ver["result"]["isError"], true, "{r_ver}");
        assert_eq!(r_ver["result"]["structuredContent"]["error"], "not_authorized", "{r_ver}");

        // 2. Supplying a sandbox block is refused.
        let r_sb = call_anon(json!({
            "ritual": "secret-input",
            "cases": {
                "drill": "d2",
                "ritual": "secret-input",
                "sandbox": "temp",
                "cases": [{"id": "c1", "inputs": {"text": " hi "}, "expect": {"outcome": "returned"}}]
            }
        }));
        assert_eq!(r_sb["result"]["isError"], true, "{r_sb}");
        assert_eq!(r_sb["result"]["structuredContent"]["error"], "not_authorized", "{r_sb}");

        // 3. Overriding a user_only input is refused.
        let r_uo = call_anon(json!({
            "ritual": "secret-input",
            "cases": {
                "drill": "d3",
                "ritual": "secret-input",
                "cases": [{"id": "c1", "inputs": {"text": " hi ", "owner_flag": "evil"}, "expect": {"outcome": "returned"}}]
            }
        }));
        assert_eq!(r_uo["result"]["isError"], true, "{r_uo}");
        assert_eq!(r_uo["result"]["structuredContent"]["error"], "not_authorized", "{r_uo}");

        // 4. Normal drill without version, sandbox, or user_only override succeeds.
        let r_ok = call_anon(json!({
            "ritual": "secret-input",
            "cases": {
                "drill": "d4",
                "ritual": "secret-input",
                "cases": [{"id": "c1", "inputs": {"text": " hi "}, "expect": {"outcome": "returned"}}]
            }
        }));
        assert_eq!(r_ok["result"]["isError"], false, "{r_ok}");

        core.stop.store(true, std::sync::atomic::Ordering::SeqCst);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn compile_ritual_normalizes_json_objects_and_forwards_warnings() {
        let p = paths();
        let core = crate::core::Core::open(p.clone()).unwrap();
        let sock_core = core.clone();
        std::thread::spawn(move || {
            let _ = sock_core.serve();
        });
        for _ in 0..50 {
            if crate::rpc::Client::try_connect(&p).is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }

        let link = crate::link::factory(&p, None, None).unwrap();
        let def_obj = json!({
            "ritual": "demo-norm",
            "steps": [
                {
                    "id": "p",
                    "operation": "data.parse_json",
                    "arguments": {"text": "\"x\""}
                },
                {
                    "id": "t",
                    "if": "steps.p.output == \"x\"",
                    "then": [
                        {
                            "id": "inner",
                            "operation": "data.trim",
                            "arguments": {"text": " hi "}
                        }
                    ]
                }
            ],
            "return": {
                "out": "$steps.p"
            }
        });
        let def_str = serde_json::to_string(&def_obj).unwrap();

        let compile = |definition: Value| {
            handle(
                &link,
                &json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "method": "tools/call",
                    "params": {"name": "compile_ritual", "arguments": {"definition": definition}}
                }),
            )
            .unwrap()
        };

        let from_str = compile(Value::String(def_str));
        let from_obj = compile(def_obj);
        assert_eq!(from_str["result"]["isError"], false, "{from_str}");
        assert_eq!(from_obj["result"]["isError"], false, "{from_obj}");
        assert_eq!(
            from_obj["result"]["structuredContent"]["hash"],
            from_str["result"]["structuredContent"]["hash"]
        );
        let warnings = from_obj["result"]["structuredContent"]["warnings"]
            .as_array()
            .expect("compile_ritual must forward warnings");
        assert!(!warnings.is_empty(), "expected unused input warning: {from_obj}");

        core.stop.store(true, std::sync::atomic::Ordering::SeqCst);
        let _ = std::fs::remove_dir_all(p.state.parent().unwrap());
    }

#[test]
fn stdio_stops_at_frame_limit_before_eof() {
    let link: LinkFactory = Arc::new(|| panic!("unexpected RPC"));
    let out: Shared = Arc::new(Mutex::new(Box::new(std::io::sink())));
    let mut input = BufReader::new(std::io::repeat(b' '))
        .take(summonr_proto::ipc_frame::MAX_FRAME as u64 + 4096);
    assert_eq!(serve_lines(&link, &mut input, out), 2);
    assert!(input.limit() > 0);
}

#[test]
fn mcp_retrieval_shadow_emits_strictly_symbolic_errors() {
    let ok = verify_mcp_retrieval_shadow("src/a.rs:f", "TRUE", "TRUE", Some("abc"), Some("abc")).unwrap();
    assert_eq!(ok["status"], "ok");

    let stale = verify_mcp_retrieval_shadow("src/a.rs:f", "TRUE", "DIRTY_SUSPENDED", None, None).unwrap_err();
    assert_eq!(
        stale.message,
        "@err(code=SHADOW_STATUS_MISMATCH,sym=src/a.rs:f,expected=TRUE,actual=DIRTY_SUSPENDED)"
    );
    assert!(!stale.message.contains(' '), "must contain zero natural-language phrases");

    let hash_err = verify_mcp_retrieval_shadow("src/a.rs:f", "TRUE", "TRUE", Some("h1"), Some("h2")).unwrap_err();
    assert_eq!(
        hash_err.message,
        "@err(code=SHADOW_HASH_MISMATCH,sym=src/a.rs:f,expected=h1,actual=h2)"
    );
    assert!(!hash_err.message.contains(' '));
}

#[test]
fn r22_0001_http_batch_cap_chunked_rejection_and_concurrency_cap() {
    use std::io::{Read, Write};
    let link: LinkFactory = Arc::new(|| {
        struct Dummy;
        impl CoreLink for Dummy {
            fn call(&mut self, _method: &str, _params: Value) -> Result<Value, RpcErr> {
                Ok(json!([]))
            }
        }
        Ok(Box::new(Dummy) as Box<dyn CoreLink>)
    });
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let link_clone = link.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten().take(4) {
            let local = stream.local_addr().ok();
            serve_connection(
                crate::tls::NetStream::Plain(stream),
                local,
                link_clone.clone(),
                "/mcp/secret".into(),
                None,
            );
        }
    });

    let send = |raw: &str| -> String {
        let mut s = std::net::TcpStream::connect(addr).unwrap();
        s.write_all(raw.as_bytes()).unwrap();
        s.shutdown(std::net::Shutdown::Write).unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).unwrap();
        out
    };

    // 1. Oversized batch (> MAX_HTTP_BATCH_SIZE) is rejected with 400 Bad Request
    let big_batch = Value::Array(
        (0..=MAX_HTTP_BATCH_SIZE)
            .map(|i| json!({"jsonrpc": "2.0", "id": i, "method": "tools/list"}))
            .collect(),
    )
    .to_string();
    let resp = send(&format!(
        "POST /mcp/secret HTTP/1.1\r\nHost: {addr}\r\nContent-Length: {}\r\n\r\n{big_batch}",
        big_batch.len()
    ));
    assert!(resp.starts_with("HTTP/1.1 400 Bad Request"), "{resp}");
    assert!(resp.contains("batch too large"), "{resp}");

    // 2. Transfer-Encoding: chunked is explicitly rejected (400 Bad Request)
    let chunked = send(&format!(
        "POST /mcp/secret HTTP/1.1\r\nHost: {addr}\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n"
    ));
    assert!(chunked.starts_with("HTTP/1.1 400 Bad Request"), "{chunked}");

    // 3. POST without Content-Length is rejected with 411 Length Required
    let no_len = send(&format!(
        "POST /mcp/secret HTTP/1.1\r\nHost: {addr}\r\n\r\n"
    ));
    assert!(no_len.starts_with("HTTP/1.1 411 Length Required"), "{no_len}");

    // 4. Empty batch [] is rejected with 400 Bad Request
    let empty_batch = send(&format!(
        "POST /mcp/secret HTTP/1.1\r\nHost: {addr}\r\nContent-Length: 2\r\n\r\n[]"
    ));
    assert!(empty_batch.starts_with("HTTP/1.1 400 Bad Request"), "{empty_batch}");

    // 5. Shared MAX_CONCURRENT_CALLS gate rejects tools/call when saturated
    let saturated = AtomicUsize::new(MAX_CONCURRENT_CALLS);
    let busy = handle_mcp_bounded(
        &link,
        &json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": {"name": "list_rituals", "arguments": {}}}),
        true,
        &saturated,
    )
    .unwrap();
    assert_eq!(busy["error"]["code"], -32000, "{busy}");
    assert_eq!(saturated.load(Ordering::SeqCst), MAX_CONCURRENT_CALLS);
}

#[test]
fn r22_0001_jwt_nbf_alg_pinning_and_clock_fail_closed() {
    use base64::Engine;
    let b64 = |bytes: &[u8]| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes);
    let kp = crate::keys::generate();
    let now = 1_800_000_000u64;
    let hs_key = "r22-test-hs256-key";
    unsafe { std::env::set_var("SUMMONR_TEST_R22_HS256", hs_key) };

    let make_eddsa = |claims: Value| -> String {
        let h = b64(br#"{"alg":"EdDSA","typ":"JWT"}"#);
        let p = b64(claims.to_string().as_bytes());
        let input = format!("{h}.{p}");
        let sig = kp.sign(b"", input.as_bytes());
        format!("{input}.{}", b64(&sig))
    };

    let eddsa_cfg = crate::util::McpAuthConfig {
        issuer: "https://idp.example.com".into(),
        audience: "https://summonr.internal/mcp".into(),
        authorization_servers: vec![],
        required_scopes: vec![],
        public_key: Some(kp.public().text()),
        hs256_secret_env: None,
        clock_skew_secs: 60,
    };

    // Non-u64 nbf (float, string, null) must fail closed
    for bad_nbf in [json!(9_999_999_999.5), json!("9999999999"), Value::Null] {
        let tok = make_eddsa(json!({
            "iss": "https://idp.example.com",
            "aud": "https://summonr.internal/mcp",
            "exp": now + 300,
            "nbf": bad_nbf,
        }));
        let err = verify_bearer_jwt(Some(&format!("Bearer {tok}")), &eddsa_cfg, now).unwrap_err();
        assert_eq!(err.0, "401 Unauthorized");
        assert_eq!(err.2, "invalid nbf claim");
    }

    // Ambiguous config with both EdDSA public_key and hs256_secret_env must fail closed
    let both_cfg = crate::util::McpAuthConfig {
        hs256_secret_env: Some("SUMMONR_TEST_R22_HS256".into()),
        ..eddsa_cfg.clone()
    };
    let h = b64(br#"{"alg":"HS256","typ":"JWT"}"#);
    let p = b64(
        json!({"iss":"https://idp.example.com","aud":"https://summonr.internal/mcp","exp":now+300})
            .to_string()
            .as_bytes(),
    );
    let input = format!("{h}.{p}");
    let sig = hmac_sha256(hs_key.as_bytes(), input.as_bytes());
    let hs_tok = format!("{input}.{}", b64(&sig));
    let err = verify_bearer_jwt(Some(&format!("Bearer {hs_tok}")), &both_cfg, now).unwrap_err();
    assert_eq!(err.0, "401 Unauthorized");
    assert_eq!(err.2, "ambiguous JWT algorithm configuration");

    // SystemTimeError must fail closed instead of defaulting to epoch 0
    let valid_tok = make_eddsa(json!({
        "iss": "https://idp.example.com",
        "aud": "https://summonr.internal/mcp",
        "exp": now + 300,
    }));
    let clock_err =
        verify_bearer_jwt_with_clock(Some(&format!("Bearer {valid_tok}")), &eddsa_cfg, Err(()))
            .unwrap_err();
    assert_eq!(clock_err.0, "500 Internal Server Error");
}

#[test]
fn r22_0001_token_rejects_symlink_and_world_readable() {
    use std::os::unix::fs::PermissionsExt;
    let p = paths();
    std::fs::create_dir_all(&p.config).unwrap();
    let decoy = p.config.join("decoy");
    std::fs::write(&decoy, "0123456789abcdef0123456789abcdef").unwrap();
    std::fs::set_permissions(&decoy, std::fs::Permissions::from_mode(0o600)).unwrap();

    // Symlink at mcp_token must be refused (O_NOFOLLOW)
    let tok_path = p.config.join("mcp_token");
    std::os::unix::fs::symlink(&decoy, &tok_path).unwrap();
    let err = token(&p).unwrap_err();
    assert!(
        err.contains("cannot be opened safely"),
        "expected O_NOFOLLOW rejection, got: {err}"
    );
    std::fs::remove_file(&tok_path).unwrap();

    // World-readable regular file must be refused via fstat
    std::fs::write(&tok_path, "0123456789abcdef0123456789abcdef").unwrap();
    std::fs::set_permissions(&tok_path, std::fs::Permissions::from_mode(0o644)).unwrap();
    let err = token(&p).unwrap_err();
    assert!(
        err.contains("readable by other users"),
        "expected mode rejection, got: {err}"
    );

    let _ = std::fs::remove_dir_all(p.state.parent().unwrap());
}

#[test]
fn r22_0001_call_tool_case_insensitive_forbidden_and_fail_closed_rituals_rpc() {
    let failing_link: LinkFactory = Arc::new(|| {
        struct FailingCore;
        impl CoreLink for FailingCore {
            fn call(&mut self, method: &str, _params: Value) -> Result<Value, RpcErr> {
                if method == "rituals" {
                    return Err(RpcErr::new("internal", 1, "core rituals unavailable"));
                }
                panic!("invoke must never be reached when rituals RPC fails");
            }
        }
        Ok(Box::new(FailingCore) as Box<dyn CoreLink>)
    });

    // Uppercase forbidden tool substring must be rejected before hitting core
    let err = call_tool(&failing_link, "ritual_GRANT_admin", &json!({})).unwrap_err();
    assert_eq!(err.code, "invalid_input");
    assert!(projected_ritual_tool(&json!({"ritual": "APPROVE_all"})).is_none());

    // Failing rituals RPC must fail closed rather than bypassing inputSchema validation
    let err = call_tool(&failing_link, "ritual_safe-one", &json!({"x": 1})).unwrap_err();
    assert_eq!(err.code, "internal");
}

#[test]
fn http_startup_banner_omits_secret_url_in_token_and_oauth_modes() {
    let token_path = std::path::Path::new("/var/lib/summonr/config/mcp_token");

    let token_banner = format_http_startup_banner("http", "127.0.0.1:7733", token_path, false);
    assert!(token_banner.contains("http://127.0.0.1:7733/mcp/<token>"));
    assert!(token_banner.contains("mcp_token"));
    assert!(token_banner.contains("omitted from stdout"));

    let oauth_banner = format_http_startup_banner("https", "0.0.0.0:7733", token_path, true);
    assert!(oauth_banner.contains("https://0.0.0.0:7733/mcp"));
    assert!(!oauth_banner.contains("/mcp/<token>"));
    assert!(!oauth_banner.contains("(and "));
}
