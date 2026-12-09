use crate::{ipc_frame, window_design::WindowDesign};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashSet, VecDeque},
    ffi::OsString,
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

pub fn binary() -> OsString {
    std::env::var_os("SUMMONR_BIN").unwrap_or_else(|| "summonr".into())
}

pub fn command(args: &[String]) -> Result<Value, String> {
    let output = Command::new(binary())
        .args(args)
        .arg("--json")
        .output()
        .map_err(|e| format!("Cannot launch summonr: {e}"))?;
    let v: Value = serde_json::from_slice(&output.stdout).map_err(|_| {
        format!(
            "Summonr command failed: {}",
            String::from_utf8_lossy(&output.stderr)
        )
    })?;
    if !output.status.success() || v["ok"] != true {
        return Err(v["error"]["message"]
            .as_str()
            .unwrap_or("Command failed")
            .into());
    }
    Ok(v["data"].clone())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CoreStatus {
    pub socket: PathBuf,
    pub config_dir: Option<PathBuf>,
}

pub fn parse_core_status(status: &Value) -> Result<CoreStatus, String> {
    let socket = status["socket"]
        .as_str()
        .map(PathBuf::from)
        .ok_or_else(|| "Missing core socket path".to_owned())?;
    let config_dir = status["config_path"]
        .as_str()
        .map(Path::new)
        .and_then(Path::parent)
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf);
    Ok(CoreStatus { socket, config_dir })
}

pub fn core_status() -> Result<CoreStatus, String> {
    let status = command(&["core".into(), "status".into()])?;
    parse_core_status(&status)
}

pub fn realm_path(config_dir: &Path) -> PathBuf {
    config_dir.join("realm.yaml")
}

pub fn socket() -> Result<PathBuf, String> {
    core_status().map(|s| s.socket)
}

struct Reader(UnixStream);
impl Reader {
    fn connect(path: &Path) -> Result<Self, String> {
        let s = UnixStream::connect(path).map_err(|e| format!("Core offline · {e}"))?;
        let timeout = Some(Duration::from_secs(3));
        s.set_read_timeout(timeout)
            .and_then(|_| s.set_write_timeout(timeout))
            .map_err(|e| e.to_string())?;
        Ok(Self(s))
    }
    fn call(&mut self, method: &str, params: Value) -> Result<Value, String> {
        ipc_frame::write_frame(
            &mut self.0,
            &json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}),
        )
        .map_err(|e| e.to_string())?;
        let mut v = ipc_frame::read_frame(&mut self.0)
            .map_err(|e| e.to_string())?
            .ok_or("Core disconnected")?;
        if let Some(err) = v.get("error") {
            return Err(err["message"]
                .as_str()
                .unwrap_or("Core request failed")
                .into());
        }
        Ok(v["result"].take())
    }
}

#[derive(Clone, Default)]
pub struct Item {
    pub held: bool,
    pub started: Option<i64>,
    pub duration_ms: Option<i64>,
    pub requests: Option<u64>,
    pub id: String,
    pub name: String,
    pub status: String,
}
#[derive(Clone, Default)]
pub struct Board {
    pub active: u64,
    pub held: u64,
    pub items: Vec<Item>,
}

impl Board {
    pub fn filtered(&self, query: &str) -> Vec<&Item> {
        let query = query.trim().to_lowercase();
        if query.is_empty() {
            return self.items.iter().collect();
        }
        self.items
            .iter()
            .filter(|item| {
                let name = item.name.to_lowercase();
                let id = item.id.to_lowercase();
                query.split_whitespace().all(|term| {
                    name.contains(term)
                        || id.starts_with(term)
                        || item.status.eq_ignore_ascii_case(term)
                        || (term == "held" && item.held)
                })
            })
            .collect()
    }
}

