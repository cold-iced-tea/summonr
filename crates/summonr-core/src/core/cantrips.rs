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

fn is_local_owner(familiar: Option<&str>) -> Result<bool, RpcErr> {
    Ok(familiar.is_none()
        && matches!(
            principal::require_principal()?,
            principal::PrincipalId::Owner
        ))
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
        let filter_owner = if is_local_owner(familiar)? {
            None
        } else {
            Some(cantrip_owner(familiar)?)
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
        let is_owner = is_local_owner(familiar)?;
        let owner = cantrip_owner(familiar)?;

        let row: Option<(String, String, String)> = {
            let db = self.db.lock().unwrap();
            if let Some(target_hash) = name.strip_prefix("@sha256:") {
                // Unison-style content-addressed relocatable cantrip lookup by hash.
                db.query_row(
                    "SELECT owner, hash, def FROM cantrips WHERE owner=?1 AND hash=?2",
                    params![owner, target_hash],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()
                .map_err(storage_error)?
            } else {
                let exact = db
                    .query_row(
                        "SELECT owner, hash, def FROM cantrips WHERE owner=?1 AND name=?2",
                        params![owner, name],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                    )
                    .optional()
                    .map_err(storage_error)?;
                if exact.is_some() || !is_owner {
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
        let is_owner = is_local_owner(familiar)?;
        let target_owner = if is_owner {
            match owner {
                Some(o) => o,
                None => cantrip_owner(None)?,
            }
        } else {
            let own = cantrip_owner(familiar)?;
            if let Some(ref requested) = owner {
                if requested != &own {
                    return Err(RpcErr::new(
                        "not_authorized",
                        4,
                        format!("cannot forget cantrips owned by `{requested}`"),
                    ));
                }
            }
            own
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

    /// Stage a content-addressed cantrip cutover petition pinned to exact
    /// `pre_hash` and `post_hash`. Activation requires explicit owner `permit`.
    pub(super) fn cantrip_stage_cutover(
        &self,
        params: Value,
        familiar: Option<&str>,
    ) -> Result<Value, RpcErr> {
        self.storage_health()?;
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct CutoverReq {
            definition: String,
            expected_pre_hash: String,
        }
        impl requests::Validate for CutoverReq {
            fn validate(&self) -> Result<(), String> {
                if self.definition.trim().is_empty()
                    || self.definition.len() > MAX_CANTRIP_DEFINITION_BYTES
                {
                    return Err("cantrip definition must be nonempty and within size limit".into());
                }
                if self.expected_pre_hash.trim().is_empty() {
                    return Err("expected_pre_hash must be nonempty".into());
                }
                Ok(())
            }
        }
        let CutoverReq {
            definition,
            expected_pre_hash,
        } = decode(params)?;
        let owner = cantrip_owner(familiar)?;
        let def = ritual::parse_file(&definition).map_err(RpcErr::invalid)?;
        if !def.direct_child_refs().is_empty()
            || !def.requires.is_empty()
            || def.reagents.keys().any(|r| r != "data")
        {
            return Err(RpcErr::invalid(
                "cantrip cutover requires a strictly pure `data.*` definition",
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
            return_types,
            warnings,
        };
        if !ritual::is_offline_executable(&def, &report) {
            return Err(RpcErr::invalid(
                "cantrip cutover requires a pure deterministic definition",
            ));
        }
        let canonical = ritual::canonical_json(&def);
        let post_hash = sha256_hex(canonical.as_bytes());
        let name = def.ritual.clone();
        let description = def.description.clone();
        let live_hash: Option<String> = self
            .db
            .lock()
            .unwrap()
            .query_row(
                "SELECT hash FROM cantrips WHERE owner=?1 AND name=?2",
                params![owner, name],
                |r| r.get(0),
            )
            .optional()
            .map_err(storage_error)?;
        let Some(live_hash) = live_hash else {
            return Err(RpcErr::not_found(format!(
                "no existing cantrip `{name}` for `{owner}` to cut over"
            )));
        };
        if live_hash != expected_pre_hash {
            return Err(RpcErr::conflict(format!(
                "cantrip `{name}` pre_hash mismatch: expected `{expected_pre_hash}`, live is `{live_hash}`"
            )));
        }
        let args = json!({
            "owner": owner,
            "name": name,
            "pre_hash": live_hash,
            "post_hash": post_hash,
            "definition": definition,
            "canonical": canonical,
            "description": description,
        });
        let pid = self.propose(
            "",
            &name,
            "cutover",
            "cantrip.cutover",
            "write",
            &args,
            None,
            &[],
            &json!({"pre_hash": live_hash, "post_hash": post_hash}),
            &[],
            Some(&live_hash),
            false,
            None,
            None,
            &["step"],
        )?;
        Ok(json!({
            "petition": pid,
            "name": name,
            "owner": owner,
            "pre_hash": live_hash,
            "post_hash": post_hash,
            "content_address": format!("@sha256:{post_hash}"),
        }))
    }

    /// Apply a staged `cantrip.cutover` petition. Enforces owner-only permit
    /// and verifies exact `pre_hash` and `post_hash` pins (refusing stale,
    /// downgraded, or replayed cutovers with `PetitionState::Stale`).
    pub(super) fn apply_cantrip_cutover(&self, pet: &Petition) -> (PetitionState, Value) {
        let who = match principal::require_principal() {
            Ok(p) => p,
            Err(e) => return (PetitionState::Failed, json!({"error": e.message})),
        };
        if who != principal::PrincipalId::Owner {
            return (
                PetitionState::Failed,
                json!({"error": "cantrip cutover activation requires explicit owner permit"}),
            );
        }
        let owner = pet.arguments["owner"].as_str().unwrap_or("");
        let name = pet.arguments["name"].as_str().unwrap_or("");
        let pre_hash = pet.arguments["pre_hash"].as_str().unwrap_or("");
        let post_hash = pet.arguments["post_hash"].as_str().unwrap_or("");
        let definition = pet.arguments["definition"].as_str().unwrap_or("");
        let canonical = pet.arguments["canonical"].as_str().unwrap_or("");
        let description = pet.arguments["description"].as_str().unwrap_or("");
        if owner.is_empty()
            || name.is_empty()
            || pre_hash.is_empty()
            || post_hash.is_empty()
            || sha256_hex(canonical.as_bytes()) != post_hash
        {
            return (
                PetitionState::Stale,
                json!({"error": "cantrip cutover post_hash pin mismatch"}),
            );
        }
        let now = now_ms();
        let res = self.db.tx_immediate(|tx| {
            let live_hash: Option<String> = tx
                .query_row(
                    "SELECT hash FROM cantrips WHERE owner=?1 AND name=?2",
                    params![owner, name],
                    |r| r.get(0),
                )
                .optional()?;
            if live_hash.as_deref() != Some(pre_hash) {
                return Err(RpcErr::conflict(format!(
                    "stale cantrip cutover: expected pre_hash `{pre_hash}`, live is `{}`",
                    live_hash.as_deref().unwrap_or("<missing>")
                )));
            }
            tx.execute(
                "UPDATE cantrips SET hash=?3, source=?4, def=?5, description=?6, created=?7 WHERE owner=?1 AND name=?2",
                params![owner, name, post_hash, definition, canonical, description, now],
            )?;
            self.audit_mutation(
                tx,
                "cantrip.cutover",
                &format!("{owner}/{name}"),
                json!({"pre_hash": pre_hash, "post_hash": post_hash}),
            )?;
            Ok(())
        });
        match res {
            Ok(()) => (
                PetitionState::Applied,
                json!({"name": name, "owner": owner, "pre_hash": pre_hash, "post_hash": post_hash}),
            ),
            Err(e) if e.exit == 5 => (PetitionState::Stale, json!({"error": e.message})),
            Err(e) => (PetitionState::Failed, json!({"error": e.message})),
        }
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
        let scribe_key = home.familiar_with_key("scribe", &[]);
        let other_key = home.familiar_with_key("other", &[]);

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

    #[test]
    fn whet_r23_cantrip_request_exact_boundary_lengths() {
        use crate::requests::Validate;
        // Kills foil-summonr-97152e9f (cantrips.rs:L27): definition.len() == MAX_CANTRIP_DEFINITION_BYTES.
        assert!(LearnReq {
            definition: "a".repeat(MAX_CANTRIP_DEFINITION_BYTES),
        }
        .validate()
        .is_ok());
        assert!(LearnReq {
            definition: "a".repeat(MAX_CANTRIP_DEFINITION_BYTES + 1),
        }
        .validate()
        .is_err());

        // Kills foil-summonr-c3a1fab6 (cantrips.rs:L47): CastReq name.len() == 128.
        assert!(CastReq {
            name: "c".repeat(128),
            args: Map::new(),
        }
        .validate()
        .is_ok());
        assert!(CastReq {
            name: "c".repeat(129),
            args: Map::new(),
        }
        .validate()
        .is_err());

        // Kills foil-summonr-c5698e2e (cantrips.rs:L64): ForgetReq name.len() == 128.
        assert!(ForgetReq {
            name: "f".repeat(128),
            owner: None,
        }
        .validate()
        .is_ok());
        assert!(ForgetReq {
            name: "f".repeat(129),
            owner: None,
        }
        .validate()
        .is_err());
    }
}
