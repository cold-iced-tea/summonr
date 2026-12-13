//! epitaphs service: each ended run's signed, chained, fingerprint-only
//! account, written in the same transaction that records the end.
use super::*;
use crate::epitaph;

pub(super) fn is_ended_event_refusal(error: &rusqlite::Error) -> bool {
    matches!(
        error,
        rusqlite::Error::SqliteFailure(code, Some(message))
            if code.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_TRIGGER
                && message == "cannot append an event to an ended summon"
    )
}

pub(super) use crate::epitaph::ZEROS;
/// The summon columns an epitaph fingerprints, as stored.
const LEGACY_MANA_PIECE: &str = "essence";
pub(super) const PIECES: [&str; 5] = ["inputs", "result", "error", "mana", "cleanup"];

use crate::util::hex;

/// Fingerprint `bytes` with a fresh salt, keeping the salt beside the elegy.
fn fingerprint_part(tx: &rusqlite::Transaction, run: &str, part: &str, bytes: &[u8]) -> rusqlite::Result<String> {
    let salt = epitaph::new_salt();
    let fp = epitaph::fingerprint(&salt, bytes);
    tx.execute(
        "INSERT INTO epitaph_salts (run, part, salt, fp) VALUES (?1, ?2, ?3, ?4)",
        params![run, part, hex(&salt), fp],
    )?;
    Ok(fp)
}

/// Who asked for the root of `run`'s tree: children act for whoever started it.
pub(super) fn root_caller(conn: &rusqlite::Connection, run: &str) -> rusqlite::Result<String> {
    let mut id = run.to_string();
    for _ in 0..64 {
        let (parent, caller): (Option<String>, Option<String>) =
            conn.query_row("SELECT parent, familiar FROM summons WHERE id=?1", params![id], |r| Ok((r.get(0)?, r.get(1)?)))?;
        match parent {
            Some(p) => id = p,
            None => return Ok(caller.unwrap_or_default()),
        }
    }
    Ok(String::new())
}

/// Current head `(seq, hash)` of `audit_log` inside `tx`, or `(0, ZEROS)` if
/// no audit entries exist yet. Sealed into every newly written epitaph body so
/// external marks, witnesses, and RFC 3161 timestamps cover `audit_log` too
/// (W-07).
fn audit_head_in(tx: &rusqlite::Connection) -> rusqlite::Result<Value> {
    let (seq, hash): (i64, String) = tx
        .query_row(
            "SELECT seq, hash FROM audit_log ORDER BY seq DESC LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .unwrap_or((0, ZEROS.to_string()));
    Ok(json!({"seq": seq, "hash": hash}))
}

/// Detect whether a summon row represents a genuine simulation `foil` run
/// (foil-tagged run/ritual ID, or a structured top-level foil envelope in
/// `inputs`/`result` carrying explicit `"sim": true` or `"foil_id"`/`"@foil"`
/// keys), while allowing inert user text strings (such as diff audits or
/// simulated drills) to complete cleanly without false positives.
pub(super) fn detect_foil_in_summon_fields(
    run: &str,
    ritual: &str,
    inputs: Option<&str>,
    result: Option<&str>,
) -> Option<&'static str> {
    if let Some(marker) = crate::inoculation::detect_foil_marker_str(run)
        .or_else(|| crate::inoculation::detect_foil_marker_str(ritual))
    {
        return Some(marker);
    }
    for raw in [inputs, result].into_iter().flatten() {
        if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(raw) {
            for (k, v) in &map {
                let kl = k.to_ascii_lowercase();
                if (kl == "foil_id" || kl == "@foil") && !v.is_null() {
                    return Some("foil_id");
                }
                if kl == "sim" {
                    let is_true = v.as_bool() == Some(true)
                        || v.as_str().is_some_and(|s| s.trim().eq_ignore_ascii_case("true"));
                    if is_true {
                        return Some("sim=true");
                    }
                }
            }
        }
    }
    None
}

/// Check whether summon `run` carries genuine foil markers before sealing.
pub(super) fn detect_foil_in_summon_tx(
    tx: &rusqlite::Transaction,
    run: &str,
) -> rusqlite::Result<Option<&'static str>> {
    let row: Option<(String, Option<String>, Option<String>)> = tx
        .query_row(
            "SELECT ritual, inputs, result FROM summons WHERE id=?1",
            params![run],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    Ok(row.and_then(|(ritual, inputs, result)| {
        detect_foil_in_summon_fields(run, &ritual, inputs.as_deref(), result.as_deref())
    }))
}

