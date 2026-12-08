use crate::realm_file::{Adversary, RealmError, RealmFile};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::process::Command;

#[derive(Debug, Clone, PartialEq)]
pub struct Envelopes {
    pub familiars: Value,
    pub active: Value,
    pub ended: Value,
    pub petitions: Value,
    pub chain: Value,
    pub status: Value,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Realm {
    pub title: String,
    pub slots: Vec<Slot>,
    pub active_runs: Vec<ActiveRun>,
    pub graveyard_runs: Vec<EndedRun>,
    pub adversary: Option<Adversary>,
    pub magus: MagusState,
    pub chain: ChainState,
    pub feed: Vec<FeedItem>,
    pub petitions: Vec<FeedItem>,
    pub plain: bool,
    pub notice: Option<String>,
    pub demo: bool,
    pub demo_feed: Vec<FeedItem>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveRun {
    pub id: String,
    pub ritual: String,
    pub familiar: Option<String>,
    pub parent: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EndedRun {
    pub id: String,
    pub ritual: String,
    pub familiar: Option<String>,
    pub parent: Option<String>,
    pub outcome: String,
    pub started: i64,
    pub ended: i64,
    pub tokens: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImpDot {
    pub cap: u32,
    pub at_work: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Slot {
    pub name: String,
    pub twin: Option<String>,
    pub familiar: String,
    pub revoked: bool,
    pub motif: Option<[String; 3]>,
    pub active_runs: u32,
    pub petitions: u32,
    pub granted: Vec<String>,
    pub demo_imps: Vec<ImpDot>,
    pub demo_spoke_lit: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MagusState {
    pub active_runs: u32,
    pub petitions_total: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ChainState {
    pub count: u64,
    pub head: String,
    pub graveyard: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeedItem {
    pub at_ms: i64,
    pub who: String,
    pub text: String,
}

pub fn summonr_bin() -> OsString {
    std::env::var_os("SUMMONR_BIN").unwrap_or_else(|| OsString::from("summonr"))
}

struct FamiliarRow {
    name: String,
    created: i64,
    revoked: bool,
    allowed: Vec<String>,
}

fn envelope_error(v: &Value) -> Option<String> {
    if v["ok"].as_bool() == Some(true) {
        return None;
    }
    let msg = v["error"]["message"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or("unknown error");
    Some(msg.to_string())
}

fn familiar_name(raw: Option<&str>) -> Option<&str> {
    let s = raw?.trim();
    if s.is_empty() {
        return None;
    }
    Some(s.strip_prefix("familiar:").unwrap_or(s))
}

fn parse_familiars(v: &Value) -> Vec<FamiliarRow> {
    let mut rows: Vec<FamiliarRow> = v["data"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let name = item["name"].as_str()?.to_string();
            let created = item["created"].as_i64().unwrap_or(0);
            let revoked = !item["revoked"].is_null();
            let allowed = item["allowed"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|a| a.as_str().map(String::from))
                .collect();
            Some(FamiliarRow {
                name,
                created,
                revoked,
                allowed,
            })
        })
        .collect();
    rows.sort_by(|a, b| a.created.cmp(&b.created).then_with(|| a.name.cmp(&b.name)));
    rows
}

pub fn build_realm(env: &Envelopes, realm: Option<Result<RealmFile, RealmError>>) -> Realm {
    let (plain, title, realm_file, mut notice) = match realm {
        Some(Ok(rf)) => (false, rf.name.clone(), Some(rf), None),
        Some(Err(err)) => (true, "Summonr".to_string(), None, Some(err.to_string())),
        None => (true, "Summonr".to_string(), None, None),
    };

    if let Some(err) = envelope_error(&env.familiars) {
        return Realm {
            title,
            slots: Vec::new(),
            active_runs: Vec::new(),
            graveyard_runs: Vec::new(),
            adversary: realm_file.as_ref().and_then(|rf| rf.adversary.clone()),
            magus: MagusState::default(),
            chain: ChainState::default(),
            feed: Vec::new(),
            petitions: Vec::new(),
            plain,
            notice: Some(format!("core unreachable: {err}")),
            demo: false,
            demo_feed: Vec::new(),
        };
    }

    for other in [
        &env.active,
        &env.ended,
        &env.petitions,
        &env.chain,
        &env.status,
    ] {
        if notice.is_none() {
            if let Some(err) = envelope_error(other) {
                notice = Some(format!("core unreachable: {err}"));
            }
        }
    }

    let familiars = parse_familiars(&env.familiars);
    let fam_by_name: HashMap<&str, &FamiliarRow> =
        familiars.iter().map(|f| (f.name.as_str(), f)).collect();

    let mut slots = Vec::new();
    let mut mapped_familiars = HashSet::new();

    if let Some(rf) = &realm_file {
        for office in &rf.offices {
            let Some(fam) = fam_by_name.get(office.familiar.as_str()) else {
                continue;
            };
            mapped_familiars.insert(office.familiar.as_str());
            slots.push(Slot {
                name: office.name.clone(),
                twin: Some(office.twin.clone()),
                familiar: office.familiar.clone(),
                revoked: fam.revoked,
                motif: Some(office.motif.clone()),
                active_runs: 0,
                petitions: 0,
                granted: fam.allowed.clone(),
                demo_imps: Vec::new(),
                demo_spoke_lit: false,
            });
        }
    }

    for fam in &familiars {
        if mapped_familiars.contains(fam.name.as_str()) {
            continue;
        }
        slots.push(Slot {
            name: fam.name.clone(),
            twin: None,
            familiar: fam.name.clone(),
            revoked: fam.revoked,
            motif: None,
            active_runs: 0,
            petitions: 0,
            granted: fam.allowed.clone(),
            demo_imps: Vec::new(),
            demo_spoke_lit: false,
        });
    }

    let slot_index: HashMap<String, usize> = slots
        .iter()
        .enumerate()
        .map(|(i, s)| (s.familiar.clone(), i))
        .collect();

    let mut magus = MagusState::default();
    let owner_label = if plain { "You" } else { "The Magus" };
    let who_for = |raw_fam: Option<&str>, slots: &[Slot]| -> String {
        match familiar_name(raw_fam) {
            Some(fam) => slot_index
                .get(fam)
                .map(|&idx| slots[idx].name.clone())
                .unwrap_or_else(|| fam.to_string()),
            None => owner_label.to_string(),
        }
    };

    let mut feed = Vec::new();
    let mut active_runs = Vec::new();
    let mut graveyard_runs = Vec::new();

    for run in env.active["data"].as_array().into_iter().flatten() {
        let fam = familiar_name(run["familiar"].as_str());
        if let Some(idx) = fam.and_then(|f| slot_index.get(f).copied()) {
            slots[idx].active_runs += 1;
        } else {
            magus.active_runs += 1;
        }
        let ritual = run["ritual"].as_str().unwrap_or("unknown");
        let id = run["id"].as_str().unwrap_or("");
        if !id.is_empty() {
            active_runs.push(ActiveRun {
                id: id.to_string(),
                ritual: ritual.to_string(),
                familiar: fam.map(String::from),
                parent: run["parent"].as_str().map(String::from),
            });
        }
        feed.push(FeedItem {
            at_ms: run["started"].as_i64().unwrap_or(0),
            who: who_for(run["familiar"].as_str(), &slots),
            text: format!("summoned {ritual} · {id}"),
        });
    }

    for run in env.ended["data"].as_array().into_iter().flatten() {
        let ritual = run["ritual"].as_str().unwrap_or("unknown");
        let outcome = run["outcome"].as_str().unwrap_or("ended");
        let at_ms = run["ended"]
            .as_i64()
            .or_else(|| run["started"].as_i64())
            .unwrap_or(0);
        if let Some(id) = run["id"].as_str().filter(|id| !id.is_empty()) {
            graveyard_runs.push(EndedRun {
                id: id.to_string(),
                ritual: ritual.to_string(),
                familiar: familiar_name(run["familiar"].as_str()).map(String::from),
                parent: run["parent"].as_str().map(String::from),
                outcome: outcome.to_string(),
                started: run["started"].as_i64().unwrap_or(0),
                ended: at_ms,
                tokens: run["tokens"].as_u64().unwrap_or(0),
            });
        }
        feed.push(FeedItem {
            at_ms,
            who: who_for(run["familiar"].as_str(), &slots),
            text: format!("{ritual} ended {outcome}"),
        });
    }

    let mut petitions = Vec::new();
    for petition in env.petitions["data"].as_array().into_iter().flatten() {
        if petition["status"].as_str().unwrap_or("pending") != "pending" {
            continue;
        }
        magus.petitions_total += 1;
        let fam = familiar_name(petition["familiar"].as_str());
        if let Some(idx) = fam.and_then(|f| slot_index.get(f).copied()) {
            slots[idx].petitions += 1;
        }
        let op = petition["operation"].as_str().unwrap_or("action");
        let step = petition["step"].as_str().unwrap_or("step");
        let id = petition["id"].as_str().unwrap_or("");
        let row = FeedItem {
            at_ms: petition["created"].as_i64().unwrap_or(0),
            who: who_for(petition["familiar"].as_str(), &slots),
            text: format!("holds {op} at {step} · {id}"),
        };
        feed.push(row.clone());
        petitions.push(row);
    }

    feed.sort_by(|a, b| b.at_ms.cmp(&a.at_ms).then_with(|| b.text.cmp(&a.text)));
    feed.truncate(12);

    let chain = ChainState {
        count: env.chain["data"]["count"]
            .as_u64()
            .or_else(|| env.chain["data"]["seq"].as_u64())
            .unwrap_or(0),
        head: env.chain["data"]["hash"].as_str().unwrap_or("").to_string(),
        graveyard: env.status["data"]["ended"].as_u64().unwrap_or(0),
    };

    Realm {
        title,
        slots,
        active_runs,
        graveyard_runs,
        adversary: realm_file.and_then(|rf| rf.adversary),
        magus,
        chain,
        feed,
        petitions,
        plain,
        notice,
        demo: false,
        demo_feed: Vec::new(),
    }
}

fn run_json_command(bin: &OsStr, args: &[&str]) -> Value {
    match Command::new(bin).args(args).output() {
        Ok(out) => {
            if let Ok(parsed) = serde_json::from_slice::<Value>(&out.stdout) {
                parsed
            } else {
                let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
                let msg = if stderr.is_empty() {
                    format!("`{}` exited with {}", args.join(" "), out.status)
                } else {
                    stderr
                };
                json!({
                    "schema_version": 1,
                    "ok": false,
                    "data": null,
                    "error": {"code": "cli_failed", "message": msg},
                    "warnings": []
                })
            }
        }
        Err(err) => json!({
            "schema_version": 1,
            "ok": false,
            "data": null,
            "error": {"code": "exec_failed", "message": format!("cannot launch {}: {err}", bin.to_string_lossy())},
            "warnings": []
        }),
    }
}

pub fn fetch_envelopes(bin: &OsStr) -> Envelopes {
    Envelopes {
        familiars: run_json_command(bin, &["familiar", "list", "--json"]),
        active: run_json_command(bin, &["list", "--json"]),
        ended: run_json_command(bin, &["history", "--limit", "200", "--json"]),
        petitions: run_json_command(bin, &["petition", "--json"]),
        chain: run_json_command(bin, &["chain", "--json"]),
        status: run_json_command(bin, &["core", "status", "--json"]),
    }
}