pub fn board(path: &Path) -> Result<Board, String> {
    let mut rpc = Reader::connect(path)?;
    let status = rpc.call("ping", json!({}))?;
    let pending = if status["petitions"].as_u64().unwrap_or(0) > 0 {
        rpc.call("petitions", json!({"status":"pending"}))?
    } else {
        Value::Null
    };
    let mut items = Vec::new();
    let mut seen = HashSet::new();
    for (method, params) in [
        ("list", json!({"scope":"active","limit":1000})),
        ("rite_list", json!({})),
        ("list", json!({"scope":"ended","limit":1000})),
    ] {
        let list = rpc.call(method, params)?;
        for r in list.as_array().ok_or("Invalid run list")? {
            let id = r["id"].as_str().ok_or("Missing run ID")?;
            if seen.insert(id.to_owned()) {
                let started = r["started"].as_i64();
                items.push(Item {
                    held: pending.as_array().into_iter().flatten().any(|p| {
                        p["summon"] == id
                            || (p["operation"] == "rite.gate" && p["arguments"]["rite"] == id)
                    }) || r["status"] == "pending_owner",
                    started,
                    duration_ms: started
                        .zip(r["ended"].as_i64())
                        .map(|(start, end)| end.saturating_sub(start).max(0)),
                    requests: r["requests"].as_u64(),
                    id: id.into(),
                    name: r["ritual"]
                        .as_str()
                        .or(r["name"].as_str())
                        .unwrap_or(id)
                        .into(),
                    status: r["outcome"]
                        .as_str()
                        .or(r["status"].as_str())
                        .unwrap_or("")
                        .into(),
                });
            }
        }
    }
    Ok(Board {
        active: status["active"].as_u64().unwrap_or(0),
        held: status["petitions"].as_u64().unwrap_or(0),
        items,
    })
}

#[derive(Clone)]
pub struct TraceRow {
    pub position: String,
    pub clock: String,
    pub text: String,
    pub current: bool,
}

#[derive(Clone, Default)]
pub struct Monitor {
    pub seal: crate::seal::Seal,
    pub questions: Vec<(String, String)>,
    pub design: WindowDesign,
    pub name: String,
    pub state: String,
    pub lines: VecDeque<TraceRow>,
    pub waiting: bool,
    pub result: String,
    pub run_error: Option<String>,
    pub last_step: Option<String>,
    pub more_events: bool,
    pub hash: String,
    pub record: Value,
    pub opening: Vec<String>,
    started: Option<i64>,
    metadata_at: Option<std::time::Instant>,
    after: i64,
}
impl Monitor {
    pub fn refresh(&mut self, path: &Path, id: &str) -> Result<(), String> {
        let mut rpc = Reader::connect(path)?;
        if !id.starts_with("rite-")
            && self
                .metadata_at
                .is_some_and(|t| t.elapsed() < Duration::from_secs(1))
        {
            return self.read_events(id, |method, params| rpc.call(method, params));
        }
        self.read(id, |method, params| rpc.call(method, params))?;
        self.metadata_at = Some(std::time::Instant::now());
        Ok(())
    }

