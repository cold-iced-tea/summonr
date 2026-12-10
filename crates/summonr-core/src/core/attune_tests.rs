//! Core-integrated attunement admission, evidence, provider output cap, and
//! context-window enforcement tests.

use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

fn canned_http_server<F>(handler: F) -> String
where
    F: Fn(&str, &str) -> (&'static str, String) + Send + 'static,
{
    use std::io::{BufRead, BufReader, Read, Write};
    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", server.local_addr().unwrap());
    std::thread::spawn(move || {
        for mut s in server.incoming().flatten() {
            let mut line = String::new();
            let mut r = BufReader::new(s.try_clone().unwrap());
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
            let mut body = vec![0u8; len];
            let _ = r.read_exact(&mut body);
            let body = String::from_utf8_lossy(&body);
            let (status, out) = handler(&line, &body);
            let _ = write!(
                s,
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{out}",
                out.len()
            );
        }
    });
    url
}

fn recording_server(
    status: &'static str,
    reply: Option<&'static str>,
) -> (String, Arc<Mutex<Vec<String>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    let url = canned_http_server(move |_, body| {
        let out = reply.map(String::from).unwrap_or_else(|| body.to_string());
        log.lock().unwrap().push(body.to_string());
        (status, out)
    });
    (url, seen)
}

fn attuned_text_ritual(
    name: &str,
    attunement: &str,
) -> (crate::store::test_support::TempDir, Arc<crate::core::Core>, Value) {
    let (url, _) = recording_server("200 OK", Some(
        r#"{"choices":[{"message":{"content":"hello"}}],"usage":{"prompt_tokens":10,"completion_tokens":2}}"#,
    ));
    let root = crate::store::test_support::TempDir::new("summonr-attune-admission");
    let paths = crate::util::Paths {
        config: root.join("config"),
        state: root.join("state"),
        runtime: root.join("run"),
    };
    std::fs::create_dir_all(&paths.config).unwrap();
    std::fs::write(paths.config.join("config.yaml"), format!(
        "providers:\n  {name}: {{url: '{url}', attunement: {attunement}}}\n",
    )).unwrap();
    let core = crate::core::Core::open(paths).unwrap();
    let ritual = root.join("test.json");
    std::fs::write(&ritual, json!({
        "ritual": name,
        "model": format!("{name}/m"),
        "mana": {"requests": 1, "time": "5s"},
        "steps": [{"id": "answer", "model": {"prompt": "hello"}}],
        "return": {"answer": "${steps.answer.output}"},
    }).to_string()).unwrap();
    (root, core, json!({"target": ritual}))
}

#[test]
fn schema_free_step_runs_on_schema_none() {
    let _principal = crate::core::principal::PrincipalGuard::enter(crate::core::principal::PrincipalId::Owner);
    let (_root, core, params) = attuned_text_ritual("attune-text-none", "{schema: none}");
    let preview = core.dispatch("rehearse", params.clone()).unwrap();
    assert_eq!(preview["attunement"], json!([{
        "step": "answer", "model": "attune-text-none/m",
        "attunement": {"schema": "none", "seed": null}, "problems": [],
    }]));
    let id = core.dispatch("invoke", params).unwrap()["summon"].clone();
    let run = core.dispatch("wait", json!({"summon": id, "timeout_ms": 6000})).unwrap();
    assert_eq!(run["outcome"], "returned", "{run}");
    assert_eq!(run["result"]["answer"], "hello");
}

#[test]
fn seed_on_ignored_provider_warns() {
    let _principal = crate::core::principal::PrincipalGuard::enter(crate::core::principal::PrincipalId::Owner);
    let (_root, core, mut params) = attuned_text_ritual(
        "attune-seed-warning", "{seed: honored, models: {m: {seed: ignored}}}",
    );
    let unseeded = core.dispatch("rehearse", params.clone()).unwrap();
    assert_eq!(unseeded["attunement"][0]["problems"], json!([]));
    params["settings"]["seed"] = json!("7");
    let preview = core.dispatch("rehearse", params.clone()).unwrap();
    let warning = "seed is not honored by provider `attune-seed-warning`";
    assert_eq!(preview["attunement"][0]["problems"], json!([warning]));
    assert!(preview["warnings"].as_array().unwrap().iter().any(|message| {
        message.as_str().is_some_and(|message| message.contains(warning))
    }), "{preview}");
    let id = core.dispatch("invoke", params).unwrap()["summon"].clone();
    let run = core.dispatch("wait", json!({"summon": id, "timeout_ms": 6000})).unwrap();
    assert_eq!(run["outcome"], "returned", "{run}");
    let events = core.dispatch("events", json!({"summon": id})).unwrap();
    let model = events.as_array().unwrap().iter()
        .find(|event| event["kind"] == "model").unwrap();
    assert_eq!(model["data"]["problems"], json!([warning]));
    assert_eq!(model["data"]["payload"]["seed"], 7);
}

#[test]
fn exec_evidence_records_attunement() {
    let _principal = crate::core::principal::PrincipalGuard::enter(crate::core::principal::PrincipalId::Owner);
    let (url, seen) = recording_server("200 OK", Some(
        r#"{"choices":[{"message":{"content":"{}"}}],"usage":{"prompt_tokens":10,"completion_tokens":2}}"#,
    ));
    let root = crate::store::test_support::TempDir::new("summonr-attune-evidence");
    let paths = crate::util::Paths {
        config: root.join("config"),
        state: root.join("state"),
        runtime: root.join("run"),
    };
    std::fs::create_dir_all(&paths.config).unwrap();
    std::fs::write(paths.config.join("config.yaml"), format!(
        "providers:\n  attune-evidence: {{url: '{url}', attunement: {{schema: enforced, models: {{m: {{schema: prompt}}}}}}}}\n",
    )).unwrap();
    let ritual = root.join("evidence.yaml");
    std::fs::write(&ritual, r#"
ritual: attune-evidence
model: attune-evidence/m
mana: {tokens: 500, requests: 2, time: 5s}
steps:
  - id: prompted
    model:
      prompt: hello
      schema: {type: object}
  - id: mock
    model: {name: mock/keyword, prompt: hello}
return: {answer: '${steps.prompted.output}'}
"#).unwrap();
    let core = crate::core::Core::open(paths).unwrap();
    let cassette = root.join("record.json");
    for mode in ["record", "replay"] {
        let id = core.dispatch("invoke", json!({"target": ritual, (mode): cassette}))
            .unwrap()["summon"].clone();
        let run = core.dispatch("wait", json!({"summon": id, "timeout_ms": 6000})).unwrap();
        assert_eq!(run["outcome"], "returned", "{run}");
        let events = core.dispatch("events", json!({"summon": id})).unwrap();
        let models = events.as_array().unwrap().iter()
            .filter(|event| event["kind"] == "model")
            .map(|event| &event["data"])
            .collect::<Vec<_>>();
        assert_eq!(models.len(), 2);
        assert_eq!(models[0]["attunement"], json!({"schema": "prompt", "seed": null}));
        assert_eq!(models[0]["schema_carried"], "prompt");
        assert_eq!(models[0]["structure"], "carried in the prompt by attunement, then checked");
        assert_eq!(models[1]["attunement"], "undeclared");
        assert_eq!(models[1]["schema_carried"], "none");
    }
    let sent = seen.lock().unwrap();
    assert_eq!(sent.len(), 1);
    let payload: Value = serde_json::from_str(&sent[0]).unwrap();
    assert!(payload.get("response_format").is_none());
    assert_eq!(payload["messages"][0]["content"], format!(
        "hello\n\nRespond with only a JSON object that matches this JSON Schema:\n{}",
        json!({"type": "object"}),
    ));
}

#[test]
fn provider_output_cap_is_previewed_sent_and_recorded() {
    let _principal = crate::core::principal::PrincipalGuard::enter(crate::core::principal::PrincipalId::Owner);
    let (url, seen) = recording_server("200 OK", Some(
        r#"{"choices":[{"message":{"content":"ok"}}],"usage":{"prompt_tokens":125,"completion_tokens":75}}"#,
    ));
    let root = crate::store::test_support::TempDir::new("summonr-provider-cap");
    let paths = crate::util::Paths {
        config: root.join("config"),
        state: root.join("state"),
        runtime: root.join("run"),
    };
    std::fs::create_dir_all(&paths.config).unwrap();
    std::fs::write(paths.config.join("config.yaml"), format!(
        "providers:\n  cap-test: {{kind: openai, url: '{url}', max_output_tokens: 1024}}\n",
    )).unwrap();
    let ritual = root.join("cap.yaml");
    std::fs::write(&ritual, r#"
ritual: cap-test
model: cap-test/test
mana: {tokens: 1200, requests: 2, time: 5s}
steps:
  - id: first
    model: {prompt: hello}
  - id: second
    model: {prompt: hello again}
return: {answer: '${steps.second.output}'}
"#).unwrap();
    let core = crate::core::Core::open(paths).unwrap();
    let params = json!({"target": ritual});
    let preview = core.dispatch("rehearse", params.clone()).unwrap();
    for site in preview["generation_caps"].as_array().unwrap() {
        assert_eq!(site["generation_cap"], 1024);
        assert_eq!(site["generation_cap_source"], "provider");
    }
    assert_eq!(preview["generation_caps"].as_array().unwrap().len(), 2);
    assert!(seen.lock().unwrap().is_empty());
    let id = core.dispatch("invoke", params).unwrap()["summon"].clone();
    let run = core.dispatch("wait", json!({"summon": id, "timeout_ms": 6000})).unwrap();
    assert_eq!(run["outcome"], "returned", "{run}");
    assert_eq!(run["tokens"], 400);
    let events = core.dispatch("events", json!({"summon": id})).unwrap();
    for kind in ["model.attempt", "model"] {
        let events = events.as_array().unwrap().iter()
            .filter(|event| event["kind"] == kind)
            .collect::<Vec<_>>();
        assert_eq!(events.len(), 2);
        for (event, (tokens, source)) in events.into_iter().zip([(1024, "provider"), (1000, "mana")]) {
            assert_eq!(event["data"]["payload"]["max_tokens"], tokens);
            let enforcement = &event["data"]["mana_enforcement"];
            assert_eq!(enforcement["generation_cap"], tokens);
            assert_eq!(enforcement["generation_cap_source"], source);
        }
    }
    let sent = seen.lock().unwrap();
    assert_eq!(sent.len(), 2);
    assert_eq!(serde_json::from_str::<Value>(&sent[0]).unwrap()["max_tokens"], 1024);
    assert_eq!(serde_json::from_str::<Value>(&sent[1]).unwrap()["max_tokens"], 1000);
}

/// Fake Ollama server serving `/api/show`, `/api/chat`, `/api/tags`, and `/api/version`.
fn fake_ollama_server(
    show_body: &'static str,
) -> (String, Arc<Mutex<Vec<Value>>>, Arc<std::sync::atomic::AtomicUsize>) {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let chat_bodies = Arc::new(Mutex::new(Vec::new()));
    let show_hits = Arc::new(AtomicUsize::new(0));
    let chat_out = chat_bodies.clone();
    let show_out = show_hits.clone();
    let url = canned_http_server(move |first_line, body| {
        let reply = if first_line.starts_with("POST /api/show") {
            show_out.fetch_add(1, Ordering::SeqCst);
            show_body.to_string()
        } else if first_line.starts_with("POST /api/chat") {
            if let Ok(parsed) = serde_json::from_str::<Value>(body) {
                chat_out.lock().unwrap().push(parsed);
            }
            r#"{"message":{"content":"{\"color\":\"blue\"}"},"done_reason":"stop","prompt_eval_count":10,"eval_count":4}"#.to_string()
        } else if first_line.starts_with("GET /api/tags") {
            r#"{"models":[{"name":"m","digest":"sha256:fake"}]}"#.to_string()
        } else if first_line.starts_with("GET /api/version") {
            r#"{"version":"0.6.0"}"#.to_string()
        } else {
            "{}".to_string()
        };
        ("200 OK", reply)
    });
    (url, chat_bodies, show_hits)
}

#[test]
fn ollama_context_window_learned_from_show_sent_as_num_ctx_and_refuses_oversize() {
    let _principal = crate::core::principal::PrincipalGuard::enter(crate::core::principal::PrincipalId::Owner);
    let (url, chat_bodies, show_hits) = fake_ollama_server(
        r#"{"model_info":{"qwen3.context_length":4096},"parameters":"num_ctx 512\n"}"#,
    );
    let root = crate::store::test_support::TempDir::new("summonr-ctx-ollama");
    let paths = crate::util::Paths {
        config: root.join("config"),
        state: root.join("state"),
        runtime: root.join("run"),
    };
    std::fs::create_dir_all(&paths.config).unwrap();
    std::fs::write(
        paths.config.join("config.yaml"),
        format!("providers:\n  ol-ctx: {{kind: ollama, url: '{url}'}}\n"),
    )
    .unwrap();
    let ritual = root.join("ctx.yaml");
    std::fs::write(
        &ritual,
        r#"
ritual: ctx-ollama
model: ol-ctx/m
inputs:
  text: {type: string}
mana: {requests: 2, time: 5s}
steps:
  - id: ask
    model:
      instructions: "reply"
      prompt: "${inputs.text}"
      settings: {max_tokens: 100}
return: {answer: "${steps.ask.output}"}
"#,
    )
    .unwrap();
    let core = crate::core::Core::open(paths).unwrap();
    core.dispatch("inscribe", json!({"path": ritual.to_str().unwrap()}))
        .unwrap();

    // 1. describe_ritual (contract) shows learned context window (min of 4096 and loaded num_ctx 512).
    let contract = core.dispatch("contract", json!({"name": "ctx-ollama"})).unwrap();
    assert_eq!(contract["model_sites"][0]["context_window"], 512, "{contract}");
    assert_eq!(contract["model_sites"][0]["context_window_source"], "ollama_show");

    // 2. preview_ritual (rehearse) shows learned context window.
    let preview = core
        .dispatch("rehearse", json!({"target": "ctx-ollama", "args": {"text": "hi"}}))
        .unwrap();
    assert_eq!(preview["context_windows"][0]["context_window"], 512, "{preview}");
    assert_eq!(preview["context_windows"][0]["context_window_source"], "ollama_show");
    assert!(chat_bodies.lock().unwrap().is_empty());

    // 3. Normal prompt fits: sends explicit `options.num_ctx: 512` to Ollama.
    let started = core
        .dispatch("invoke", json!({"target": "ctx-ollama", "args": {"text": "hello world"}}))
        .unwrap();
    let run = core
        .dispatch("wait", json!({"summon": started["summon"], "timeout_ms": 5000}))
        .unwrap();
    assert_eq!(run["outcome"], "returned", "{run}");
    {
        let chats = chat_bodies.lock().unwrap();
        assert_eq!(chats.len(), 1);
        assert_eq!(chats[0]["options"]["num_ctx"], 512, "{}", chats[0]);
    }

    // 4. Oversize prompt (1500 chars => ~500 tokens + 100 max_tokens = 600 > 512) is refused
    //    with a typed error and does NOT send a `/api/chat` request.
    let big = "a".repeat(1500);
    let started2 = core
        .dispatch("invoke", json!({"target": "ctx-ollama", "args": {"text": big}}))
        .unwrap();
    let run2 = core
        .dispatch("wait", json!({"summon": started2["summon"], "timeout_ms": 5000}))
        .unwrap();
    assert_eq!(run2["outcome"], "failed", "{run2}");
    assert_eq!(run2["requests"], 0, "must not consume request mana: {run2}");
    assert!(
        run2["error"]
            .as_str()
            .unwrap_or("")
            .contains("context_window_exceeded"),
        "{run2}"
    );
    assert_eq!(chat_bodies.lock().unwrap().len(), 1, "oversize prompt must not be sent");
    let events = core
        .dispatch("events", json!({"summon": started2["summon"]}))
        .unwrap();
    let refused = events
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["kind"] == "model.refused")
        .expect("model.refused event recorded");
    assert_eq!(refused["data"]["reason"], "context_window_exceeded", "{refused}");
    assert_eq!(refused["data"]["context_window"], 512);
    assert_eq!(refused["data"]["output_allowance"], 100);

    // 5. `attune.probe` observes the context window and includes it in the suggestion YAML.
    let attune = core
        .dispatch("attune.probe", json!({"model": "ol-ctx/m"}))
        .unwrap();
    assert_eq!(attune["context_window"], 512, "{attune}");
    let ctx_cap = attune["capabilities"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == "context")
        .expect("context capability present");
    assert_eq!(ctx_cap["observed"], "512");
    assert!(
        attune["suggestion"].as_str().unwrap_or("").contains("context: 512"),
        "{attune}"
    );
    assert!(show_hits.load(std::sync::atomic::Ordering::SeqCst) >= 1);
}

#[test]
fn ollama_context_window_uses_model_info_context_length_when_no_num_ctx_parameter() {
    let _principal = crate::core::principal::PrincipalGuard::enter(crate::core::principal::PrincipalId::Owner);
    let (url, chat_bodies, _) = fake_ollama_server(
        r#"{"model_info":{"llama.context_length":8192}}"#,
    );
    let root = crate::store::test_support::TempDir::new("summonr-ctx-ollama-info");
    let paths = crate::util::Paths {
        config: root.join("config"),
        state: root.join("state"),
        runtime: root.join("run"),
    };
    std::fs::create_dir_all(&paths.config).unwrap();
    std::fs::write(
        paths.config.join("config.yaml"),
        format!("providers:\n  ol-info: {{kind: ollama, url: '{url}'}}\n"),
    )
    .unwrap();
    let ritual = root.join("r.yaml");
    std::fs::write(
        &ritual,
        r#"
ritual: ctx-ollama-info
model: ol-info/m
mana: {requests: 1, time: 5s}
steps:
  - id: ask
    model: {prompt: "hi"}
return: {answer: "${steps.ask.output}"}
"#,
    )
    .unwrap();
    let core = crate::core::Core::open(paths).unwrap();
    let started = core.dispatch("invoke", json!({"target": ritual})).unwrap();
    let run = core
        .dispatch("wait", json!({"summon": started["summon"], "timeout_ms": 5000}))
        .unwrap();
    assert_eq!(run["outcome"], "returned", "{run}");
    let chats = chat_bodies.lock().unwrap();
    assert_eq!(chats.len(), 1);
    // A short prompt asks for Ollama's default, not the whole 8192 window.
    assert_eq!(chats[0]["options"]["num_ctx"], 4096, "{}", chats[0]);
}

#[test]
fn non_ollama_provider_configured_context_window_is_shown_and_enforced() {
    let _principal = crate::core::principal::PrincipalGuard::enter(crate::core::principal::PrincipalId::Owner);
    let (url, seen) = recording_server(
        "200 OK",
        Some(r#"{"choices":[{"message":{"content":"ok"}}],"usage":{"prompt_tokens":10,"completion_tokens":2}}"#),
    );
    let root = crate::store::test_support::TempDir::new("summonr-ctx-openai");
    let paths = crate::util::Paths {
        config: root.join("config"),
        state: root.join("state"),
        runtime: root.join("run"),
    };
    std::fs::create_dir_all(&paths.config).unwrap();
    std::fs::write(
        paths.config.join("config.yaml"),
        format!(
            "providers:\n  oa-ctx:\n    kind: openai\n    url: '{url}'\n    context:\n      m: 256\n"
        ),
    )
    .unwrap();
    let ritual = root.join("oa.yaml");
    std::fs::write(
        &ritual,
        r#"
ritual: ctx-oa
model: oa-ctx/m
inputs:
  text: {type: string}
mana: {requests: 1, time: 5s}
steps:
  - id: ask
    model:
      prompt: "${inputs.text}"
      settings: {max_tokens: 64}
return: {answer: "${steps.ask.output}"}
"#,
    )
    .unwrap();
    let core = crate::core::Core::open(paths).unwrap();
    core.dispatch("inscribe", json!({"path": ritual.to_str().unwrap()}))
        .unwrap();

    let contract = core.dispatch("contract", json!({"name": "ctx-oa"})).unwrap();
    assert_eq!(contract["model_sites"][0]["context_window"], 256, "{contract}");
    assert_eq!(contract["model_sites"][0]["context_window_source"], "provider_config");

    let preview = core
        .dispatch("rehearse", json!({"target": "ctx-oa", "args": {"text": "hi"}}))
        .unwrap();
    assert_eq!(preview["context_windows"][0]["context_window"], 256, "{preview}");
    assert_eq!(preview["context_windows"][0]["context_window_source"], "provider_config");

    // Oversize prompt (700 chars => 234 tokens + 64 max_tokens = 298 > 256) refused without HTTP request.
    let started = core
        .dispatch("invoke", json!({"target": "ctx-oa", "args": {"text": "x".repeat(700)}}))
        .unwrap();
    let run = core
        .dispatch("wait", json!({"summon": started["summon"], "timeout_ms": 5000}))
        .unwrap();
    assert_eq!(run["outcome"], "failed", "{run}");
    assert!(
        run["error"]
            .as_str()
            .unwrap_or("")
            .contains("context_window_exceeded"),
        "{run}"
    );
    assert!(seen.lock().unwrap().is_empty(), "must not send HTTP request on oversize prompt");

    // Small prompt fits and succeeds.
    let started2 = core
        .dispatch("invoke", json!({"target": "ctx-oa", "args": {"text": "short"}}))
        .unwrap();
    let run2 = core
        .dispatch("wait", json!({"summon": started2["summon"], "timeout_ms": 5000}))
        .unwrap();
    assert_eq!(run2["outcome"], "returned", "{run2}");
    assert_eq!(seen.lock().unwrap().len(), 1);
}
