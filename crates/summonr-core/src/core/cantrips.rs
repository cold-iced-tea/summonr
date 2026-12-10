//! Cantrips: strictly pure (`data.*` only), zero-grant, zero-model helpers
//! that a familiar or owner can learn and cast instantly in sealed mode
//! without spending "spell slots" (grants, model requests, or owner petitions).
//!
//! Security boundary:
//! - Only `pure_deterministic` definitions with `mana.requests` unset or `0`,
//!   zero host bindings, zero non-`data` reagents, and zero child ritual calls
//!   are accepted.
//! - Every cast runs in `Gated::sealed` with zero grants and capped `draft_mana`.
//! - Each familiar's cantrip namespace is strictly isolated (`owner = familiar:NAME`).

use super::*;
use crate::io::{Gated, Io, Live};

const MAX_CANTRIP_DEFINITION_BYTES: usize = 32 * 1024;
const MAX_CANTRIPS_PER_OWNER: i64 = 64;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LearnReq {
    definition: String,
}

impl requests::Validate for LearnReq {
    fn validate(&self) -> Result<(), String> {
        if self.definition.trim().is_empty()
            || self.definition.len() > MAX_CANTRIP_DEFINITION_BYTES
        {
            return Err(format!(
                "cantrip definition must be nonempty and at most {MAX_CANTRIP_DEFINITION_BYTES} bytes"
            ));
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CastReq {
    name: String,
    #[serde(default)]
    args: Map<String, Value>,
}

impl requests::Validate for CastReq {
    fn validate(&self) -> Result<(), String> {
        if self.name.trim().is_empty() || self.name.len() > 128 {
            return Err("cantrip name must be nonempty and at most 128 bytes".into());
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ForgetReq {
    name: String,
    #[serde(default)]
    owner: Option<String>,
}

impl requests::Validate for ForgetReq {
    fn validate(&self) -> Result<(), String> {
        if self.name.trim().is_empty() || self.name.len() > 128 {
            return Err("cantrip name must be nonempty and at most 128 bytes".into());
        }
        if let Some(o) = &self.owner {
            if o.trim().is_empty() || o.len() > 128 {
                return Err("owner must be nonempty and at most 128 bytes".into());
            }
        }
        Ok(())
    }
}

fn cantrip_owner(familiar: Option<&str>) -> Result<String, RpcErr> {
    if let Some(f) = familiar {
        return Ok(if f.starts_with("familiar:") {
            f.to_string()
        } else {
            format!("familiar:{f}")
        });
    }
    Ok(match principal::require_principal()? {
        principal::PrincipalId::Owner => "local".to_string(),
        other => other.to_string(),
    })
}

impl Core {
    /// Learn (save or update) a strictly pure deterministic cantrip in the
    /// caller's isolated namespace. Requires no grants or owner approval
    /// because cantrips cannot perform I/O, call models, or touch host files.
    pub(super) fn cantrip_learn_as(
        &self,
        params: Value,
        familiar: Option<&str>,
    ) -> Result<Value, RpcErr> {
        self.storage_health()?;
        let LearnReq { definition } = decode(params)?;
        let owner = cantrip_owner(familiar)?;
        let def = ritual::parse_file(&definition).map_err(RpcErr::invalid)?;
        if !def.direct_child_refs().is_empty() {
            return Err(RpcErr::invalid(
                "cantrips must be self-contained pure `data.*` helpers and cannot call other rituals",
            ));
        }
        if !def.requires.is_empty() || def.reagents.keys().any(|r| r != "data") {
            return Err(RpcErr::invalid(
                "cantrips cannot declare non-`data` reagents or `requires` permissions",
            ));
        }
        let InlineContract {
            def,
            effects,
            return_types,
            warnings,
        } = self.prepare_inline(def, &|_, _| None)?;
        let report = ritual::ValidationReport {
            effects,
            return_types: return_types.clone(),
            warnings,
        };
        if !ritual::is_offline_executable(&def, &report) {
            return Err(RpcErr::invalid(
                "cantrips must be strictly pure deterministic (`data.*` only, zero model steps, `mana.requests: 0`)",
            ));
        }
        let canonical = ritual::canonical_json(&def);
        let hash = sha256_hex(canonical.as_bytes());
        let name = def.ritual.clone();
        let description = def.description.clone();
        let now = now_ms();

        self.db.tx_immediate(|tx| {
            let exists: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM cantrips WHERE owner=?1 AND name=?2)",
                params![owner, name],
                |r| r.get(0),
            )?;
            if !exists {
                let count: i64 = tx.query_row(
                    "SELECT COUNT(*) FROM cantrips WHERE owner=?1",
                    [&owner],
                    |r| r.get(0),
                )?;
                if count >= MAX_CANTRIPS_PER_OWNER {
                    return Err(RpcErr::conflict(format!(
                        "cantrip limit reached ({MAX_CANTRIPS_PER_OWNER} cantrips per caller); forget an unused cantrip first"
                    )));
                }
            }
            tx.execute(
                "INSERT OR REPLACE INTO cantrips (owner, name, hash, source, def, description, created)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![owner, name, hash, definition, canonical, description, now],
            )?;
            self.audit_mutation(
                tx,
                "cantrip.learn",
                &name,
                json!({"owner": owner, "name": name, "hash": hash}),
            )?;
            Ok(json!({
                "name": name,
                "owner": owner,
                "hash": hash,
                "description": description,
                "inputs": def.inputs.keys().cloned().collect::<Vec<_>>(),
                "return_types": return_types,
                "created": now,
            }))
        })
    }

    pub(super) fn cantrip_list_as(
        &self,
        params: Value,
        familiar: Option<&str>,
    ) -> Result<Value, RpcErr> {
        self.storage_health()?;
        let _: requests::Empty = decode(params)?;
        let filter_owner = match familiar {
            Some(f) => Some(cantrip_owner(Some(f))?),
            None => None,
        };
        let db = self.db.lock().unwrap();
        let mut st = db
            .prepare(
                "SELECT owner, name, hash, description, def, created
                 FROM cantrips
                 WHERE ?1 IS NULL OR owner=?1
                 ORDER BY owner, name",
            )
            .map_err(storage_error)?;
        let rows = st
            .query_map(params![filter_owner], |r| {
                let raw_def: String = r.get(4)?;
                let inputs: Vec<String> = ritual::decode_stored(&raw_def)
                    .map(|d| d.inputs.keys().cloned().collect())
                    .unwrap_or_default();
                Ok(json!({
                    "owner": r.get::<_, String>(0)?,
                    "name": r.get::<_, String>(1)?,
                    "hash": r.get::<_, String>(2)?,
                    "description": r.get::<_, String>(3)?,
                    "inputs": inputs,
                    "created": r.get::<_, i64>(5)?,
                }))
            })
            .map_err(storage_error)?;
        rows.collect::<Result<Vec<_>, _>>()
            .map(Value::Array)
            .map_err(storage_error)
    }

    /// Cast a learned cantrip synchronously in `Gated::sealed` mode with zero
    /// grants, zero model calls, and capped `draft_mana`.
    pub(super) fn cantrip_cast_as(
        self: &Arc<Self>,
        params: Value,
        familiar: Option<&str>,
    ) -> Result<Value, RpcErr> {
        self.storage_health()?;
        let CastReq { name, args } = decode(params)?;
        let owner = cantrip_owner(familiar)?;

        let row: Option<(String, String, String)> = {
            let db = self.db.lock().unwrap();
            let exact = db
                .query_row(
                    "SELECT owner, hash, def FROM cantrips WHERE owner=?1 AND name=?2",
                    params![owner, name],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()
                .map_err(storage_error)?;
            if exact.is_some() || familiar.is_some() {
                exact
            } else {
                // Local owner may cast a unique cantrip learned by any familiar.
                let mut st = db
                    .prepare("SELECT owner, hash, def FROM cantrips WHERE name=?1 ORDER BY owner")
                    .map_err(storage_error)?;
                let matches: Vec<(String, String, String)> = st
                    .query_map([&name], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                    .map_err(storage_error)?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(storage_error)?;
                if matches.len() == 1 {
                    matches.into_iter().next()
                } else {
                    None
                }
            }
        };

        let Some((found_owner, hash, canonical)) = row else {
            if let Some(fam) = familiar {
                return Err(super::familiars::not_for_familiar(fam, "cantrip", &name));
            }
            return Err(RpcErr::not_found(format!("no cantrip `{name}`")));
        };
        let def = ritual::decode_stored(&canonical)
            .map_err(|e| RpcErr::storage(format!("invalid stored cantrip: {e}")))?;

        let spec = Spec {
            target: def.ritual.clone(),
            version: None,
            args,
            scripted: true,
            limits: drills::draft_mana(),
            ..Default::default()
        };
        let mut r = self.resolve_definition(&spec, def, 0, hash.clone(), false)?;
        r.refuse = None;
        r.warnings.clear();
        r.grants.clear();
        r.missing.clear();
        r.paused_grants.clear();

        let io: Arc<dyn Io> = Arc::new(Gated::sealed(Arc::new(Live)));
        let series = new_id("cantrip");
        let run = {
            let _admission = self.admission.lock().unwrap();
            self.admit()?;
            self.make_run(r, None, Some(&series), Some(io)).1
        };
        let fin = self.complete(run, false);
        Ok(json!({
            "cantrip": name,
            "owner": found_owner,
            "hash": hash,
            "outcome": fin.outcome,
            "result": fin.result,
            "error": fin.error,
        }))
    }

    pub(super) fn cantrip_forget_as(
        &self,
        params: Value,
        familiar: Option<&str>,
    ) -> Result<Value, RpcErr> {
        self.storage_health()?;
        let ForgetReq { name, owner } = decode(params)?;
        let target_owner = match (familiar, owner) {
            (Some(f), _) => cantrip_owner(Some(f))?,
            (None, Some(o)) => o,
            (None, None) => cantrip_owner(None)?,
        };
        self.db.tx_immediate(|tx| {
            let deleted = tx.execute(
                "DELETE FROM cantrips WHERE owner=?1 AND name=?2",
                params![target_owner, name],
            )?;
            if deleted == 0 {
                if let Some(fam) = familiar {
                    return Err(super::familiars::not_for_familiar(fam, "cantrip", &name));
                }
                return Err(RpcErr::not_found(format!(
                    "no cantrip `{name}` for `{target_owner}`"
                )));
            }
            self.audit_mutation(
                tx,
                "cantrip.forget",
                &name,
                json!({"owner": target_owner, "name": name}),
            )?;
            Ok(json!({
                "name": name,
                "owner": target_owner,
                "forgotten": true,
            }))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_home::Home;
    use super::*;

    const PURE_CANTRIP: &str = r#"
ritual: norm-tag
description: Trim and lowercase a tag string
inputs: {text: string}
mana: {requests: 0, tool_calls: 4}
steps:
  - id: t
    operation: data.trim
    arguments: {text: "${inputs.text}"}
return:
  tag: "${steps.t.output}"
"#;

    #[test]
    fn familiar_learns_casts_and_forgets_pure_cantrip_with_zero_grants() {
        let home = Home::new("");
        home.call("familiar_new", json!({"name": "scribe"})).unwrap();
        let scribe_key =
            crate::keys::load(&home.core.paths.config.join("familiars/scribe.key")).unwrap();
        home.call("familiar_new", json!({"name": "other"})).unwrap();
        let other_key =
            crate::keys::load(&home.core.paths.config.join("familiars/other.key")).unwrap();

        // Scribe has ZERO ritual allowances and ZERO grants, yet can learn and cast a pure cantrip!
        let learned = home
            .signed_call(
                &scribe_key,
                "cantrip_learn",
                json!({"definition": PURE_CANTRIP}),
            )
            .unwrap();
        assert_eq!(learned["name"], "norm-tag");
        assert_eq!(learned["owner"], "familiar:scribe");

        // Scribe casts it instantly in sealed mode (unlimited times, no spell slots!).
        for _ in 0..5 {
            let cast = home
                .signed_call(
                    &scribe_key,
                    "cantrip_cast",
                    json!({"name": "norm-tag", "args": {"text": "  hello  "}}),
                )
                .unwrap();
            assert_eq!(cast["outcome"], "returned");
            assert_eq!(cast["result"]["tag"], "hello");
        }

        // Another familiar cannot see, cast, or forget scribe's cantrip.
        assert_eq!(
            home.signed_call(&other_key, "cantrip_list", json!({}))
                .unwrap(),
            json!([])
        );
        assert_eq!(
            home.signed_call(&other_key, "cantrip_cast", json!({"name": "norm-tag"}))
                .unwrap_err()
                .code,
            "not_found"
        );

        // Model steps and non-pure I/O reagents are strictly refused!
        let model_def = r#"
ritual: bad-model
model: mock/keyword
steps:
  - id: ask
    model: {prompt: "hi"}
"#;
        assert_eq!(
            home.signed_call(&scribe_key, "cantrip_learn", json!({"definition": model_def}))
                .unwrap_err()
                .exit,
            2
        );
        let io_def = r#"
ritual: bad-io
reagents: {file: {select: [read_text]}}
requires: [{reagent: file, action: read_text, on: {root: /tmp}}]
steps:
  - id: r
    operation: file.read_text
    arguments: {root: /tmp, path: a.txt}
"#;
        assert_eq!(
            home.signed_call(&scribe_key, "cantrip_learn", json!({"definition": io_def}))
                .unwrap_err()
                .exit,
            2
        );

        // Scribe forgets its cantrip cleanly.
        let forgot = home
            .signed_call(&scribe_key, "cantrip_forget", json!({"name": "norm-tag"}))
            .unwrap();
        assert_eq!(forgot["forgotten"], true);
        assert_eq!(home.call("audit_verify", json!({})).unwrap()["ok"], true);
    }
}