    fn read(
        &mut self,
        id: &str,
        mut call: impl FnMut(&str, Value) -> Result<Value, String>,
    ) -> Result<(), String> {
        if id.starts_with("rite-") {
            let r = call("rite_show", json!({"rite":id}))?;
            self.design = design(&r)?;
            self.name = r["name"].as_str().unwrap_or(id).into();
            self.state = r["status"].as_str().unwrap_or("").into();
            self.questions = r["stages"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|s| s["gate_status"] == "pending_owner")
                .filter_map(|s| s["stage"].as_str())
                .map(|stage| (stage.into(), format!("Accept stage {stage}?")))
                .collect();
            self.waiting = !self.questions.is_empty();
            // Rites expose their receipts as stage outputs.
            self.record["result"] = r["stages"]
                .as_array()
                .into_iter()
                .flatten()
                .rev()
                .find_map(|stage| stage.get("output").filter(|v| !v.is_null()))
                .cloned()
                .unwrap_or(Value::Null);
            self.result = if self.record["result"].is_null() {
                String::new()
            } else {
                self.record["result"].to_string()
            };
            self.lines = r["stages"]
                .as_array()
                .ok_or("Missing rite stages")?
                .iter()
                .enumerate()
                .map(|(i, s)| TraceRow {
                    position: format!("{:02X}", i),
                    clock: s["gate_status"].as_str().unwrap_or("").into(),
                    text: format!(
                        "{}   {}",
                        s["stage"].as_str().unwrap_or(""),
                        s["status"].as_str().unwrap_or("")
                    ),
                    current: matches!(s["status"].as_str(), Some("running"))
                        || s["gate_status"] == "pending_owner",
                })
                .collect();
        } else {
            let r = call("get", json!({"summon":id,"brief":true}))?;
            let hash = r["hash"].as_str().ok_or("Missing ritual hash")?;
            self.name = r["ritual"].as_str().ok_or("Missing ritual name")?.into();
            if self.hash != hash {
                let saved = call(
                    "ritual_read",
                    json!({"name":self.name,"version":r["version"]}),
                )?;
                if saved["hash"] != hash {
                    return Err("Saved ritual hash differs from run record".into());
                }
                self.design = design(&saved["definition"])?;
                self.seal.layout(&saved["definition"]["steps"]);
                self.hash = hash.into();
            }
            self.waiting = r["petitions"]
                .as_array()
                .is_some_and(|ps| ps.iter().any(|p| p["status"] == "pending"));
            self.questions.clear();
            if self.waiting {
                let pending = call("petitions", json!({"status":"pending"}))?;
                for p in pending.as_array().into_iter().flatten().filter(|p| {
                    r["petitions"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .any(|entry| entry["id"] == p["id"])
                }) {
                    let step = if p["summon"] == id {
                        p["step"].as_str().unwrap_or("")
                    } else {
                        ""
                    };
                    self.questions.push((
                        step.into(),
                        match (p["operation"].as_str(), p["arguments"]["path"].as_str()) {
                            (Some("file.write_text"), Some(path)) => {
                                format!("Review file write: {path}")
                            }
                            (Some("authority.grant"), _) => {
                                "Review a request for standing permission".into()
                            }
                            (Some(op), _) => format!("Review requested action: {op}"),
                            _ => "Review requested action".into(),
                        },
                    ));
                }
            }
            self.state = r["outcome"]
                .as_str()
                .or(r["status"].as_str())
                .unwrap_or("")
                .into();
            self.run_error = r["error"].as_str().map(str::to_owned);
            self.result = if let Some(error) = &self.run_error {
                error.clone()
            } else if !r["result"].is_null() {
                r["result"].to_string()
            } else {
                String::new()
            };
            self.started = r["started"].as_i64();
            self.record = r;
            self.read_events(id, call)?;
        }
        Ok(())
    }
    fn read_events(
        &mut self,
        id: &str,
        mut call: impl FnMut(&str, Value) -> Result<Value, String>,
    ) -> Result<(), String> {
        let page = call(
            "events",
            json!({"summon":id,"after":self.after,"limit":256,"slim":true}),
        )?;
        let events = page.as_array().ok_or("Invalid run ledger")?;
        self.more_events = events.len() == 256;
        for e in events {
            if self.opening.len() < 256 {
                self.opening.push(
                    format!(
                        "{} {}",
                        e["kind"].as_str().unwrap_or("event"),
                        e["step"].as_str().unwrap_or("")
                    )
                    .trim_end()
                    .to_owned(),
                );
            }
            if let Some(step) = e["step"].as_str() {
                self.seal.observe(step, e["text"].as_str().unwrap_or(""));
                self.last_step = Some(format!("{}   {}", step, e["text"].as_str().unwrap_or("")));
            }
            self.after = e["seq"].as_i64().ok_or("Missing event sequence")?;
            if let Some(prev) = self.lines.front_mut() {
                prev.current = false;
            }
            let elapsed = e["ts"]
                .as_i64()
                .zip(self.started)
                .map(|(ts, start)| {
                    let seconds = ts.saturating_sub(start).max(0) / 1000;
                    format!("{:02}:{:02}", seconds / 60, seconds % 60)
                })
                .unwrap_or_default();
            self.lines.push_front(TraceRow {
                position: format!("{:03X}", self.after),
                clock: elapsed,
                text: e["text"].as_str().unwrap_or("").into(),
                current: true,
            });
            if self.lines.len() > 64 {
                self.lines.pop_back();
            }
        }
        Ok(())
    }
}
pub fn result_summary(result: &Value) -> Vec<String> {
    let mut summary = Vec::new();
    if let Some(verdict) = result["verdict"].as_str().filter(|s| !s.trim().is_empty()) {
        let verdict: String = verdict.chars().take(80).collect();
        summary.push(format!("Verdict: {}", verdict.replace('_', " ")));
    }
    for (key, label) in [("raw", "Raw gold"), ("after_gather", "Gathered gold")] {
        if let Some(hit) = result[key]["gold_hit"].as_u64() {
            let score = result[key]["gold_total"]
                .as_u64()
                .map_or_else(|| hit.to_string(), |total| format!("{hit}/{total}"));
            summary.push(format!("{label}: {score}"));
        }
    }
    for key in ["findings", "confirmed", "dismissed"] {
        if let Some(count) = result[key]
            .as_u64()
            .or_else(|| result[key].as_array().map(|items| items.len() as u64))
        {
            summary.push(format!("{count} {key}"));
        }
    }
    summary
}

pub fn child_progress(children: &Value) -> Option<String> {
    let children = children.as_array().filter(|rows| !rows.is_empty())?;
    let mut counts = BTreeMap::new();
    for child in children {
        let status = child["outcome"]
            .as_str()
            .or_else(|| child["status"].as_str())
            .or_else(|| {
                child
                    .get("outcome")
                    .filter(|v| v.is_null())
                    .map(|_| "running")
            })
            .unwrap_or("unknown");
        *counts.entry(status).or_insert(0usize) += 1;
    }
    Some(format!(
        "{} children · {}",
        children.len(),
        counts
            .into_iter()
            .map(|(status, count)| format!("{count} {status}"))
            .collect::<Vec<_>>()
            .join(" · ")
    ))
}

fn design(r: &Value) -> Result<WindowDesign, String> {
    match r.get("window") {
        Some(v) => serde_json::from_value(v.clone()).map_err(|e| e.to_string()),
        None => Ok(WindowDesign::default()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directory_matches_terms_in_order_without_renumbering_gaps() {
        let board = Board {
            items: vec![
                Item {
                    id: "s-ab123".into(),
                    name: "Bughunt-bench".into(),
                    status: "returned".into(),
                    ..Item::default()
                },
                Item {
                    id: "s-cd456".into(),
                    name: "bughunt-hunt".into(),
                    status: "running".into(),
                    held: true,
                    ..Item::default()
                },
                Item {
                    id: "s-ef789".into(),
                    name: "commit-work".into(),
                    status: "invalid".into(),
                    ..Item::default()
                },
            ],
            ..Board::default()
        };
        let ids = |query| {
            board
                .filtered(query)
                .into_iter()
                .map(|item| item.id.as_str())
                .collect::<Vec<_>>()
        };
        assert_eq!(ids("   "), ["s-ab123", "s-cd456", "s-ef789"]);
        assert_eq!(ids("BUGHUNT returned"), ["s-ab123"]);
        assert_eq!(ids("s-CD running held"), ["s-cd456"]);
        assert_eq!(ids("invalid"), ["s-ef789"]);
        assert!(ids("456").is_empty());
    }

    #[test]
    fn structured_results_accept_counts_and_lists_and_ignore_unrelated_fields() {
        assert_eq!(
            result_summary(&json!({
                "raw":{"gold_hit":2,"gold_total":3},
                "after_gather":{"gold_hit":1},
                "findings":[{},{}],
                "confirmed":0,"dismissed":1,
                "verdict":"verified_fix"
            })),
            [
                "Verdict: verified fix",
                "Raw gold: 2/3",
                "Gathered gold: 1",
                "2 findings",
                "0 confirmed",
                "1 dismissed"
            ]
        );
        assert!(
            result_summary(&json!({"findings":true,"verdict":3,"raw":{"gold_hit":-1}})).is_empty()
        );
    }

    #[test]
    fn child_counts_support_brief_and_older_records() {
        assert_eq!(child_progress(&Value::Null), None);
        assert_eq!(
            child_progress(&json!([
                {"outcome":"returned"},{"outcome":null},{"status":"running"},{"id":"unknown"}
            ]))
            .as_deref(),
            Some("4 children · 1 returned · 2 running · 1 unknown")
        );
    }

    #[test]
    fn monitor_reads_the_recorded_version_and_tracks_its_event_cursor() {
        let mut replies = [
                (
                    "get",
                    json!({"summon":"s-one","brief":true}),
                    json!({"ritual":"batch","version":2,"hash":"pinned","outcome":"returned","result":{"pass":false}}),
                ),
                (
                    "ritual_read",
                    json!({"name":"batch","version":2}),
                    json!({"hash":"pinned","definition":{"window":{"title":"Batch gate"}}}),
                ),
                (
                    "events",
                    json!({"summon":"s-one","after":0,"limit":256,"slim":true}),
                    json!([{"seq":1,"step":"gate","text":"checked"},{"seq":2,"text":"returned"}]),
                ),
            ].into_iter();
        let mut m = Monitor::default();
        m.read("s-one", |method, params| {
            let (expected_method, expected_params, result) = replies.next().unwrap();
            assert_eq!(method, expected_method);
            assert_eq!(params, expected_params);
            Ok(result)
        })
        .unwrap();
        assert_eq!(replies.count(), 0);
        assert_eq!(
            (m.after, m.design.title.as_str(), m.result.as_str()),
            (2, "Batch gate", r#"{"pass":false}"#)
        );
        assert_eq!(m.last_step.as_deref(), Some("gate   checked"));
        assert!(!m.more_events);
        assert_eq!(m.lines.front().unwrap().position, "002");
        assert!(m.lines.front().unwrap().current);
    }

    #[test]
    fn core_status_exposes_config_dir_and_realm_path() {
        let parsed = parse_core_status(&json!({
            "socket": "/tmp/summonr-test/run/core.sock",
            "config_path": "/tmp/summonr-test/config/config.yaml",
        }))
        .unwrap();
        assert_eq!(parsed.socket, PathBuf::from("/tmp/summonr-test/run/core.sock"));
        let config_dir = parsed.config_dir.expect("config_dir must be present");
        assert_eq!(config_dir, PathBuf::from("/tmp/summonr-test/config"));
        assert_eq!(
            realm_path(&config_dir),
            PathBuf::from("/tmp/summonr-test/config/realm.yaml")
        );

        let without_cfg = parse_core_status(&json!({
            "socket": "/tmp/summonr-test/run/core.sock",
        }))
        .unwrap();
        assert_eq!(without_cfg.config_dir, None);
    }

    #[test]
    fn nucleus_rpc_calls_are_identical_with_and_without_realm_file() {
        let dir = std::env::temp_dir().join(format!(
            "summonr-realm-rpc-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let realm_file = realm_path(&dir);

        let run_poll = |watcher: &mut crate::realm::RealmWatcher| -> (
            crate::realm::RealmLoad,
            Vec<(String, Value)>,
        ) {
            let mut calls = Vec::new();
            let (loaded, snap) = poll_nucleus_with(watcher, Some(&realm_file), |method, params| {
                calls.push((method.to_owned(), params));
                Ok(match method {
                    "ping" => json!({"active": 0, "ended": 0, "petitions": 0}),
                    "chain_head" => json!({"seq": 0, "count": 0, "hash": ""}),
                    _ => json!([]),
                })
            });
            assert_eq!(snap.unwrap().active_count, 0);
            (loaded, calls)
        };

        let mut watcher = crate::realm::RealmWatcher::default();
        let (loaded_without, without_realm) = run_poll(&mut watcher);
        assert!(loaded_without.realm.is_none());

        std::fs::write(
            &realm_file,
            "realm: Hearth\ndaemons:\n  - name: Bram\n    twin: tends\n    familiar: bram-realm-slug\n    motif: [\"  ╱^╲  \", \" ▄███▄ \", \"  ▀█▀  \"]\n    accent: \"#d8a478\"\nadversaries:\n  - name: Wraith\n    twin: probes\n    familiar: wraith-realm-slug\n",
        )
        .unwrap();
        let (loaded_with, with_realm) = run_poll(&mut watcher);
        assert!(loaded_with.realm.is_some());

        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(without_realm, with_realm);
        assert!(!without_realm.is_empty());
        for (method, params) in &with_realm {
            let serialized = format!("{method} {params}");
            assert!(!serialized.contains("bram-realm-slug"));
            assert!(!serialized.contains("wraith-realm-slug"));
            assert!(!serialized.contains("Hearth"));
        }
    }

    #[test]
    fn refused_or_unavailable_possession_list_gives_no_possessions_and_no_error() {
        for err_msg in ["unknown method: possession_list", "permission denied"] {
            let snap = nucleus_with(|method, _| match method {
                "ping" => Ok(json!({"active": 0, "ended": 0, "petitions": 0})),
                "chain_head" => Ok(json!({"seq": 0, "count": 0, "hash": ""})),
                "possession_list" => Err(err_msg.to_owned()),
                _ => Ok(json!([])),
            })
            .expect("possession_list failure must not fail nucleus poll");
            assert!(snap.possessions.is_empty());
        }
    }

    #[test]
    fn possession_list_keeps_only_live_entries_and_program_basename() {
        let snap = nucleus_with(|method, _| match method {
            "ping" => Ok(json!({"active": 0, "ended": 0, "petitions": 0})),
            "chain_head" => Ok(json!({"seq": 0, "count": 0, "hash": ""})),
            "possession_list" => Ok(json!([
                {
                    "id": "po-live-argv",
                    "familiar": "bram",
                    "os_user": "agent-bram",
                    "argv": ["/usr/bin/agy", "--continue", "--secret", "token"],
                    "pid": 4242,
                    "started_ms": 1_700_000_000_000i64,
                    "ended_ms": null
                },
                {
                    "id": "po-live-cmd",
                    "familiar": "cinder",
                    "command": "/usr/bin/agy --continue",
                    "pid": 4243,
                    "started_ms": 1_700_000_000_100i64,
                    "ended_ms": null
                },
                {
                    "id": "po-ended",
                    "familiar": "dusk",
                    "argv": ["/usr/local/bin/claude", "-c"],
                    "pid": 4244,
                    "started_ms": 1_700_000_000_200i64,
                    "ended_ms": 1_700_000_001_000i64
                }
            ])),
            _ => Ok(json!([])),
        })
        .unwrap();
        assert_eq!(
            snap.possessions,
            vec![
                NucleusPossession {
                    familiar: "bram".into(),
                    program: "agy".into(),
                    started_ms: 1_700_000_000_000,
                },
                NucleusPossession {
                    familiar: "cinder".into(),
                    program: "agy".into(),
                    started_ms: 1_700_000_000_100,
                },
            ]
        );
    }

    #[test]
    fn nucleus_parses_witness_compare_and_petition_held_by() {
        let snap = nucleus_with(|method, params| {
            Ok(match method {
                "ping" => json!({"active": 1, "ended": 12, "petitions": 1}),
                "chain_head" => json!({"seq": 466, "count": 466, "hash": "abcdef1234567890"}),
                "petitions" => json!([{
                    "id": "p-0193",
                    "summon": "s-1b1f",
                    "step": "land",
                    "operation": "file.write_text",
                    "arguments": {"path": "src/charter.rs"},
                    "familiar": "familiar:andromalius",
                    "held_by": ["floor", "step"],
                    "created": 12345
                }]),
                "witness_compare" => {
                    assert_eq!(params, json!({"live": false}));
                    json!({
                        "ok": true,
                        "witnesses": 1,
                        "conflicts": [],
                        "observations": [
                            {"label": "circle", "seq": 466, "hash": "abcdef1234567890", "merkle_root": null, "valid": true},
                            {"label": "local", "seq": 466, "hash": "abcdef1234567890", "merkle_root": "root123", "valid": true}
                        ]
                    })
                }
                _ => json!([]),
            })
        })
        .unwrap();

        assert_eq!(snap.witnesses.len(), 1);
        assert_eq!(snap.witnesses[0].name, "circle");
        assert_eq!(snap.witnesses[0].seq, 466);
        assert!(snap.witnesses[0].valid);
        assert_eq!(snap.witnesses[0].forks, 0);

        assert_eq!(snap.petitions.len(), 1);
        assert_eq!(snap.petitions[0].id, "p-0193");
        assert_eq!(snap.petitions[0].held_by, vec!["floor", "step"]);

        // A witness peer literally named "local" with `local: false` (or non-local merkle_root) is preserved.
        let snap_named_local = nucleus_with(|method, _| {
            Ok(match method {
                "ping" => json!({"active": 0, "ended": 0, "petitions": 0}),
                "chain_head" => json!({"seq": 10, "count": 10, "hash": "abc"}),
                "witness_compare" => json!({
                    "ok": true,
                    "witnesses": 1,
                    "conflicts": [],
                    "observations": [
                        {"label": "local", "seq": 10, "hash": "abc", "merkle_root": null, "local": false, "valid": true},
                        {"label": "local", "seq": 10, "hash": "abc", "merkle_root": "root", "local": true, "valid": true}
                    ]
                }),
                _ => json!([]),
            })
        })
        .unwrap();
        assert_eq!(snap_named_local.witnesses.len(), 1);
        assert_eq!(snap_named_local.witnesses[0].name, "local");
    }
}

#[derive(Clone)]
pub struct OrbitRun {
    pub id: String,
    pub ritual: String,
    pub start: i64,
    pub end: Option<i64>,
    pub state: String,
    pub petitions: Vec<(i64, Option<i64>, String)>,
}

pub fn orbit_history(path: &Path) -> Result<Vec<OrbitRun>, String> {
    let mut rpc = Reader::connect(path)?;
    let mut runs = std::collections::BTreeMap::new();
    for scope in ["active", "ended"] {
        let rows = rpc.call("list", json!({"scope": scope, "limit":1000}))?;
        for row in rows.as_array().ok_or("Invalid run history")? {
            if !row["parent"].is_null() {
                continue;
            }
            let id = row["id"].as_str().ok_or("Missing run ID")?;
            runs.insert(
                id.to_owned(),
                OrbitRun {
                    id: id.into(),
                    ritual: row["ritual"].as_str().ok_or("Missing ritual")?.into(),
                    start: row["started"].as_i64().ok_or("Missing run start")?,
                    end: row["ended"].as_i64(),
                    state: row["outcome"].as_str().unwrap_or("running").into(),
                    petitions: Vec::new(),
                },
            );
        }
    }
    let petitions = rpc.call("petitions", json!({"status":"all"}))?;
    for p in petitions.as_array().ok_or("Invalid petition history")? {
        if let Some(run) = p["summon"].as_str().and_then(|id| runs.get_mut(id))
            && let Some(created) = p["created"].as_i64()
        {
            run.petitions.push((
                created,
                p["decided"].as_i64(),
                p["operation"].as_str().unwrap_or("petition").into(),
            ));
        }
    }
    let mut runs: Vec<_> = runs.into_values().collect();
    runs.sort_by_key(|r| r.start);
    Ok(runs)
}

pub fn request(socket: &Path, method: &str, params: Value) -> Result<Value, String> {
    Reader::connect(socket)?.call(method, params)
}

/// Assays reply once all cases finish. The core enforces the runs' own time limits.
pub fn run_assay(socket: &Path, params: Value) -> Result<Value, String> {
    let mut rpc = Reader::connect(socket)?;
    rpc.0.set_read_timeout(None).map_err(|e| e.to_string())?;
    rpc.call("assay", params)
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct FamiliarRecord {
    pub name: String,
    pub kind: String,
    pub created: i64,
    pub revoked: Option<i64>,
    pub allowed: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct NucleusRun {
    pub id: String,
    pub ritual: String,
    pub familiar: Option<String>,
    pub parent: Option<String>,
    pub outcome: Option<String>,
    pub status: String,
    pub started: i64,
    pub ended: Option<i64>,
    pub tokens: u64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct NucleusPetition {
    pub id: String,
    pub summon: String,
    pub step: String,
    pub operation: String,
    pub target: String,
    pub familiar: Option<String>,
    pub held_by: Vec<String>,
    pub created: i64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ChainHead {
    pub seq: i64,
    pub count: u64,
    pub hash: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct WitnessRecord {
    pub name: String,
    pub seq: i64,
    pub hash: Option<String>,
    pub valid: bool,
    pub forks: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NucleusPossession {
    pub familiar: String,
    pub program: String,
    pub started_ms: i64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct NucleusSnapshot {
    pub active_count: u64,
    pub graveyard_count: u64,
    pub petition_count: u64,
    pub familiars: Vec<FamiliarRecord>,
    pub active: Vec<NucleusRun>,
    pub ended: Vec<NucleusRun>,
    pub petitions: Vec<NucleusPetition>,
    pub chain: ChainHead,
    pub witnesses: Vec<WitnessRecord>,
    pub possessions: Vec<NucleusPossession>,
}

/// Extract only the executable's basename from a command path or command line,
/// stripping directory components and arguments.
pub fn program_basename(raw: &str) -> Option<String> {
    let token = raw.split_whitespace().next()?;
    let name = Path::new(token).file_name()?.to_str()?.trim();
    if name.is_empty() {
        return None;
    }
    Some(crate::sanitize::escape_single_line(name))
}

fn parse_live_possession(row: &Value) -> Option<NucleusPossession> {
    if row.get("ended_ms").is_some_and(|v| !v.is_null()) {
        return None;
    }
    if row
        .get("state")
        .and_then(Value::as_str)
        .is_some_and(|s| s != "live")
    {
        return None;
    }
    let familiar = row["familiar"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_owned();
    let raw_cmd = row["argv"]
        .as_array()
        .and_then(|a| a.first())
        .and_then(Value::as_str)
        .or_else(|| row["command"].as_str())?;
    let program = program_basename(raw_cmd)?;
    let started_ms = row["started_ms"]
        .as_i64()
        .or_else(|| row["started"].as_i64())
        .unwrap_or(0);
    Some(NucleusPossession {
        familiar,
        program,
        started_ms,
    })
}

fn parse_nucleus_run(row: &Value) -> Option<NucleusRun> {
    Some(NucleusRun {
        id: row["id"].as_str()?.into(),
        ritual: row["ritual"].as_str().unwrap_or("").into(),
        familiar: row["familiar"].as_str().map(str::to_owned),
        parent: row["parent"].as_str().map(str::to_owned),
        outcome: row["outcome"].as_str().map(str::to_owned),
        status: row["status"].as_str().unwrap_or("").into(),
        started: row["started"].as_i64().unwrap_or(0),
        ended: row["ended"].as_i64(),
        tokens: row["tokens"].as_u64().unwrap_or(0),
    })
}

/// Shared poll entry point used by `Nucleus::new`: reloads `realm.yaml` (if its
/// mtime changed) and fetches the core snapshot. The realm file is never passed
/// into the RPC layer.
pub(crate) fn poll_nucleus(
    socket: &Path,
    watcher: &mut crate::realm::RealmWatcher,
    realm_file: Option<&Path>,
) -> (crate::realm::RealmLoad, Result<NucleusSnapshot, String>) {
    match Reader::connect(socket) {
        Ok(mut rpc) => poll_nucleus_with(watcher, realm_file, |m, p| rpc.call(m, p)),
        Err(err) => (watcher.poll(realm_file).clone(), Err(err)),
    }
}

pub(crate) fn poll_nucleus_with(
    watcher: &mut crate::realm::RealmWatcher,
    realm_file: Option<&Path>,
    call: impl FnMut(&str, Value) -> Result<Value, String>,
) -> (crate::realm::RealmLoad, Result<NucleusSnapshot, String>) {
    let realm_load = watcher.poll(realm_file).clone();
    let snap = nucleus_with(call);
    (realm_load, snap)
}

pub(crate) fn nucleus_with(
    mut call: impl FnMut(&str, Value) -> Result<Value, String>,
) -> Result<NucleusSnapshot, String> {
    let ping = call("ping", json!({}))?;
    let familiars_val = call("familiar_list", json!({}))?;
    let active_val = call("list", json!({"scope": "active", "limit": 200}))?;
    let ended_val = call("list", json!({"scope": "ended", "limit": 100}))?;
    let petitions_val = call("petitions", json!({"status": "pending"}))?;
    let chain_val = call("chain_head", json!({}))?;
    let witnesses_val = call("witness_compare", json!({"live": false}))?;

    let familiars = familiars_val
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|f| {
            Some(FamiliarRecord {
                name: f["name"].as_str()?.into(),
                kind: f["kind"].as_str().unwrap_or("local").into(),
                created: f["created"].as_i64().unwrap_or(0),
                revoked: f["revoked"].as_i64(),
                allowed: f["allowed"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect(),
            })
        })
        .collect();

    let active = active_val
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(parse_nucleus_run)
        .collect();

    let ended = ended_val
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(parse_nucleus_run)
        .collect();

    let petitions = petitions_val
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| {
            let op = p["operation"].as_str().unwrap_or("action");
            let target = p["arguments"]["path"]
                .as_str()
                .or_else(|| p["arguments"]["command"].as_str())
                .or_else(|| p["arguments"]["rite"].as_str())
                .unwrap_or("")
                .to_owned();
            let held_by = match &p["held_by"] {
                Value::Array(arr) => arr
                    .iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect(),
                Value::String(s) if !s.is_empty() => vec![s.clone()],
                _ => Vec::new(),
            };
            Some(NucleusPetition {
                id: p["id"].as_str()?.into(),
                summon: p["summon"].as_str().unwrap_or("").into(),
                step: p["step"].as_str().unwrap_or("").into(),
                operation: op.into(),
                target,
                familiar: p["familiar"].as_str().map(str::to_owned),
                held_by,
                created: p["created"].as_i64().unwrap_or(0),
            })
        })
        .collect();

    let chain = ChainHead {
        seq: chain_val["seq"].as_i64().unwrap_or(0),
        count: chain_val["count"].as_u64().unwrap_or(0),
        hash: chain_val["hash"].as_str().unwrap_or("").into(),
    };

    let conflicts = witnesses_val["conflicts"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let peer_count = witnesses_val["witnesses"].as_u64().map(|n| n as usize);
    let observations = witnesses_val["observations"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let witnesses = observations
        .iter()
        .enumerate()
        .filter_map(|(idx, w)| {
            let is_local = match w.get("local").and_then(Value::as_bool) {
                Some(flag) => flag,
                None => {
                    // Synthetic local-chain observations from `witness_compare` are
                    // appended after peer observations and carry `merkle_root` at head.
                    let is_merkle_local = w["merkle_root"].is_string();
                    let is_trailing_local = w["label"].as_str() == Some("local")
                        && peer_count.is_some_and(|n| idx >= n)
                        && !observations[..idx]
                            .iter()
                            .all(|prev| prev["label"].as_str() != Some("local") && prev["merkle_root"].is_string());
                    is_merkle_local || is_trailing_local
                }
            };
            if is_local {
                return None;
            }
            let name = w["label"].as_str()?;
            let forks = conflicts
                .iter()
                .filter(|c| c["a"].as_str() == Some(name) || c["b"].as_str() == Some(name))
                .count() as i64;
            Some(WitnessRecord {
                name: name.into(),
                seq: w["seq"].as_i64().unwrap_or(0),
                hash: w["hash"].as_str().map(str::to_owned),
                valid: w["valid"].as_bool().unwrap_or(true),
                forks,
            })
        })
        .collect();

    let possessions = call("possession_list", json!({}))
        .ok()
        .and_then(|v| v.as_array().cloned())
        .into_iter()
        .flatten()
        .filter_map(|row| parse_live_possession(&row))
        .collect();

    Ok(NucleusSnapshot {
        active_count: ping["active"].as_u64().unwrap_or(0),
        graveyard_count: ping["ended"].as_u64().unwrap_or(0),
        petition_count: ping["petitions"].as_u64().unwrap_or(0),
        familiars,
        active,
        ended,
        petitions,
        chain,
        witnesses,
        possessions,
    })
}