/// Seal `run`'s epitaph onto the chain. Call inside the transaction that
/// records the run's end, after the end is written.
pub(super) fn write_epitaph(tx: &rusqlite::Transaction, core: &crate::keys::Keypair, run: &str) -> rusqlite::Result<()> {
    #[allow(clippy::type_complexity)]
    let (parent, ritual, version, hash, _caller, started, ended, outcome, requests, tokens, cost_microusd, pieces): (
        Option<String>, String, i64, String, Option<String>, i64, Option<i64>, Option<String>, i64, i64, Option<i64>, Vec<Option<String>>,
    ) = tx.query_row(
        "SELECT parent, ritual, version, hash, familiar, started, ended, outcome, requests, tokens, cost_microusd, inputs, result, error, essence, cleanup FROM summons WHERE id=?1",
        params![run],
        |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?,
                r.get(8)?, r.get(9)?, r.get(10)?,
                (11..16).map(|i| r.get::<_, Option<String>>(i)).collect::<rusqlite::Result<Vec<_>>>()?))
        },
    )?;
    // Pitch #7 Simulation-Isolation Firewall: never seal a genuine simulation
    // `foil` run onto the real epitaph chain, while permitting inert user text
    // (e.g., diff audits mentioning `sim=true` or simulated drill payloads).
    if let Some(marker) = detect_foil_in_summon_fields(
        run,
        &ritual,
        pieces.first().and_then(|o| o.as_deref()),
        pieces.get(1).and_then(|o| o.as_deref()),
    ) {
        return Err(rusqlite::Error::InvalidParameterName(format!(
            "{}: simulation foil marker `{marker}` refused in real epitaph for `{run}`",
            crate::inoculation::E_FOIL_IN_LIVE_PATH
        )));
    }
    let mut fingerprints = Map::new();
    for (part, text) in PIECES.iter().zip(&pieces) {
        let fp = match text {
            Some(t) => json!(fingerprint_part(tx, run, part, t.as_bytes())?),
            None => Value::Null,
        };
        fingerprints.insert(part.to_string(), fp);
    }
    let events: Vec<(i64, String, Option<String>)> = {
        let mut q = tx.prepare("SELECT seq, kind, data FROM events WHERE summon=?1 ORDER BY seq")?;
        let rows = q.query_map(params![run], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    let mut fps = Vec::with_capacity(events.len());
    for (seq, kind, data) in &events {
        let bytes = epitaph::event_bytes(*seq, kind, data.as_deref().unwrap_or(""));
        fps.push(fingerprint_part(tx, run, &format!("event:{seq}"), &bytes)?);
    }
    fingerprints.insert("events".into(), json!({"count": fps.len(), "root": epitaph::events_root(&fps)}));
    let children: Vec<String> = {
        let mut q = tx.prepare(
            "SELECT e.hash FROM summons s JOIN epitaphs e ON e.run = s.id WHERE s.parent=?1 ORDER BY e.seq",
        )?;
        let rows = q.query_map(params![run], |r| r.get(0))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    // A child acts for whoever asked for its root run.
    let root = root_caller(tx, run)?;
    let audit_head = audit_head_in(tx)?;
    let body = json!({
        "v": 2, "run": run, "parent": parent,
        "ritual": {"name": ritual, "version": version, "hash": hash},
        "caller": root, "started": started, "ended": ended, "outcome": outcome,
        "usage": {"requests": requests, "tokens": tokens, "cost_microusd": cost_microusd},
        "fingerprints": fingerprints, "children": children,
        "audit_head": audit_head,
    });
    let (seq, prev): (i64, String) = tx
        .query_row("SELECT seq, hash FROM epitaphs ORDER BY seq DESC LIMIT 1", [], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?
        .unwrap_or((0, ZEROS.to_string()));
    let sealed = epitaph::seal(core, seq + 1, &prev, &body);
    tx.execute(
        "INSERT INTO epitaphs (seq, run, link, body, sig, hash) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![seq + 1, run, sealed.link, sealed.body, sealed.sig, sealed.hash],
    )?;
    Ok(())
}

/// Anchor pact entry `n` of `pact`, signed by this core, in the chain: the
/// body holds only a salted fingerprint of the entry's bytes.
pub(super) fn write_pact_epitaph(tx: &rusqlite::Transaction, core: &crate::keys::Keypair, pact: &str, n: i64, bytes: &[u8]) -> rusqlite::Result<()> {
    let run = format!("pact:{pact}:{n}");
    let fp = fingerprint_part(tx, &run, "entry", bytes)?;
    let audit_head = audit_head_in(tx)?;
    let body = json!({"v": 2, "kind": "pact", "run": run, "pact": pact, "n": n, "fingerprint": fp, "audit_head": audit_head});
    let (seq, prev): (i64, String) = tx
        .query_row("SELECT seq, hash FROM epitaphs ORDER BY seq DESC LIMIT 1", [], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?
        .unwrap_or((0, ZEROS.to_string()));
    let sealed = epitaph::seal(core, seq + 1, &prev, &body);
    tx.execute(
        "INSERT INTO epitaphs (seq, run, link, body, sig, hash) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![seq + 1, run, sealed.link, sealed.body, sealed.sig, sealed.hash],
    )?;
    Ok(())
}

// Fingerprint the stored binding, including exact JSON text. No plaintext
// premise paths or arguments are added to the exported chain.
fn petition_binding(db: &rusqlite::Connection, id: &str) -> rusqlite::Result<Value> {
    db.query_row("SELECT operation,digest,unbound,evidence_digests,held_by,arguments FROM petitions WHERE id=?1", [id], |r| {
        Ok(json!({
            "operation":r.get::<_,String>(0)?, "digest":r.get::<_,Option<String>>(1)?,
            "unbound":r.get::<_,i64>(2)?, "evidence_digests":r.get::<_,Option<String>>(3)?,
            "held_by":r.get::<_,Option<String>>(4)?, "arguments":r.get::<_,String>(5)?
        }))
    })
}

/// Seal a post-run petition decision onto the epitaph chain inside the same
/// transaction that records the decision.
#[allow(clippy::too_many_arguments)]
pub(super) fn write_petition_epitaph(
    tx: &rusqlite::Transaction,
    core: &crate::keys::Keypair,
    petition_id: &str,
    summon: &str,
    status: &str,
    decided: i64,
    decided_by: &str,
    result: &Value,
    correction: Option<&Value>,
) -> rusqlite::Result<()> {
    let run = format!("petition:{petition_id}");
    let mut payload = json!({
        "id": petition_id,
        "summon": summon,
        "status": status,
        "decided": decided,
        "decided_by": decided_by,
        "result": result,
    });
    // An emend seals its correction with the denial, so it cannot be
    // changed, removed, or added to a plain denial without failing verify.
    if let Some(c) = correction {
        payload["correction"] = c.clone();
    }
    payload["binding"] = petition_binding(tx, petition_id)?;
    let payload = payload.to_string();
    let fp = fingerprint_part(tx, &run, "decision", payload.as_bytes())?;
    let audit_head = audit_head_in(tx)?;
    let mut body = json!({
        "v": 3,
        "kind": "petition",
        "run": run,
        "petition": petition_id,
        "summon": summon,
        "status": status,
        "decided": decided,
        "decided_by": decided_by,
        "fingerprint": fp,
        "audit_head": audit_head,
    });
    if correction.is_some() {
        body["corrected"] = json!(true);
    }
    let (seq, prev): (i64, String) = tx
        .query_row("SELECT seq, hash FROM epitaphs ORDER BY seq DESC LIMIT 1", [], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?
        .unwrap_or((0, ZEROS.to_string()));
    let sealed = epitaph::seal(core, seq + 1, &prev, &body);
    tx.execute(
        "INSERT INTO epitaphs (seq, run, link, body, sig, hash) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![seq + 1, run, sealed.link, sealed.body, sealed.sig, sealed.hash],
    )?;
    Ok(())
}

enum Recheck {
    Matches,
    Changed(String),
    Missing,
}

/// Whether a pact epitaph still matches the stored entry.
fn recheck_pact(db: &rusqlite::Connection, run: &str, body: &Value) -> Result<Recheck, RpcErr> {
    let (pact, n) = (body["pact"].as_str().unwrap_or(""), body["n"].as_i64().unwrap_or(0));
    let bytes: Option<String> =
        db.query_row("SELECT bytes FROM pact_entries WHERE pact=?1 AND n=?2", params![pact, n], |r| r.get(0)).optional()?;
    let Some(bytes) = bytes else { return Ok(Recheck::Changed(format!("pact entry {n} was removed"))) };
    let salt: Option<String> =
        db.query_row("SELECT salt FROM epitaph_salts WHERE run=?1 AND part='entry'", params![run], |r| r.get(0)).optional()?;
    match salt.as_deref().and_then(epitaph::unhex16) {
        Some(salt) if body["fingerprint"].as_str() == Some(epitaph::fingerprint(&salt, bytes.as_bytes()).as_str()) => Ok(Recheck::Matches),
        _ => Ok(Recheck::Changed(format!("pact entry {n} differs from its fingerprint"))),
    }
}

/// Whether a petition epitaph still matches the stored decision.
fn recheck_petition(db: &rusqlite::Connection, run: &str, body: &Value) -> Result<Recheck, RpcErr> {
    let petition_id = body["petition"].as_str().unwrap_or("");
    struct PetitionRow {
        summon: String,
        status: String,
        decided: Option<i64>,
        result_raw: Option<String>,
        decided_by: Option<String>,
        correction: Option<String>,
    }
    let row: Option<PetitionRow> = db
        .query_row(
            "SELECT summon, status, decided, result, decided_by, correction FROM petitions WHERE id=?1",
            params![petition_id],
            |r| {
                Ok(PetitionRow {
                    summon: r.get(0)?,
                    status: r.get(1)?,
                    decided: r.get(2)?,
                    result_raw: r.get(3)?,
                    decided_by: r.get(4)?,
                    correction: r.get(5)?,
                })
            },
        )
        .optional()?;
    let Some(PetitionRow { summon, status, decided, result_raw, decided_by, correction }) = row else {
        return Ok(Recheck::Changed(format!("petition {petition_id} was removed")));
    };
    let result_val: Value = result_raw
        .as_deref()
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or(Value::Null);
    let mut payload = if body.get("decided_by").is_some() {
        json!({
            "id": petition_id,
            "summon": summon,
            "status": status,
            "decided": decided,
            "decided_by": decided_by,
            "result": result_val,
        })
    } else {
        json!({
            "id": petition_id,
            "summon": summon,
            "status": status,
            "decided": decided,
            "result": result_val,
        })
    };
    // A sealed correction must still be stored, and a stored one must have been sealed.
    if body["corrected"] == json!(true) || correction.is_some() {
        payload["correction"] = correction
            .as_deref()
            .map(|c| serde_json::from_str(c).unwrap_or_else(|_| json!(c)))
            .unwrap_or(Value::Null);
    }
    if body["v"] == 3 {
        payload["binding"] = petition_binding(db, petition_id)?;
    }
    let payload = payload.to_string();
    let salt: Option<String> = db
        .query_row(
            "SELECT salt FROM epitaph_salts WHERE run=?1 AND part='decision'",
            params![run],
            |r| r.get(0),
        )
        .optional()?;
    match salt.as_deref().and_then(epitaph::unhex16) {
        Some(salt) if body["fingerprint"].as_str() == Some(epitaph::fingerprint(&salt, payload.as_bytes()).as_str()) => Ok(Recheck::Matches),
        _ => Ok(Recheck::Changed(format!("petition {petition_id} differs from its fingerprint"))),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Run {
    run: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reveal {
    run: String,
    part: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Range {
    from: i64,
    to: i64,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct VerifyArgs {
    #[serde(default)]
    mark: Option<String>,
    #[serde(default)]
    tsa_ca: Option<String>,
}

/// One stored epitaph row.
struct Row {
    seq: i64,
    run: String,
    link: String,
    body: String,
    sig: String,
    hash: String,
}

fn rows(db: &rusqlite::Connection, filter: &str, args: &[&dyn rusqlite::ToSql]) -> Result<Vec<Row>, RpcErr> {
    let mut q = db.prepare(&format!("SELECT seq, run, link, body, sig, hash FROM epitaphs {filter} ORDER BY seq"))?;
    let out = q
        .query_map(args, |r| Ok(Row { seq: r.get(0)?, run: r.get(1)?, link: r.get(2)?, body: r.get(3)?, sig: r.get(4)?, hash: r.get(5)? }))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(out)
}

fn shown(r: &Row) -> Value {
    json!({"seq": r.seq, "run": r.run, "link": r.link, "body": r.body, "sig": r.sig})
}

/// Why a stored run no longer matches its epitaph, or `None` if it matches.
/// A missing run is reported separately from SQL errors and changed evidence.
fn recheck(db: &rusqlite::Connection, run: &str, body: &Value) -> Result<Recheck, RpcErr> {
    #[allow(clippy::type_complexity)]
    let row: Option<(Option<String>, String, i64, String, i64, Option<i64>, Option<String>, i64, i64, Option<i64>, Vec<Option<String>>)> = db
        .query_row(
            "SELECT parent, ritual, version, hash, started, ended, outcome, requests, tokens, cost_microusd, inputs, result, error, essence, cleanup FROM summons WHERE id=?1",
            params![run],
            |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?,
                    r.get(7)?, r.get(8)?, r.get(9)?,
                    (10..15).map(|i| r.get::<_, Option<String>>(i)).collect::<rusqlite::Result<Vec<_>>>()?))
            },
        )
        .optional()?;
    let Some((parent, ritual, version, hash, started, ended, outcome, requests, tokens, cost_microusd, pieces)) = row else {
        return Ok(Recheck::Missing);
    };
    let differs = |what: &str| Ok(Recheck::Changed(format!("run {run}: its recorded {what} differs from its epitaph")));
    // What the run's record claims must be what was signed.
    if body["parent"] != json!(parent) {
        return differs("parent");
    }
    if body["ritual"]["name"] != json!(ritual) || body["ritual"]["version"] != json!(version) || body["ritual"]["hash"] != json!(hash) {
        return differs("ritual");
    }
    if body["started"] != json!(started) || body["ended"] != json!(ended) {
        return differs("times");
    }
    if body["outcome"] != json!(outcome) {
        return differs("outcome");
    }
    if let Some(usage) = body.get("usage") {
        if usage["requests"] != json!(requests)
            || usage["tokens"] != json!(tokens)
            || usage["cost_microusd"] != json!(cost_microusd)
        {
            return differs("usage");
        }
    }
    if Some(root_caller(db, run)?.as_str()) != body["caller"].as_str() {
        return differs("caller");
    }
    let salt_of = |part: &str| -> Result<Option<Option<[u8; 16]>>, RpcErr> {
        let hex: Option<String> = db.query_row(
            "SELECT salt FROM epitaph_salts WHERE run=?1 AND part=?2", params![run, part], |r| r.get(0),
        ).optional()?;
        // Outer None: no salt row. Inner None: a malformed salt.
        Ok(hex.map(|hex| epitaph::unhex16(&hex)))
    };
    for (part, text) in PIECES.into_iter().zip(pieces) {
        // The original label and salt are part of the historical receipt.
        let part = if part == "mana" && body["fingerprints"].get("mana").is_none() {
            LEGACY_MANA_PIECE
        } else {
            part
        };
        let want = body["fingerprints"][part].as_str();
        match (want, text) {
            (None, None) => {}
            (None, Some(_)) => return Ok(Recheck::Changed(format!("run {run}: its {part} was written after its epitaph"))),
            (Some(_), None) => return Ok(Recheck::Changed(format!("run {run}: its {part} was removed"))),
            (Some(w), Some(t)) => match salt_of(part)?.flatten() {
                Some(salt) if epitaph::fingerprint(&salt, t.as_bytes()) == w => {}
                _ => return Ok(Recheck::Changed(format!("run {run}: its {part} differs from its fingerprint"))),
            },
        }
    }
    let events: Vec<(i64, String, Option<String>)> = {
        let mut q = db.prepare("SELECT seq, kind, data FROM events WHERE summon=?1 ORDER BY seq")?;
        let rows = q.query_map(params![run], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    let count = body["fingerprints"]["events"]["count"].as_u64().unwrap_or(0);
    if events.is_empty() && count > 0 {
        return Ok(Recheck::Changed(format!("run {run}: its events were deleted")));
    }
    let mut fps = Vec::new();
    for (seq, kind, data) in &events {
        match salt_of(&format!("event:{seq}"))? {
            None => return Ok(Recheck::Changed(format!("run {run}: event {seq} was added after its epitaph"))),
            Some(None) => return Ok(Recheck::Changed(format!("run {run}: event {seq}'s salt is damaged"))),
            Some(Some(salt)) => fps.push(epitaph::fingerprint(&salt, &epitaph::event_bytes(*seq, kind, data.as_deref().unwrap_or("")))),
        }
    }
    if fps.len() as u64 != count || body["fingerprints"]["events"]["root"].as_str() != Some(epitaph::events_root(&fps).as_str()) {
        return Ok(Recheck::Changed(format!("run {run}: its events differ from their fingerprints")));
    }
    Ok(Recheck::Matches)
}

impl Core {
    /// Determine the canonical `PrincipalId` of an epitaph's `run` (summon,
    /// `pact:<name>:<n>`, or `petition:<id>`), falling back to the epitaph body's
    /// `caller` field if the summon row was pruned/effaced.
    pub(super) fn epitaph_run_principal(
        &self,
        run: &str,
        body: Option<&str>,
    ) -> Option<principal::PrincipalId> {
        if let Some(rest) = run.strip_prefix("pact:") {
            let pact_name = rest.rsplit_once(':').map(|(n, _)| n).unwrap_or(rest);
            return (!pact_name.is_empty()).then(|| principal::PrincipalId::Pact(pact_name.to_string()));
        }
        if let Some(pid) = run.strip_prefix("petition:") {
            let db = self.db.lock().unwrap();
            let row: Option<(Option<String>, String)> = db
                .query_row(
                    "SELECT principal_id, summon FROM petitions WHERE id=?1",
                    params![pid],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
                .ok()
                .flatten();
            if let Some((ppid, summon)) = row {
                if let Some(p) = ppid.as_deref().and_then(principal::PrincipalId::parse) {
                    return Some(p);
                }
                if !summon.is_empty() {
                    return Self::summon_principal_in(&db, &summon);
                }
            }
            return None;
        }
        if let Some(p) = self.summon_principal_of(run) {
            return Some(p);
        }
        let body_str = match body {
            Some(b) => Some(b.to_string()),
            None => self
                .db
                .lock()
                .unwrap()
                .query_row("SELECT body FROM epitaphs WHERE run=?1", params![run], |r| {
                    r.get::<_, String>(0)
                })
                .optional()
                .ok()
                .flatten(),
        };
        let parsed: Value = serde_json::from_str(body_str.as_deref()?).ok()?;
        match parsed.get("caller") {
            Some(Value::Null) => Some(principal::PrincipalId::Owner),
            Some(Value::String(s)) if s.is_empty() => Some(principal::PrincipalId::Owner),
            Some(Value::String(s)) => {
                principal::PrincipalId::parse(&Self::normalize_actor_id(s))
            }
            _ => None,
        }
    }

    pub(super) fn epitaph_run_visible_to(
        &self,
        who: &principal::PrincipalId,
        run: &str,
        body: Option<&str>,
    ) -> bool {
        if self.can_see_all(who) {
            return true;
        }
        if !run.starts_with("pact:")
            && !run.starts_with("petition:")
            && self.summon_visible_to(who, run, false)
        {
            return true;
        }
        self.epitaph_run_principal(run, body)
            .as_ref()
            .is_some_and(|subject| self.visible_to(who, subject))
    }

    /// Resolve a full run ID or unique 8+ hex prefix (with or without `s-`)
    /// against the `epitaphs` table so `epitaph`, `epitaph reveal`, and
    /// `epitaph prove` work with prefixes even if the `summons` row was pruned.
    /// Hidden runs are indistinguishable from missing runs (`not_found_msg`).
    fn resolve_epitaph_run(
        &self,
        raw: &str,
        who: &principal::PrincipalId,
        not_found_msg: &str,
    ) -> Result<String, RpcErr> {
        let raw_norm = if raw.starts_with("p-") {
            format!("petition:{raw}")
        } else {
            raw.to_string()
        };
        let exact: Option<(String, String)> = {
            let db = self.db.lock().unwrap();
            db.query_row(
                "SELECT run, body FROM epitaphs WHERE run=?1",
                params![raw_norm],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?
        };
        if let Some((id, body)) = exact {
            return if self.epitaph_run_visible_to(who, &id, Some(&body)) {
                Ok(id)
            } else {
                Err(RpcErr::not_found(not_found_msg))
            };
        }
        let hex = raw.strip_prefix("s-").unwrap_or(raw);
        if !(8..=32).contains(&hex.len()) || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(RpcErr::not_found(not_found_msg));
        }
        let prefix = format!("s-{}", hex.to_ascii_lowercase());
        let upper = format!("{prefix}\x7f");
        let candidates: Vec<(String, String)> = {
            let db = self.db.lock().unwrap();
            let mut st = db.prepare("SELECT run, body FROM epitaphs WHERE run >= ?1 AND run < ?2 ORDER BY run")?;
            let rows = st.query_map(params![prefix, upper], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?;
            rows.collect::<Result<Vec<_>, _>>()?
        };
        let matches: Vec<String> = candidates
            .into_iter()
            .filter(|(id, body)| self.epitaph_run_visible_to(who, id, Some(body)))
            .map(|(id, _)| id)
            .collect();
        match matches.len() {
            0 => Err(RpcErr::not_found(not_found_msg)),
            1 => Ok(matches.into_iter().next().unwrap()),
            _ => Err(RpcErr::invalid(format!(
                "ambiguous summon prefix `{raw}`; matches: {}",
                matches.join(", ")
            ))
            .with(json!({"candidates": matches}))),
        }
    }

    pub(super) fn epitaph_get(&self, p: Value) -> Result<Value, RpcErr> {
        let who = principal::require_principal()?;
        let Run { run } = requests::decode_raw(p)?;
        let run = self.resolve_epitaph_run(
            &run,
            &who,
            &format!("no epitaph for `{run}`; runs that ended before epitaphs existed have none"),
        )?;
        let db = self.db.lock().unwrap();
        let row = rows(&db, "WHERE run=?1", &[&run])?
            .pop()
            .ok_or_else(|| RpcErr::not_found(format!("no epitaph for `{run}`; runs that ended before epitaphs existed have none")))?;
        let key = self.key.public();
        let verifies = epitaph::check_link(&row.link, &row.sig, &key).and_then(|l| epitaph::check_body(&l, &row.body)).is_ok();
        let mut out = shown(&row);
        out["hash"] = json!(epitaph::hash(&row.link));
        out["core_key"] = json!(key.text());
        out["verifies"] = json!(verifies);
        if let Ok(parsed) = serde_json::from_str::<Value>(&row.body) {
            out["body_parsed"] = parsed;
        }
        if let Ok(parsed) = serde_json::from_str::<Value>(&row.link) {
            out["link_parsed"] = parsed;
        }
        if !run.starts_with("petition:") && !run.starts_with("pact:") {
            let mut q = db.prepare(
                "SELECT seq, run, link, body, sig, hash FROM epitaphs WHERE run LIKE 'petition:%' AND json_extract(body, '$.summon') = ?1 ORDER BY seq",
            )?;
            let pet_rows: Vec<Value> = q
                .query_map(params![run], |r| {
                    let seq: i64 = r.get(0)?;
                    let prun: String = r.get(1)?;
                    let link: String = r.get(2)?;
                    let body: String = r.get(3)?;
                    let sig: String = r.get(4)?;
                    let hash: String = r.get(5)?;
                    Ok((seq, prun, link, body, sig, hash))
                })?
                .filter_map(Result::ok)
                .map(|(seq, prun, link, body, sig, hash)| {
                    let ok = epitaph::check_link(&link, &sig, &key)
                        .and_then(|l| epitaph::check_body(&l, &body))
                        .is_ok();
                    let body_v: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
                    let pid = body_v["petition"].as_str().unwrap_or("");
                    let mut entry = json!({
                        "seq": seq,
                        "run": prun,
                        "petition": pid,
                        "status": body_v["status"],
                        "decided_by": body_v["decided_by"],
                        "hash": hash,
                        "verifies": ok,
                    });
                    if let Ok(Some(res_raw)) = db
                        .query_row(
                            "SELECT result FROM petitions WHERE id=?1",
                            params![pid],
                            |r| r.get::<_, Option<String>>(0),
                        )
                        .optional()
                    {
                        if let Some(res_v) = res_raw.and_then(|s| serde_json::from_str::<Value>(&s).ok()) {
                            if let Some(sha) = res_v.get("sha256").or_else(|| res_v.get("output").and_then(|o| o.get("sha256"))) {
                                entry["sha256"] = sha.clone();
                            }
                            if let Some(bytes) = res_v.get("bytes").or_else(|| res_v.get("output").and_then(|o| o.get("bytes"))) {
                                entry["bytes"] = bytes.clone();
                            }
                        }
                    }
                    entry
                })
                .collect();
            if !pet_rows.is_empty() {
                out["petition_receipts"] = Value::Array(pet_rows);
            }
        }
        Ok(out)
    }

    pub(super) fn epitaph_reveal(&self, p: Value) -> Result<Value, RpcErr> {
        let who = principal::require_principal()?;
        let Reveal { run, part } = requests::decode_raw(p)?;
        let run = self.resolve_epitaph_run(
            &run,
            &who,
            &format!("no epitaph for `{run}`; runs that ended before epitaphs existed have none"),
        )?;
        let epitaph = self.epitaph_get(json!({"run": run}))?;
        let db = self.db.lock().unwrap();
        let salt: String = db
            .query_row("SELECT salt FROM epitaph_salts WHERE run=?1 AND part=?2", params![run, part], |r| r.get(0))
            .optional()?
            .ok_or_else(|| RpcErr::not_found(format!("`{run}` has no part `{part}`; parts are {} and event:N", PIECES.join(", "))))?;
        let mut reveal = json!({"run": run, "part": part, "salt": salt});
        if let Some(n) = part.strip_prefix("event:") {
            let n: i64 = n.parse().map_err(|_| RpcErr::invalid("event parts look like event:3"))?;
            let (kind, data): (String, Option<String>) = db
                .query_row("SELECT kind, data FROM events WHERE summon=?1 AND seq=?2", params![run, n], |r| Ok((r.get(0)?, r.get(1)?)))
                .map_err(|_| RpcErr::not_found(format!("`{run}` has no event {n} on disk")))?;
            reveal["bytes"] = json!(String::from_utf8_lossy(&epitaph::event_bytes(n, &kind, data.as_deref().unwrap_or(""))));
            let mut q = db.prepare("SELECT part, fp FROM epitaph_salts WHERE run=?1 AND part LIKE 'event:%'")?;
            let mut fps: Vec<(i64, String)> = q
                .query_map(params![run], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
                .filter_map(Result::ok)
                .filter_map(|(p, f)| p.strip_prefix("event:").and_then(|n| n.parse().ok()).map(|n| (n, f)))
                .collect();
            fps.sort();
            reveal["fps"] = json!(fps.into_iter().map(|(seq, fp)| json!({"seq": seq, "fp": fp})).collect::<Vec<_>>());
        } else {
            let col = match part.as_str() {
                "mana" | LEGACY_MANA_PIECE => LEGACY_MANA_PIECE,
                part => PIECES.into_iter().find(|&piece| piece == part)
                    .ok_or_else(|| RpcErr::invalid("unknown part"))?,
            };
            let text: Option<String> = db
                .query_row(&format!("SELECT {col} FROM summons WHERE id=?1"), params![run], |r| r.get(0))
                .map_err(|_| RpcErr::not_found(format!("`{run}`'s elegy is no longer on disk")))?;
            reveal["bytes"] = json!(text.unwrap_or_default());
        }
        Ok(json!({"epitaph": epitaph, "reveal": reveal}))
    }

    pub(super) fn epitaph_export(&self, p: Value) -> Result<Value, RpcErr> {
        let who = principal::require_principal()?;
        let Range { from, to } = requests::decode_raw(p)?;
        if from < 1 || to < from {
            return Err(RpcErr::invalid("give a range FROM TO with 1 <= FROM <= TO"));
        }
        let sql_vis = self.sql_visibility(&who, false);
        let list: Vec<Value> = match &sql_vis {
            principal::SqlVisibility::All => {
                let db = self.db.lock().unwrap();
                rows(&db, "WHERE seq BETWEEN ?1 AND ?2", &[&from, &to])?
                    .iter()
                    .map(shown)
                    .collect()
            }
            principal::SqlVisibility::None => Vec::new(),
            principal::SqlVisibility::Principals { .. } => {
                // Single query joining `summons` and `petitions` (zero per-row DB lookups).
                let (s_clause, s_params) = sql_vis.summon_sql_clause("s.", 3);
                let raw_rows: Vec<(Row, Option<i64>, Option<String>)> = {
                    let db = self.db.lock().unwrap();
                    let sql_q = format!(
                        "SELECT e.seq, e.run, e.link, e.body, e.sig, e.hash,
                                CASE WHEN s.id IS NOT NULL THEN COALESCE(({s_clause}), 0) ELSE NULL END AS summon_vis,
                                p.principal_id AS pet_pid
                         FROM epitaphs e
                         LEFT JOIN summons s ON s.id = e.run
                         LEFT JOIN petitions p ON e.run = 'petition:' || p.id
                         WHERE e.seq BETWEEN ?1 AND ?2
                         ORDER BY e.seq"
                    );
                    let mut st = db.prepare(&sql_q)?;
                    let mut all_params: Vec<&dyn rusqlite::ToSql> =
                        Vec::with_capacity(2 + s_params.len());
                    all_params.push(&from);
                    all_params.push(&to);
                    for sp in &s_params {
                        all_params.push(sp);
                    }
                    let mapped = st.query_map(rusqlite::params_from_iter(all_params), |r| {
                        let row = Row {
                            seq: r.get(0)?,
                            run: r.get(1)?,
                            link: r.get(2)?,
                            body: r.get(3)?,
                            sig: r.get(4)?,
                            hash: r.get(5)?,
                        };
                        let summon_vis: Option<i64> = r.get(6)?;
                        let pet_pid: Option<String> = r.get(7)?;
                        Ok((row, summon_vis, pet_pid))
                    })?;
                    mapped.collect::<Result<Vec<_>, _>>()?
                };
                raw_rows
                    .into_iter()
                    .filter(|(row, summon_vis, pet_pid)| match summon_vis {
                        Some(1) => true,
                        Some(_) => false,
                        None => {
                            // Pact, petition, or pruned summon: decide in-memory from
                            // the already-fetched row without any extra DB lookup.
                            let subject = if let Some(rest) = row.run.strip_prefix("pact:") {
                                let name = rest.rsplit_once(':').map(|(n, _)| n).unwrap_or(rest);
                                (!name.is_empty()).then(|| principal::PrincipalId::Pact(name.to_string()))
                            } else if row.run.starts_with("petition:") {
                                pet_pid.as_deref().and_then(principal::PrincipalId::parse)
                            } else {
                                serde_json::from_str::<Value>(&row.body)
                                    .ok()
                                    .and_then(|v| match v.get("caller") {
                                        Some(Value::Null) => Some(principal::PrincipalId::Owner),
                                        Some(Value::String(s)) if s.is_empty() => Some(principal::PrincipalId::Owner),
                                        Some(Value::String(s)) => principal::PrincipalId::parse(&Self::normalize_actor_id(s)),
                                        _ => None,
                                    })
                            };
                            subject.as_ref().is_some_and(|s| self.visible_to(&who, s))
                        }
                    })
                    .map(|(r, _, _)| shown(&r))
                    .collect()
            }
        };
        Ok(json!({"core_key": self.key.public().text(), "epitaphs": list}))
    }

    pub(super) fn chain_head(&self) -> Result<Value, RpcErr> {
        let db = self.db.lock().unwrap();
        let all = rows(&db, "", &[])?;
        let link_hashes: Vec<String> = all.iter().map(|r| epitaph::hash(&r.link)).collect();
        let merkle_root = epitaph::merkle_root(&link_hashes);
        Ok(match all.last() {
            Some(last) => {
                let hash = epitaph::hash(&last.link);
                json!({
                    "seq": last.seq,
                    "hash": hash,
                    "mark": epitaph::mark(last.seq, &hash),
                    "merkle_root": merkle_root,
                    "count": link_hashes.len(),
                })
            }
            None => json!({"seq": 0, "merkle_root": merkle_root, "count": 0}),
        })
    }

    /// Generate a short Merkle inclusion proof for `run` against the current chain's Merkle root.
    pub(super) fn epitaph_prove(&self, p: Value) -> Result<Value, RpcErr> {
        let who = principal::require_principal()?;
        let Run { run } = requests::decode_raw(p)?;
        let run = self.resolve_epitaph_run(&run, &who, &format!("no epitaph for `{run}`"))?;
        let db = self.db.lock().unwrap();
        let all = rows(&db, "", &[])?;
        let idx = all
            .iter()
            .position(|r| r.run == run)
            .ok_or_else(|| RpcErr::not_found(format!("no epitaph for `{run}`")))?;
        let link_hashes: Vec<String> = all.iter().map(|r| epitaph::hash(&r.link)).collect();
        let merkle_root = epitaph::merkle_root(&link_hashes);
        let proof = epitaph::merkle_proof(&link_hashes, idx).unwrap_or_default();
        Ok(json!({
            "run": run,
            "seq": all[idx].seq,
            "leaf_hash": link_hashes[idx],
            "merkle_root": merkle_root,
            "count": link_hashes.len(),
            "proof": proof,
        }))
    }

    /// Check this core's whole chain against its key and its elegies.
    pub(super) fn chain_verify(&self, p: Value) -> Result<Value, RpcErr> {
        let args: VerifyArgs = if p.as_object().is_some_and(serde_json::Map::is_empty) { VerifyArgs::default() } else { requests::decode_raw(p)? };
        let ca_principal = if let Some(raw_ca) = args.tsa_ca.as_deref() {
            let who = principal::require_principal()?;
            self.validate_tsa_ca(&who, raw_ca, false)?;
            Some(who)
        } else {
            None
        };
        let key = self.key.public();
        // WAL gives the verifier one consistent read snapshot while runs continue writing.
        let mut reader =
            Connection::open_with_flags(self.paths.db(), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let db = reader.transaction()?;
        let all = rows(&db, "", &[])?;
        let audit_hashes: HashMap<i64, String> = {
            let mut st = db.prepare("SELECT seq, hash FROM audit_log")?;
            let mapped = st.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
            mapped.collect::<rusqlite::Result<HashMap<_, _>>>()?
        };
        let pruned_runs: HashSet<String> = {
            let mut st = db.prepare("SELECT detail FROM audit_log WHERE action='elegy.pruned'")?;
            let mapped = st.query_map([], |r| r.get::<_, String>(0))?;
            let mut set = HashSet::new();
            for row in mapped {
                let raw = row?;
                if let Ok(v) = serde_json::from_str::<Value>(&raw) {
                    if let Some(arr) = v["runs"].as_array() {
                        for id in arr.iter().filter_map(Value::as_str) {
                            set.insert(id.to_string());
                        }
                    }
                }
            }
            set
        };
        let (mut prev, mut expected, mut problem, mut unchecked, mut hashes) =
            (ZEROS.to_string(), 1i64, None::<(i64, String)>, Vec::<String>::new(), HashMap::<i64, String>::new());
        let mut prev_audit_seq: Option<i64> = None;
        for r in &all {
            let fail = |seq: i64, why: String| Some((seq, why));
            if r.seq != expected {
                problem = fail(expected, format!("epitaph {expected} is missing or out of order"));
                break;
            }
            let link = match epitaph::check_link(&r.link, &r.sig, &key) {
                Ok(l) => l,
                Err(e) => {
                    problem = fail(r.seq, e);
                    break;
                }
            };
            if link["seq"].as_i64() != Some(r.seq) {
                problem = fail(r.seq, "the stored position differs from the signed position".into());
                break;
            }
            if link["prev"].as_str() != Some(prev.as_str()) {
                problem = fail(r.seq, "does not follow the previous epitaph".into());
                break;
            }
            let body = match epitaph::check_body(&link, &r.body) {
                Ok(b) => b,
                Err(e) => {
                    problem = fail(r.seq, e);
                    break;
                }
            };
            if body["run"].as_str() != Some(r.run.as_str()) {
                problem = fail(r.seq, "the stored run differs from the signed run".into());
                break;
            }
            // W-07: verify any anchored `audit_head` against the live `audit_log`.
            if let Some(ah) = body.get("audit_head") {
                let Some(aseq) = ah["seq"].as_i64().filter(|&s| s >= 0) else {
                    problem = fail(r.seq, "epitaph audit_head has invalid seq".into());
                    break;
                };
                let Some(ahash) = ah["hash"].as_str() else {
                    problem = fail(r.seq, "epitaph audit_head has invalid hash".into());
                    break;
                };
                if prev_audit_seq.is_some_and(|p| aseq < p) {
                    problem = fail(
                        r.seq,
                        format!(
                            "epitaph audit_head seq {aseq} regressed behind previous epitaph's audit_head seq {}",
                            prev_audit_seq.unwrap()
                        ),
                    );
                    break;
                }
                if aseq == 0 {
                    if ahash != ZEROS {
                        problem = fail(r.seq, "epitaph audit_head seq 0 must carry zero hash".into());
                        break;
                    }
                } else {
                    match audit_hashes.get(&aseq) {
                        Some(stored) if stored == ahash => {}
                        Some(_) => {
                            problem = fail(
                                r.seq,
                                format!("audit_log entry #{aseq} hash no longer matches epitaph's anchored audit_head"),
                            );
                            break;
                        }
                        None => {
                            problem = fail(
                                r.seq,
                                format!("audit_log entry #{aseq} anchored by epitaph is missing"),
                            );
                            break;
                        }
                    }
                }
                prev_audit_seq = Some(aseq);
            }
            let again = match body["kind"].as_str() {
                Some("pact") => recheck_pact(&db, &r.run, &body),
                Some("petition") => recheck_petition(&db, &r.run, &body),
                _ => recheck(&db, &r.run, &body),
            };
            match again? {
                Recheck::Matches => {}
                Recheck::Changed(why) => {
                    problem = fail(r.seq, why);
                    break;
                }
                Recheck::Missing => unchecked.push(r.run.clone()),
            }
            prev = epitaph::hash(&r.link);
            if r.hash != prev {
                problem = fail(r.seq, "the stored hash column differs from the signed link".into());
                break;
            }
            hashes.insert(r.seq, prev.clone());
            expected += 1;
        }
        let witnesses = self.witness_status(&db)?;
        let timestamps = self.timestamp_status(&db, ca_principal.as_ref(), args.tsa_ca.as_deref())?;
        db.commit()?;
        let pruned_missing: Vec<String> = unchecked
            .iter()
            .filter(|id| pruned_runs.contains(id.as_str()))
            .cloned()
            .collect();
        let unexplained_missing: Vec<String> = unchecked
            .iter()
            .filter(|id| !pruned_runs.contains(id.as_str()))
            .cloned()
            .collect();
        let mut out = json!({
            "ok": problem.is_none() && unexplained_missing.is_empty(), "checked": hashes.len(), "not_checkable": unchecked,
            "pruned": pruned_missing, "unexplained_missing": unexplained_missing,
            "problem": problem.map(|(seq, reason)| json!({"seq": seq, "reason": reason})),
            "witnesses": witnesses, "timestamps": timestamps,
        });
        // Countersignatures or timestamps for heads this chain no longer has,
        // invalid countersignatures, or failed timestamp checks mean verification failed.
        let witness_bad = out["witnesses"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|x| x["matches"] == false || x["valid"] == false);
        let ts_bad = out["timestamps"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|x| {
                x["matches"] == false
                    || x["verdict"].as_str().is_some_and(|v| v.starts_with("failed"))
            });
        if witness_bad || ts_bad {
            out["ok"] = json!(false);
            out["disagreements"] = json!(true);
        }
        if let Some(m) = &args.mark {
            let (seq, hash) = epitaph::parse_mark(m).ok_or_else(|| RpcErr::invalid("not a chain mark (summonr-mark:v1:SEQ:HASH)"))?;
            match hashes.get(&seq) {
                Some(h) if *h == hash => out["mark"] = json!({"seq": seq, "added_since": expected - 1 - seq}),
                Some(_) => {
                    out["ok"] = json!(false);
                    out["mark"] = json!({"seq": seq, "error": format!("the chain no longer contains this mark: seq {seq} has changed")});
                }
                None => {
                    out["ok"] = json!(false);
                    out["mark"] = json!({"seq": seq, "error": format!("the chain does not verify as far as seq {seq}")});
                }
            }
        }
        Ok(out)
    }
}

#[test]
fn legacy_petition_payloads_verify_without_binding_fields() {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(
        "CREATE TABLE petitions(id, summon, status, decided, result, decided_by, correction);
         INSERT INTO petitions VALUES ('p','s','denied',42,'{}','owner',NULL);
         CREATE TABLE epitaph_salts(run,part,salt);
         INSERT INTO epitaph_salts VALUES ('petition:p','decision','00000000000000000000000000000000');",
    ).unwrap();
    for version in [1, 2] {
        let mut payload = json!({"id":"p","summon":"s","status":"denied","decided":42,"result":{}});
        let mut body = json!({"v":version,"petition":"p"});
        if version == 2 {
            payload["decided_by"] = json!("owner");
            body["decided_by"] = json!("owner");
        }
        body["fingerprint"] = json!(epitaph::fingerprint(
            &[0; 16],
            payload.to_string().as_bytes()
        ));
        assert!(matches!(
            recheck_petition(&db, "petition:p", &body),
            Ok(Recheck::Matches)
        ));
        body["fingerprint"] = json!("changed");
        assert!(matches!(
            recheck_petition(&db, "petition:p", &body),
            Ok(Recheck::Changed(_))
        ));
    }
}
