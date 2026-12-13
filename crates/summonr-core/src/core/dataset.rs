//! Stream recorded inference evidence into one private, local JSONL file.
use super::*;
use crate::util::canonical_sha256;
use std::io::{BufWriter, Write};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Export {
    file: PathBuf,
    ritual: Option<String>,
    since: Option<String>,
    until: Option<String>,
    outcome: Option<Outcome>,
    #[serde(default)]
    replace: bool,
    #[serde(default)]
    fingerprints_only: bool,
    /// Enchantment School `R_core` trajectory export: strictly `verify`-clean,
    /// `leyline_claims == TRUE`, S7-scrubbed JSONL for local LoRA distillation.
    #[serde(default)]
    r_core: bool,
}

const IO_ERROR: &str = "storage_failed";
/// Version 2 added `inputs`, `output`, and records with `step: null` for runs
/// that made no model call but carry labels.
const SCHEMA_VERSION: u32 = 2;

fn io_error(error: impl std::fmt::Display) -> RpcErr {
    RpcErr::new(IO_ERROR, 11, error.to_string())
}

/// Returns `true` iff the run's sealed `events` ledger contains at least one
/// applied `leyline.leyline_claim_check` operation whose `scry-trace/1` evidence
/// is `"ok"` with non-empty `nodes` all having `status == "TRUE"`, and NO
/// `leyline.leyline_claim_check` event in the run failed or reported non-TRUE.
/// NEVER trusts unauthenticated ritual `output["leyline_claims"]` JSON.
pub(crate) fn run_leyline_claims_verified_in_ledger(
    db: &Connection,
    run_id: &str,
) -> Result<bool, RpcErr> {
    let mut stmt = db
        .prepare("SELECT data FROM events WHERE summon=?1 AND kind='op' ORDER BY seq")
        .map_err(storage_error)?;
    let mut rows = stmt.query([run_id]).map_err(storage_error)?;
    let mut verified_count = 0usize;
    while let Some(row) = rows.next().map_err(storage_error)? {
        let raw: String = row.get(0).map_err(storage_error)?;
        let Ok(data) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        if data["operation"].as_str() != Some("leyline.leyline_claim_check") {
            continue;
        }
        if data["state"].as_str() != Some("applied") {
            return Ok(false);
        }
        let trace = &data["evidence"]["observed"];
        if trace["format"].as_str() != Some("scry-trace/1")
            || trace["status"].as_str() != Some("ok")
        {
            return Ok(false);
        }
        let Some(nodes) = trace["nodes"].as_array() else {
            return Ok(false);
        };
        if nodes.is_empty()
            || !nodes
                .iter()
                .all(|n| n.get("status").and_then(Value::as_str) == Some("TRUE"))
        {
            return Ok(false);
        }
        verified_count += 1;
    }
    Ok(verified_count > 0)
}

/// Returns `true` if the run has any unverified/failed write effect recorded in `events`.
fn run_has_unverified_write_effect(db: &Connection, run_id: &str) -> Result<bool, RpcErr> {
    let mut stmt = db
        .prepare("SELECT kind, data FROM events WHERE summon=?1 AND kind IN ('op', 'check') ORDER BY seq")
        .map_err(storage_error)?;
    let mut rows = stmt.query([run_id]).map_err(storage_error)?;
    while let Some(row) = rows.next().map_err(storage_error)? {
        let kind: String = row.get(0).map_err(storage_error)?;
        let raw: String = row.get(1).map_err(storage_error)?;
        let Ok(data) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let state = data.get("state").and_then(Value::as_str);
        if kind == "check" {
            if matches!(state, Some("unverified" | "failed")) {
                return Ok(true);
            }
        } else if kind == "op" {
            let effect = data.get("effect").and_then(Value::as_str).unwrap_or("");
            if !matches!(effect, "read" | "pure") && matches!(state, Some("unverified" | "failed")) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn date_ms(db: &Connection, date: Option<&str>) -> Result<Option<i64>, RpcErr> {
    date.map(|date| {
        let timestamp: Option<i64> = db
            .query_row(
                "SELECT CASE WHEN date(?1, '+0 days') = ?1 THEN unixepoch(?1)*1000 END",
                [date],
                |r| r.get(0),
            )
            .map_err(storage_error)?;
        timestamp
            .ok_or_else(|| RpcErr::invalid(format!("invalid UTC date {date:?}; use YYYY-MM-DD")))
    })
    .transpose()
}

impl Core {
    pub(super) fn dataset_export(&self, p: Value) -> Result<Value, RpcErr> {
        let who = principal::require_principal()?;
        let args: Export = requests::decode_raw(p)?;
        if !args.file.is_absolute() || args.file.file_name().is_none() {
            return Err(RpcErr::invalid(
                "dataset export requires an absolute local file path",
            ));
        }
        if args.ritual.as_deref() == Some("") {
            return Err(RpcErr::invalid("ritual name must not be empty"));
        }
        let vis = self.sql_visibility(&who, false);
        let count = self.write_host_export(
            &who,
            storage::HostExport {
                method: "dataset_export",
                path: &args.file,
                tmp_prefix: ".dataset",
                replace: args.replace,
            },
            |file| {
                // A separate SQLite snapshot keeps the core's writer free while a
                // potentially large export is being streamed to disk.
                let mut reader = Connection::open_with_flags(
                    self.paths.db(),
                    rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
                )
                .map_err(storage_error)?;
                let snapshot = reader.transaction().map_err(storage_error)?;
                let since = date_ms(&snapshot, args.since.as_deref())?;
                let until = date_ms(&snapshot, args.until.as_deref())?.map(|day| day + 86_400_000);
                if since.zip(until).is_some_and(|(start, end)| start >= end) {
                    return Err(RpcErr::invalid("since must be on or before until"));
                }
                let mut writer = BufWriter::new(file);
                let core_pub = self.key.public();
                let extra_secrets = super::petition_brief::collect_configured_secrets(&self.cfg);
                let count = write_dataset(
                    &snapshot,
                    &vis,
                    &args,
                    since,
                    until,
                    &core_pub,
                    &extra_secrets,
                    &mut writer,
                )?;
                snapshot.commit().map_err(storage_error)?;
                writer.flush().map_err(io_error)?;
                Ok(count)
            },
            |&count| {
                Some((
                    "dataset.export",
                    "dataset".to_string(),
                    json!({"filters":{"ritual":args.ritual,"since":args.since,"until":args.until,
                        "outcome":args.outcome,"fingerprints_only":args.fingerprints_only},"lines":count}),
                ))
            },
        )?;
        Ok(json!({"file":args.file,"lines":count}))
    }
}

#[allow(clippy::too_many_arguments)]
fn write_dataset(
    db: &Connection,
    vis: &principal::SqlVisibility,
    args: &Export,
    since: Option<i64>,
    until: Option<i64>,
    core_pub: &crate::keys::PublicKey,
    extra_secrets: &[String],
    out: &mut impl Write,
) -> Result<usize, RpcErr> {
    let (vis_clause, vis_params) = vis.summon_sql_clause("s.", 5);
    let sql = format!(
        "SELECT s.id,s.ritual,s.hash,s.version,s.outcome,s.series,r.def,s.inputs,s.result
         FROM summons s LEFT JOIN rituals r ON r.name=s.ritual AND r.version=s.version AND r.hash=s.hash
         WHERE s.status='ended' AND s.ended IS NOT NULL AND (?1 IS NULL OR s.ritual=?1)
           AND (?2 IS NULL OR s.ended>=?2) AND (?3 IS NULL OR s.ended<?3)
           AND (?4 IS NULL OR s.outcome=?4)
           AND ({vis_clause})
           AND (EXISTS (SELECT 1 FROM events e WHERE e.summon=s.id AND e.kind IN ('model','model.attempt'))
                OR EXISTS (SELECT 1 FROM petitions p WHERE p.summon=s.id AND p.status IN ('applied','denied','stale'))
                OR s.series IS NOT NULL)
         ORDER BY s.ended,s.id"
    );
    let mut bind: Vec<rusqlite::types::Value> = Vec::with_capacity(4 + vis_params.len());
    bind.push(match &args.ritual {
        Some(r) => rusqlite::types::Value::Text(r.clone()),
        None => rusqlite::types::Value::Null,
    });
    bind.push(match since {
        Some(ms) => rusqlite::types::Value::Integer(ms),
        None => rusqlite::types::Value::Null,
    });
    bind.push(match until {
        Some(ms) => rusqlite::types::Value::Integer(ms),
        None => rusqlite::types::Value::Null,
    });
    bind.push(match args.outcome {
        Some(o) => rusqlite::types::Value::Text(o.as_str().to_string()),
        None => rusqlite::types::Value::Null,
    });
    bind.extend(vis_params.into_iter().map(rusqlite::types::Value::Text));
    let mut runs = db.prepare(&sql).map_err(storage_error)?;
    let mut rows = runs
        .query(rusqlite::params_from_iter(bind.iter()))
        .map_err(storage_error)?;
    let mut count = 0;
    while let Some(row) = rows.next().map_err(storage_error)? {
        let id: String = row.get(0).map_err(storage_error)?;
        let ritual: String = row.get(1).map_err(storage_error)?;
        let hash: String = row.get(2).map_err(storage_error)?;
        let version: u32 = row.get(3).map_err(storage_error)?;
        let outcome: Option<String> = row.get(4).map_err(storage_error)?;
        let series: Option<String> = row.get(5).map_err(storage_error)?;
        let def: Option<String> = row.get(6).map_err(storage_error)?;
        let stored = |index| -> Result<Value, RpcErr> {
            let text: Option<String> = row.get(index).map_err(storage_error)?;
            text.map_or(Ok(Value::Null), |text| {
                serde_json::from_str(&text).map_err(io_error)
            })
        };
        let inputs = stored(7)?;
        let output = stored(8)?;
        if args.r_core {
            // Enchantment R_core gate:
            // 1. Outcome must be `returned`, or `held` where every petition was `applied`.
            if !matches!(outcome.as_deref(), Some("returned" | "held")) {
                continue;
            }
            // 2. Cryptographically verify the run epitaph Ed25519 signature, hash, and body.
            let epitaph_row: Option<(String, String, String, String)> = db
                .query_row(
                    "SELECT link, body, sig, hash FROM epitaphs WHERE run=?1",
                    params![id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()
                .map_err(storage_error)?;
            let Some((ep_link, ep_body, ep_sig, ep_hash)) = epitaph_row else {
                continue;
            };
            let Ok(parsed_link) = crate::epitaph::check_link(&ep_link, &ep_sig, core_pub) else {
                continue;
            };
            if crate::epitaph::hash(&ep_link) != ep_hash {
                continue;
            }
            let Ok(parsed_body) = crate::epitaph::check_body(&parsed_link, &ep_body) else {
                continue;
            };
            if parsed_body["run"].as_str() != Some(id.as_str())
                || parsed_body["outcome"].as_str() != outcome.as_deref()
            {
                continue;
            }
            // 3. Exclude any run with denied, stale, unverified, or non-applied petitions,
            //    or unverified write effects. A `held` run must have at least one applied petition.
            let has_non_applied_petition: bool = db
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM petitions WHERE summon=?1 AND status != 'applied')",
                    params![id],
                    |r| r.get(0),
                )
                .map_err(storage_error)?;
            let has_applied_petition: bool = db
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM petitions WHERE summon=?1 AND status = 'applied')",
                    params![id],
                    |r| r.get(0),
                )
                .map_err(storage_error)?;
            if has_non_applied_petition
                || (outcome.as_deref() == Some("held") && !has_applied_petition)
                || run_has_unverified_write_effect(db, &id)?
            {
                continue;
            }
            // 4. Verify Leyline claims from recorded `leyline_claim_check` ledger evidence
            //    (NEVER trust unauthenticated ritual `output["leyline_claims"]` JSON).
            if !run_leyline_claims_verified_in_ledger(db, &id)? {
                continue;
            }
        }
        let (steps, drift) = model_steps(db, &id)?;
        let petitions = petitions(db, &id)?;
        let deps = def.as_deref().and_then(linear_dependencies);
        let assay = assay_labels(db, &id, series.as_deref())?;
        let redact = |value: Value| {
            let scrubbed = if args.r_core {
                super::petition_brief::redact_s7_value(&value, extra_secrets).0
            } else {
                value
            };
            if args.fingerprints_only {
                json!({"sha256":canonical_sha256(&scrubbed)})
            } else {
                scrubbed
            }
        };
        // Like the request payload, a run's inputs and value can carry file
        // and mail contents. A missing value stays null rather than hashed.
        let redact_stored = |value: &Value| {
            if value.is_null() {
                Value::Null
            } else {
                redact(value.clone())
            }
        };
        let labels_for = |step_id: Option<&str>| {
            let mut labels = Map::new();
            let decisions: Vec<_> = petitions
                .iter()
                .filter(|(held_step, _)| {
                    step_id
                        .and_then(|step_id| {
                            deps.as_ref()
                                .and_then(|known| known.get(held_step))
                                .map(|sources| sources.contains(step_id))
                        })
                        .unwrap_or(true)
                })
                .map(|(_, label)| {
                    let mut entry = label.clone();
                    if args.fingerprints_only {
                        if let Some(correction) = entry.get("correction").cloned() {
                            entry["correction"] = redact(correction);
                        }
                    }
                    entry
                })
                .collect();
            labels.insert("petitions".into(), json!(decisions));
            if !assay.correctness.is_null() {
                labels.insert("assay".into(), redact(assay.correctness.clone()));
            }
            if !drift.is_empty() || !assay.drift.is_null() {
                labels.insert(
                    "drift".into(),
                    redact(json!({"run":drift,"assay":assay.drift})),
                );
            }
            let val = Value::Object(labels);
            if args.r_core {
                super::petition_brief::redact_s7_value(&val, extra_secrets).0
            } else {
                val
            }
        };
        let mut emit = |line: Value| -> Result<(), RpcErr> {
            serde_json::to_writer(&mut *out, &line).map_err(io_error)?;
            out.write_all(b"\n").map_err(io_error)?;
            count += 1;
            Ok(())
        };

        if steps.is_empty() {
            // Code rules decided this run. Keep the owner's verdict on it;
            // a run with no label teaches nothing and is skipped.
            if petitions.is_empty() && assay.correctness.is_null() {
                continue;
            }
            emit(json!({
                "schema_version":SCHEMA_VERSION, "run_id":id, "ritual":ritual, "ritual_hash":hash,
                "version":version, "step":null, "site":null,
                "item_index":null, "item_indices":[],
                "model":null, "model_fingerprint":null, "mock":false,
                "inputs":redact_stored(&inputs), "request":null, "response":null,
                "output":redact_stored(&output), "usage":null,
                "run_outcome":outcome, "labels":labels_for(None),
            }))?;
            continue;
        }
        for step in steps {
            let step_id = step["step"].as_str().unwrap_or_default();
            let site = step["site"].as_str().unwrap_or(step_id);
            let labels = labels_for(Some(step_id));
            let raw = step.get("response").and_then(Value::as_str);
            let payload = &step["payload"];
            let schema = step
                .get("schema")
                .or_else(|| {
                    [
                        payload.get("format"),
                        payload.pointer("/response_format/json_schema/schema"),
                    ]
                    .into_iter()
                    .flatten()
                    .find(|v| v.is_object())
                })
                .unwrap_or(&Value::Null);
            let reply = json!({"raw":raw,"parsed":raw.and_then(|raw| parsed(raw, schema, &step))});
            let request = json!({"payload":payload,"schema":schema});
            let model = step["model"].as_str().unwrap_or_default();
            let mock = model.starts_with("mock/");
            let fingerprint = step
                .get("model_fingerprint")
                .filter(|v| !v.is_null())
                .or_else(|| assay.fingerprint["sites"].get(model))
                .cloned()
                .or_else(|| mock.then(|| json!("mock")));
            let indices: Vec<u64> = site
                .split('/')
                .take(site.matches('/').count())
                .filter_map(|part| part.strip_suffix(']')?.rsplit_once('[')?.1.parse().ok())
                .collect();
            emit(json!({
                "schema_version":SCHEMA_VERSION, "run_id":id, "ritual":ritual, "ritual_hash":hash,
                "version":version, "step":step_id, "site":site,
                "item_index":indices.last(), "item_indices":indices,
                "model":step["model"], "model_fingerprint":fingerprint, "mock":mock,
                "inputs":redact_stored(&inputs), "request":redact(request), "response":redact(reply),
                "output":redact_stored(&output), "usage":step["usage"],
                "run_outcome":outcome, "labels":labels,
            }))?;
        }
    }
    Ok(count)
}

pub(super) fn parsed(raw: &str, schema: &Value, step: &Value) -> Option<Value> {
    if !schema.is_null()
        || step["structure"]
            .as_str()
            .is_some_and(|s| s != "none declared")
    {
        let parsed = serde_json::from_str(raw.trim()).ok()?;
        if !schema.is_null() {
            ritual::check_schema(schema, &parsed, "").ok()?;
        }
        Some(parsed)
    } else {
        Some(json!(raw))
    }
}

pub(super) fn model_steps(db: &Connection, run: &str) -> Result<(Vec<Value>, Vec<Value>), RpcErr> {
    let mut stmt = db
        .prepare(
            "SELECT seq, kind, text, data FROM events
         WHERE summon=?1 AND kind IN ('model', 'model.attempt', 'drift') ORDER BY seq",
        )
        .map_err(storage_error)?;
    let mut rows = stmt.query([run]).map_err(storage_error)?;
    let mut sites = BTreeMap::new();
    let mut legacy = Vec::new();
    let mut drift = Vec::new();
    while let Some(row) = rows.next().map_err(storage_error)? {
        let seq: i64 = row.get(0).map_err(storage_error)?;
        let kind: String = row.get(1).map_err(storage_error)?;
        let text: String = row.get(2).map_err(storage_error)?;
        let data: String = row.get(3).map_err(storage_error)?;
        let data: Value = serde_json::from_str(&data).map_err(io_error)?;
        if kind == "drift" {
            // Older runs used this event for all admission warnings, including lint.
            if !data.as_object().is_some_and(Map::is_empty) {
                drift.push(data);
            } else if text.starts_with("the backend no longer matches the baseline")
                || text.starts_with("the baseline for")
            {
                drift.push(json!(text));
            }
        } else if let Some(site) = data.get("site").and_then(Value::as_str) {
            // An attempt replaces the previous request for the same site.
            // Its response, if any, replaces the attempt record.
            sites.insert(site.to_string(), (seq, data));
        } else if kind == "model" && data["step"].is_string() && data["payload"].is_object() {
            // Parallel and retried legacy steps lack site identity. Keep
            // their recorded replies separate rather than assigning items.
            legacy.push((seq, data));
        }
    }
    legacy.extend(sites.into_values());
    legacy.sort_by_key(|(seq, _)| *seq);
    Ok((legacy.into_iter().map(|(_, data)| data).collect(), drift))
}

fn petitions(db: &Connection, run: &str) -> Result<Vec<(String, Value)>, RpcErr> {
    let mut stmt = db
        .prepare(
            "SELECT step, operation, status, decided, correction FROM petitions
         WHERE summon=?1 AND status IN ('applied','denied','stale') ORDER BY decided,id",
        )
        .map_err(storage_error)?;
    let rows = stmt.query_map([run], |r| {
        let mut label = json!({
            "operation":r.get::<_,String>(1)?, "status":r.get::<_,String>(2)?, "decided":r.get::<_,Option<i64>>(3)?,
        });
        // An owner's correction (`petition emend`) is the answer the model should have given.
        let correction = parse_json(r.get::<_, Option<String>>(4)?)?;
        if !correction.is_null() {
            label["correction"] = correction;
        }
        Ok((r.get(0)?, label))
    }).map_err(storage_error)?;
    rows.collect::<Result<Vec<_>, _>>().map_err(storage_error)
}

/// A saved, linear ritual has unambiguous named references and no dynamic
/// branches or child frames. In more complex runs retain the run's decisions
/// without asserting a relationship a historical record cannot prove.
pub(super) fn linear_dependencies(def: &str) -> Option<BTreeMap<String, BTreeSet<String>>> {
    fn refs(
        value: &Value,
        known: &BTreeMap<String, BTreeSet<String>>,
        into: &mut BTreeSet<String>,
    ) -> Option<()> {
        match value {
            Value::String(text) => {
                for path in ritual::template_refs(text).ok()? {
                    if let [root, name, ..] = path.as_slice() {
                        if root == "steps" {
                            into.extend(known.get(name)?.iter().cloned());
                        }
                    }
                }
            }
            Value::Array(values) => {
                for value in values {
                    refs(value, known, into)?;
                }
            }
            Value::Object(values) => {
                for value in values.values() {
                    refs(value, known, into)?;
                }
            }
            _ => {}
        }
        Some(())
    }

    let def: Value = serde_json::from_str(def).ok()?;
    let mut known = BTreeMap::new();
    for step in def["steps"].as_array()? {
        let model = step.get("model").is_some_and(|v| !v.is_null());
        if (!model && !step["operation"].is_string())
            || step["fallback"]
                .as_array()
                .is_some_and(|steps| !steps.is_empty())
        {
            return None;
        }
        let id = step["id"].as_str()?;
        let mut sources = BTreeSet::new();
        refs(step, &known, &mut sources)?;
        if model {
            sources.insert(id.into());
        }
        if known.insert(id.into(), sources).is_some() {
            return None;
        }
    }
    Some(known)
}

#[derive(Default)]
struct AssayLabels {
    correctness: Value,
    fingerprint: Value,
    drift: Value,
}

fn assay_labels(db: &Connection, run: &str, series: Option<&str>) -> Result<AssayLabels, RpcErr> {
    let Some(series) = series else {
        return Ok(AssayLabels::default());
    };
    db.query_row(
        "SELECT json_extract(trial.value,'$.case'), json_extract(trial.value,'$.correct'),
                a.fingerprint,a.drift
         FROM assay_trials a, json_each(a.trials) trial
         WHERE a.series=?1 AND json_extract(trial.value,'$.summon')=?2",
        params![series, run],
        |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<bool>>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, Option<String>>(3)?,
            ))
        },
    )
    .optional()
    .map_err(storage_error)?
    .map(|(case, correct, fingerprint, drift)| {
        let parse = |value: Option<String>| {
            value.map_or(Ok(Value::Null), |s| {
                serde_json::from_str(&s).map_err(io_error)
            })
        };
        Ok(AssayLabels {
            correctness: correct.map_or(
                Value::Null,
                |correct| json!({"case_id":case,"correct":correct}),
            ),
            fingerprint: parse(fingerprint)?,
            drift: parse(drift)?,
        })
    })
    .unwrap_or_else(|| Ok(AssayLabels::default()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::test_home::Home;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    fn stored_run(db: &Connection, run: &str, ritual: &str, outcome: &str, date: &str) {
        let ended = date_ms(db, Some(date)).unwrap();
        db.execute(
            "INSERT INTO summons (id,ritual,version,hash,status,outcome,started,ended,series,inputs,result)
             VALUES (?1,?2,1,'test-hash','running',?3,0,?4,'series-1',
                     '{\"text\":\"Sensitive fixture input\"}','{\"answer\":\"done\"}')",
            params![run, ritual, outcome, ended],
        )
        .unwrap();
        let schema = json!({"type":"object","properties":{"answer":{"type":"string"}},"required":["answer"]});
        for (seq, kind, data) in [
            (
                1,
                "model.attempt",
                json!({"step":"judge","site":"judge","model":"mock/keyword","payload":{"user":"replace this failed attempt"}}),
            ),
            (
                2,
                "model",
                json!({"step":"judge","site":"judge","model":"mock/keyword","model_fingerprint":"mock","payload":{"system":"Instructions","user":"Sensitive fixture prompt"},"schema":schema,
                "response":"{\"answer\":\"Sensitive fixture reply\"}","usage":{"prompt_tokens":5,"output_tokens":3}}),
            ),
            (
                3,
                "model",
                json!({"step":"second","site":"second","model":"other/alias","model_fingerprint":"served-fp","payload":{"user":"A second inference"},"schema":null,"response":"raw answer","usage":{"prompt_tokens":2,"output_tokens":2}}),
            ),
            (
                4,
                "model",
                json!({"step":"inside","site":"batch[0]/inside","model":"other/alias","payload":{"user":"An item"},"schema":null,"response":"raw answer","usage":{"prompt_tokens":2,"output_tokens":2}}),
            ),
            (
                5,
                "model",
                json!({"step":"inside","site":"batch[1]/inside","model":"other/alias","payload":{"user":"Another item"},"schema":null,"response":"another reply","usage":{"prompt_tokens":2,"output_tokens":2}}),
            ),
            (6, "drift", json!({"verdict":"drifted"})),
        ] {
            db.execute(
                "INSERT INTO events (summon,seq,ts,kind,text,data) VALUES (?1,?2,0,?3,'',?4)",
                params![run, seq, kind, data.to_string()],
            )
            .unwrap();
        }
        db.execute("UPDATE summons SET status='ended' WHERE id=?1", [run])
            .unwrap();
    }

    fn fixture() -> Home {
        let h = Home::new("");
        let db = h.core.db.lock().unwrap();
        stored_run(&db, "s-first", "alpha", "returned", "2026-01-08");
        stored_run(&db, "s-second", "beta", "failed", "2026-01-09");
        let def = json!({"steps":[
            {"id":"judge","model":{}},
            {"id":"second","model":{}},
            {"id":"normalize","operation":"data.trim","arguments":{"text":"${steps.judge.output.answer}"}},
            {"id":"save","operation":"file.write_text","arguments":{"text":"${steps.normalize.output}"}}
        ]});
        db.execute(
            "INSERT INTO rituals (name,version,hash,def,created) VALUES ('alpha',1,'test-hash',?1,0)",
            [def.to_string()],
        ).unwrap();
        db.execute(
            "INSERT INTO petitions (id,summon,ritual,step,operation,effect,arguments,selection,because,status,created,decided)
             VALUES ('p-1','s-first','alpha','save','file.write_text','write','{}','[]','{}','denied',0,203)",
            [],
        ).unwrap();
        db.execute(
            "INSERT INTO assay_trials (series,ritual,trials,created,drift) VALUES ('series-1','alpha',?1,0,?2)",
            params![json!([{"case":"c-first","summon":"s-first","correct":true},
                           {"case":"c-second","summon":"s-second","correct":false}]).to_string(),
                    json!({"verdict":"within tolerance"}).to_string()],
        ).unwrap();
        db.execute(
            "UPDATE summons SET status='running' WHERE id='s-second'",
            [],
        )
        .unwrap();
        stored_run(&db, "s-third", "beta", "failed", "2026-01-09");
        drop(db);
        h
    }

    fn export(h: &Home, args: Value) -> Result<Value, RpcErr> {
        let mut p = args;
        p["file"] = json!(h.path("out.jsonl"));
        h.call("dataset_export", p)
    }

    fn lines(h: &Home) -> Vec<Value> {
        fs::read_to_string(h.path("out.jsonl"))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    #[test]
    fn exports_recorded_model_steps_and_labels() {
        let h = fixture();
        assert_eq!(export(&h, json!({"ritual":"alpha"})).unwrap()["lines"], 4);
        let data = lines(&h);
        let first = &data[0];
        assert_eq!(first["schema_version"], 2);
        assert_eq!(first["inputs"], json!({"text":"Sensitive fixture input"}));
        assert_eq!(first["output"], json!({"answer":"done"}));
        assert_eq!(first["run_id"], "s-first");
        assert_eq!(first["ritual"], "alpha");
        assert_eq!(first["ritual_hash"], "test-hash");
        assert_eq!(first["version"], 1);
        assert_eq!(first["mock"], true);
        assert_eq!(first["model_fingerprint"], "mock");
        assert_eq!(
            first["response"]["raw"],
            "{\"answer\":\"Sensitive fixture reply\"}"
        );
        assert_eq!(
            first["response"]["parsed"]["answer"],
            "Sensitive fixture reply"
        );
        assert_eq!(first["usage"]["output_tokens"], 3);
        assert_eq!(
            first["request"]["payload"]["user"],
            "Sensitive fixture prompt"
        );
        assert_eq!(first["run_outcome"], "returned");
        assert_eq!(
            first["labels"]["petitions"],
            json!([{"operation":"file.write_text","status":"denied","decided":203}])
        );
        assert_eq!(
            first["labels"]["assay"],
            json!({"case_id":"c-first","correct":true})
        );
        assert_eq!(first["labels"]["drift"]["run"][0]["verdict"], "drifted");
        assert_eq!(
            first["labels"]["drift"]["assay"]["verdict"],
            "within tolerance"
        );
        assert_eq!(data[1]["labels"]["petitions"], json!([]));
        assert_eq!(data[1]["model_fingerprint"], "served-fp");
        assert_eq!(data[2]["item_index"], 0);
        assert_eq!(data[3]["item_index"], 1);
        assert_eq!(
            fs::metadata(h.path("out.jsonl"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }

    #[test]
    fn applies_each_filter_and_only_exports_ended_runs() {
        let h = fixture();
        for (filter, expected) in [
            (json!({"ritual":"beta"}), "s-third"),
            (json!({"since":"2026-01-09"}), "s-third"),
            (json!({"until":"2026-01-08"}), "s-first"),
            (json!({"outcome":"returned"}), "s-first"),
            (json!({"outcome":"failed"}), "s-third"),
            (
                json!({"since":"2026-01-08","until":"2026-01-08"}),
                "s-first",
            ),
        ] {
            let mut filter = filter;
            filter["replace"] = json!(true);
            assert_eq!(export(&h, filter).unwrap()["lines"], 4);
            assert!(lines(&h).iter().all(|record| record["run_id"] == expected));
        }
        assert_eq!(
            export(&h, json!({"since":"2026-02-30","replace":true}))
                .unwrap_err()
                .exit,
            2
        );
    }

    #[test]
    fn fingerprint_export_refuses_overwrite_and_audits_only_metadata() {
        let h = fixture();
        export(&h, json!({"ritual":"alpha"})).unwrap();
        let original = lines(&h);
        let opts = json!({"ritual":"alpha","fingerprints_only":true});
        assert_eq!(export(&h, opts.clone()).unwrap_err().exit, 5);
        assert_eq!(lines(&h), original);
        let mut opts = opts;
        opts["replace"] = json!(true);
        export(&h, opts).unwrap();
        let bytes = fs::read_to_string(h.path("out.jsonl")).unwrap();
        assert!(!bytes.contains("Sensitive fixture"));
        let exported = lines(&h);
        assert_eq!(
            exported[0]["request"]["sha256"],
            canonical_sha256(&original[0]["request"])
        );
        assert_eq!(
            exported[0]["response"]["sha256"],
            canonical_sha256(&original[0]["response"])
        );
        assert_eq!(
            exported[0]["inputs"]["sha256"],
            canonical_sha256(&original[0]["inputs"])
        );
        assert_eq!(
            exported[0]["output"]["sha256"],
            canonical_sha256(&original[0]["output"])
        );
        assert_eq!(
            exported[0]["labels"]["petitions"],
            original[0]["labels"]["petitions"]
        );
        assert_eq!(
            exported[0]["labels"]["assay"]["sha256"],
            canonical_sha256(&original[0]["labels"]["assay"])
        );
        assert_eq!(
            exported[0]["labels"]["drift"]["sha256"],
            canonical_sha256(&original[0]["labels"]["drift"])
        );
        let db = h.core.db.lock().unwrap();
        let rows: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM audit_log WHERE action='dataset.export'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(rows, 2);
        let detail: String = db.query_row("SELECT detail FROM audit_log WHERE action='dataset.export' ORDER BY seq DESC LIMIT 1", [], |r| r.get(0)).unwrap();
        let detail: Value = serde_json::from_str(&detail).unwrap();
        assert_eq!(detail["lines"], 4);
        assert_eq!(detail["filters"]["ritual"], "alpha");
        assert_eq!(detail["filters"]["fingerprints_only"], true);
        assert!(!detail.to_string().contains("Sensitive fixture"));
    }

    #[test]
    fn admin_gate_is_checked_before_the_file_is_opened() {
        let h = fixture();
        let reader_key = crate::keys::generate();
        let admin_key = crate::keys::generate();
        h.call(
            "operator_add",
            json!({"name": "reader", "template": "auditor", "key": reader_key.public().text()}),
        )
        .unwrap();
        h.call(
            "operator_add",
            json!({"name": "owner-admin", "template": "admin", "key": admin_key.public().text()}),
        )
        .unwrap();
        let out_path = h.path("out.jsonl");
        let err = h
            .core
            .dispatch_operator(
                "reader",
                Some("auditor"),
                "dataset_export",
                json!({"file": out_path}),
            )
            .unwrap_err();
        assert_eq!(err.exit, 4);
        assert!(!std::path::Path::new(&out_path).exists());

        let ok = h
            .core
            .dispatch_operator(
                "owner-admin",
                Some("admin"),
                "dataset_export",
                json!({"file": out_path}),
            )
            .unwrap();
        assert_eq!(ok["lines"], 8);
    }

    /// A run decided by code rules: no model event, only its inputs, its
    /// returned value, and whatever the owner decided about its petitions.
    fn model_free_run(db: &Connection, run: &str, petition: Option<&str>) {
        let ended = date_ms(db, Some("2026-01-10")).unwrap();
        db.execute(
            "INSERT INTO summons (id,ritual,version,hash,status,outcome,started,ended,inputs,result)
             VALUES (?1,'gamma',2,'rules-hash','running','returned',0,?2,
                     '{\"text\":\"Sensitive rules input\"}','{\"folder\":\"Receipts\"}')",
            params![run, ended],
        )
        .unwrap();
        db.execute(
            "INSERT INTO events (summon,seq,ts,kind,text,data) VALUES (?1,1,0,'step','','{}')",
            [run],
        )
        .unwrap();
        if let Some(status) = petition {
            db.execute(
                "INSERT INTO petitions (id,summon,ritual,step,operation,effect,arguments,selection,because,status,created,decided)
                 VALUES (?1,?2,'gamma','file','mail.move','write','{}','[]','{}',?3,0,300)",
                params![format!("p-{run}"), run, status],
            )
            .unwrap();
        }
        db.execute("UPDATE summons SET status='ended' WHERE id=?1", [run])
            .unwrap();
    }

    #[test]
    fn model_free_run_with_a_decision_exports_one_record_without_a_step() {
        let h = fixture();
        {
            let db = h.core.db.lock().unwrap();
            model_free_run(&db, "s-rules", Some("applied"));
            model_free_run(&db, "s-quiet", None);
            model_free_run(&db, "s-waiting", Some("pending"));
        }
        assert_eq!(export(&h, json!({"ritual":"gamma"})).unwrap()["lines"], 1);
        let data = lines(&h);
        let record = &data[0];
        assert_eq!(record["schema_version"], 2);
        assert_eq!(record["run_id"], "s-rules");
        assert_eq!(record["ritual_hash"], "rules-hash");
        assert_eq!(record["version"], 2);
        for field in [
            "step",
            "site",
            "item_index",
            "model",
            "model_fingerprint",
            "request",
            "response",
            "usage",
        ] {
            assert!(record[field].is_null(), "{field} should be null: {record}");
        }
        assert_eq!(record["item_indices"], json!([]));
        assert_eq!(record["mock"], false);
        assert_eq!(record["inputs"], json!({"text":"Sensitive rules input"}));
        assert_eq!(record["output"], json!({"folder":"Receipts"}));
        assert_eq!(record["run_outcome"], "returned");
        assert_eq!(
            record["labels"]["petitions"],
            json!([{"operation":"mail.move","status":"applied","decided":300}])
        );

        let mut opts = json!({"ritual":"gamma","fingerprints_only":true,"replace":true});
        export(&h, opts.take()).unwrap();
        let bytes = fs::read_to_string(h.path("out.jsonl")).unwrap();
        assert!(!bytes.contains("Sensitive rules"));
        let hashed = lines(&h);
        assert_eq!(
            hashed[0]["inputs"]["sha256"],
            canonical_sha256(&record["inputs"])
        );
        assert_eq!(
            hashed[0]["output"]["sha256"],
            canonical_sha256(&record["output"])
        );
        assert!(hashed[0]["request"].is_null());
        assert_eq!(hashed[0]["labels"], record["labels"]);
    }

    #[test]
    fn model_free_run_with_an_assay_label_is_exported() {
        let h = fixture();
        {
            let db = h.core.db.lock().unwrap();
            model_free_run(&db, "s-graded", None);
            db.execute(
                "UPDATE summons SET series='series-2' WHERE id='s-graded'",
                [],
            )
            .unwrap();
            db.execute(
                "INSERT INTO assay_trials (series,ritual,trials,created) VALUES ('series-2','gamma',?1,0)",
                [json!([{"case":"c-rules","summon":"s-graded","correct":false}]).to_string()],
            )
            .unwrap();
        }
        assert_eq!(export(&h, json!({"ritual":"gamma"})).unwrap()["lines"], 1);
        let record = &lines(&h)[0];
        assert!(record["step"].is_null());
        assert_eq!(record["labels"]["petitions"], json!([]));
        assert_eq!(
            record["labels"]["assay"],
            json!({"case_id":"c-rules","correct":false})
        );
    }
}
