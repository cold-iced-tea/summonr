//! Immutable, inline ritual drafts. Only an owner decision can inscribe one.
use super::*;
use crate::store::{Proposal, Store};
use rusqlite::TransactionBehavior;

use crate::requests::MAX_PROPOSAL_DEFINITION_BYTES;
const MAX_SNAPSHOT_BYTES: usize = 512 * 1024;
const MAX_PENDING: i64 = 256;
pub(super) const REVIEW_UNAVAILABLE: &str =
    "local proposal review is unavailable in signed-only mode (rbac.enforce is enabled)";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Submit {
    definition: String,
}
impl requests::Validate for Submit {
    fn validate(&self) -> Result<(), String> {
        if self.definition.trim().is_empty() || self.definition.len() > MAX_PROPOSAL_DEFINITION_BYTES {
            return Err(format!(
                "definition must be nonempty and at most {MAX_PROPOSAL_DEFINITION_BYTES} bytes"
            ));
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Id {
    id: String,
}
impl requests::Validate for Id {
    fn validate(&self) -> Result<(), String> {
        if self.id.is_empty() || self.id.len() > 128 {
            return Err("proposal id must be nonempty and at most 128 bytes".into());
        }
        Ok(())
    }
}

/// Collect and check child pins, including edges in older saved definitions. The
/// compiler pins direct edges, while saved children must already be pinned.
fn check_pins(
    def: &Ritual,
    resolve: &impl Fn(&str, u32) -> Result<Option<ritual::Resolved>, RpcErr>,
) -> Result<Value, RpcErr> {
    let mut seen = BTreeSet::new();
    let mut pending = vec![def.clone()];
    while let Some(def) = pending.pop() {
        let mut steps: Vec<_> = def.steps.iter().chain(&def.finally).collect();
        while let Some(step) = steps.pop() {
            for body in [&step.steps, &step.then, &step.otherwise, &step.fallback]
                .into_iter()
                .flatten()
            {
                steps.extend(body);
            }
            let Some(name) = step.ritual.as_deref() else {
                continue;
            };
            let (Some(version), Some(hash)) = (step.version, step.hash.as_deref()) else {
                return Err(RpcErr::conflict(format!(
                    "child ritual `{name}` is not pinned by version and hash"
                )));
            };
            if seen.insert((name.to_string(), version, hash.to_string())) {
                let (_, saved_hash, child) = resolve(name, version)?.ok_or_else(|| {
                    RpcErr::conflict(format!(
                        "pinned child ritual `{name}` v{version} is unavailable"
                    ))
                })?;
                if saved_hash != hash || (ritual::content_hash(&child) != hash && ritual::legacy_content_hash(&child) != hash) {
                    return Err(RpcErr::conflict(format!(
                        "pinned child ritual `{name}` v{version} differs from its recorded hash"
                    )));
                }
                pending.push(child);
            }
        }
    }
    Ok(json!(seen
        .into_iter()
        .map(|(name, version, hash)| { json!({"name": name, "version": version, "hash": hash}) })
        .collect::<Vec<_>>()))
}

impl Core {
    pub(super) fn propose_ritual_as(
        &self,
        params: Value,
        familiar: Option<(&str, &[String])>,
    ) -> Result<Value, RpcErr> {
        self.storage_health()?;
        let Submit { definition } = decode(params)?;
        let actor = familiar
            .map(|(caller, _)| caller.to_string())
            .unwrap_or_else(audit::current_actor);
        // Unsigned submissions share a namespace across local processes.
        let caller = if familiar.is_some() || actor.starts_with("operator:") {
            actor.as_str()
        } else {
            "local"
        };
        let source_hash = sha256_hex(definition.as_bytes());
        if let Some(proposal) =
            Store::proposal_replay(&self.db.lock().unwrap(), caller, &source_hash)?
        {
            return Ok(proposal.summary());
        }
        if self.cfg.rbac.enforce
            && self
                .org_mode()
                .map_err(|e| RpcErr::new("storage_failed", 11, e))?
                != super::org::OrgMode::Active
        {
            return Err(RpcErr::new("not_authorized", 4, REVIEW_UNAVAILABLE));
        }

        // A familiar's first unusable child name, answered in its words.
        let principal_who = if familiar.is_some() {
            Some(principal::require_principal()?)
        } else {
            None
        };
        let missing = std::cell::RefCell::new(None::<String>);
        let resolve = |name: &str, version: Option<u32>| {
            let found = if principal_who.as_ref().is_some_and(|p_who| {
                self.authorize(p_who, &principal::Act::Run { ritual: name })
                    .is_err()
            }) {
                Ok(None)
            } else {
                self.load_ritual(name, version)
            };
            if matches!(found, Ok(None)) {
                missing.borrow_mut().get_or_insert_with(|| name.to_string());
            }
            found
        };
        let for_familiar = |e: RpcErr| match (familiar, missing.borrow().as_deref()) {
            (Some((caller, _)), Some(name)) => super::familiars::not_for_familiar(caller, "ritual", name),
            _ => e,
        };
        let def = ritual::parse_file(&definition).map_err(RpcErr::invalid)?;
        let InlineContract {
            def,
            effects,
            return_types,
            mut warnings,
        } = self
            .prepare_inline(def, &|name, version| resolve(name, version).ok().flatten())
            .map_err(for_familiar)?;
        warnings.extend(ritual::lint(&def));
        let children = check_pins(&def, &|name, version| resolve(name, Some(version))).map_err(for_familiar)?;
        let canonical = ritual::canonical_json(&def);
        let review = json!({
            "language_version": def.language_version,
            "requires": def.requires,
            "effects": effects,
            "children": children,
            "mana": def.mana,
            "inputs": def.inputs,
            "reagents": def.reagents,
            "model": def.model,
            "settings": def.settings,
            "return_types": return_types,
            "output_schema": def.output_schema,
            "warnings": warnings,
            "max_depth": self.cfg.max_depth(),
        })
        .to_string();
        if canonical.len() + review.len() > MAX_SNAPSHOT_BYTES {
            return Err(RpcErr::invalid(format!(
                "compiled proposal and review exceed {MAX_SNAPSHOT_BYTES} bytes"
            )));
        }

        let proposal = Proposal {
            id: new_id("pr"),
            name: def.ritual,
            hash: sha256_hex(canonical.as_bytes()),
            status: "pending".into(),
        };
        let mut db = self.db.lock().unwrap();
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage_error)?;
        if let Some(prior) = Store::proposal_replay(&tx, caller, &source_hash)? {
            return Ok(prior.summary());
        }
        let count: i64 = tx
            .query_row(
                "SELECT COUNT(*) FROM ritual_proposals WHERE status='pending'",
                [],
                |row| row.get(0),
            )
            .map_err(storage_error)?;
        if count >= MAX_PENDING {
            return Err(RpcErr::conflict(format!(
                "the ritual proposal queue is full ({MAX_PENDING} pending proposals)"
            )));
        }
        tx.execute(
            "INSERT INTO ritual_proposals
                (id, caller, submitter, source_hash, name, hash, source, def, review, status, created)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'pending', ?10)",
            params![
                proposal.id,
                caller,
                actor,
                source_hash,
                proposal.name,
                proposal.hash,
                definition,
                canonical,
                review,
                now_ms()
            ],
        )
        .map_err(storage_error)?;
        audit::append_audit_tx(
            &tx,
            &self.key,
            &actor,
            "proposal.submit",
            &proposal.id,
            "ok",
            &json!({"name": proposal.name, "hash": proposal.hash}),
        )
        .map_err(storage_error)?;
        tx.commit().map_err(storage_error)?;
        Ok(proposal.summary())
    }

    pub(super) fn proposal_list(&self, params: Value) -> Result<Value, RpcErr> {
        let _: requests::Empty = decode(params)?;
        self.db.proposal_list(MAX_PENDING)
    }

    pub(super) fn proposal_show(&self, params: Value) -> Result<Value, RpcErr> {
        let Id { id } = decode(params)?;
        self.db.proposal(&id)
    }

    pub(super) fn proposal_decide(&self, params: Value, accept: bool) -> Result<Value, RpcErr> {
        let Id { id } = decode(params)?;
        if accept {
            let who = principal::require_principal()?;
            return self.save_ritual_as(&who, inscribe::SaveSource::Proposal { id: &id });
        }
        self.proposal_decide_inner(&id, false)
    }

    /// Execute a proposal decision inside an immediate transaction.
    ///
    /// **Caller invariant:** when `accept == true`, ONLY `Core::save_ritual_as`
    /// may call this helper, after authorizing `Act::Save { ritual }`. Direct
    /// callers may only pass `accept == false` (reject).
    pub(super) fn proposal_decide_inner(&self, id: &str, accept: bool) -> Result<Value, RpcErr> {
        let id = id.to_string();
        let status = if accept { "accepted" } else { "rejected" };
        let mut db = self.db.lock().unwrap();
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage_error)?;
        let (name, hash, prior, canonical, review): (String, String, String, String, String) = tx
            .query_row(
                "SELECT name, hash, status, def, review FROM ritual_proposals WHERE id=?1",
                [&id],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                    ))
                },
            )
            .optional()
            .map_err(storage_error)?
            .ok_or_else(|| RpcErr::not_found(format!("no ritual proposal `{id}`")))?;

        let mut result = Proposal {
            id: id.clone(),
            name: name.clone(),
            hash: hash.clone(),
            status: status.into(),
        }
        .summary();
        if prior == status {
            if accept {
                let version: u32 = tx
                    .query_row(
                        "SELECT version FROM rituals WHERE name=?1 AND version=1 AND hash=?2",
                        params![name, hash],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(storage_error)?
                    .ok_or_else(|| {
                        RpcErr::new("storage_failed", 11, "accepted proposal version is missing")
                    })?;
                result["version"] = json!(version);
            }
            return Ok(result);
        }
        if prior != "pending" {
            return Err(RpcErr::conflict(format!(
                "ritual proposal `{id}` is already {prior}"
            )));
        }

        if accept {
            let direct_occupied: bool = tx.query_row(
                "SELECT EXISTS (SELECT 1 FROM rituals WHERE name=?1)
                     OR EXISTS (SELECT 1 FROM ritual_removals WHERE name=?1)
                     OR EXISTS (SELECT 1 FROM grants WHERE ritual=?1)",
                [&name],
                |row| row.get(0),
            ).map_err(storage_error)?;
            let familiar_occupied = if direct_occupied {
                true
            } else {
                let mut st = tx
                    .prepare("SELECT json_each.value FROM familiars, json_each(familiars.allowed)")
                    .map_err(storage_error)?;
                let mut rows = st.query([]).map_err(storage_error)?;
                let mut hit = false;
                while let Some(row) = rows.next().map_err(storage_error)? {
                    let pat: String = row.get(0).map_err(storage_error)?;
                    if pat != "*"
                        && !pat.starts_with("pact:")
                        && !pat.starts_with("attune:")
                        && crate::scope::pattern_covers(&pat, &name)
                    {
                        hit = true;
                        break;
                    }
                }
                hit
            };
            let rbac_occupied = if familiar_occupied {
                true
            } else {
                let mut st = tx
                    .prepare("SELECT resource_pattern FROM rbac_role_permissions WHERE resource_type='ritual'")
                    .map_err(storage_error)?;
                let mut rows = st.query([]).map_err(storage_error)?;
                let mut hit = false;
                while let Some(row) = rows.next().map_err(storage_error)? {
                    let pat: String = row.get(0).map_err(storage_error)?;
                    if pat != "*" && crate::scope::pattern_covers(&pat, &name) {
                        hit = true;
                        break;
                    }
                }
                hit
            };
            if direct_occupied || familiar_occupied || rbac_occupied {
                return Err(RpcErr::conflict(format!(
                    "cannot accept proposal for `{name}`: the name already has a saved ritual, an effaced one, or name-scoped authority"
                )));
            }
            let def = ritual::decode_stored(&canonical).map_err(|e| {
                RpcErr::new(
                    "storage_failed",
                    11,
                    format!("invalid stored proposal: {e}"),
                )
            })?;
            let snapshot: Value = serde_json::from_str(&review).map_err(|e| {
                RpcErr::new(
                    "storage_failed",
                    11,
                    format!("invalid stored proposal review: {e}"),
                )
            })?;
            if def.ritual != name
                || (ritual::content_hash(&def) != hash && ritual::legacy_content_hash(&def) != hash)
                || sha256_hex(canonical.as_bytes()) != hash
            {
                return Err(RpcErr::new(
                    "storage_failed",
                    11,
                    "stored proposal does not match its name and hash",
                ));
            }
            let children = check_pins(&def, &|name, version| {
                Store::ritual_in(&tx, name, Some(version))
            })?;
            let (effects, return_types, _warnings) = ritual::validate_with_return_types_cfg(
                &def,
                &|name, version| Store::ritual_in(&tx, name, version).ok().flatten(),
                &self.cfg,
                self.cfg.max_depth(),
            )
            .map_err(|errors| RpcErr::conflict(ritual::contract_message(&errors)))?;
            if snapshot["children"] != children
                || snapshot["effects"] != json!(effects)
                || snapshot["return_types"] != json!(return_types)
            {
                return Err(RpcErr::conflict(
                    "the compiled ritual contract has changed since submission",
                ));
            }
            let version: u32 = tx.query_row(
                "INSERT INTO rituals (name, version, hash, def, created) VALUES (?1, 1, ?2, ?3, ?4)
                 RETURNING version",
                params![name, hash, canonical, now_ms()],
                |row| row.get(0),
            ).map_err(storage_error)?;
            result["version"] = json!(version);
        }
        tx.execute(
            "UPDATE ritual_proposals SET status=?2 WHERE id=?1",
            params![id, status],
        )
        .map_err(storage_error)?;
        let action = if accept {
            "proposal.accept"
        } else {
            "proposal.reject"
        };
        audit::append_audit_tx(
            &tx,
            &self.key,
            &audit::current_actor(),
            action,
            &id,
            "ok",
            &result,
        )
        .map_err(storage_error)?;
        tx.commit().map_err(storage_error)?;
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_home::Home;
    use super::*;

    const DRAFT: &str = r#"# Keep this comment in the proposal source.
ritual: proposed-write
inputs:
  text: {type: string, default: sample, user_only: true}
reagents:
  file: {select: [write_text]}
requires:
  - {reagent: file, action: write_text, on: {root: /srv/proposal-test}}
mana: {requests: 0, tool_calls: 1}
steps:
  - id: write
    operation: file.write_text
    hold: true
    arguments: {root: /srv/proposal-test, path: out.txt, text: '${inputs.text}'}
"#;

    const TRIM: &str = "steps:\n  - {id: trim, operation: data.trim, arguments: {text: sample}}\n";

    fn submit(home: &Home, definition: &str) -> Value {
        home.call("propose_ritual", json!({"definition": definition}))
            .unwrap()
    }

    #[test]
    fn review_and_accept_use_the_compiled_snapshot_without_authority() {
        let home = Home::new("");
        let compiled = home.call("compile", json!({"definition": DRAFT})).unwrap();
        let proposed = submit(&home, DRAFT);
        assert_eq!(proposed["hash"], compiled["hash"]);
        assert_eq!(proposed["status"], "pending");
        assert_eq!(proposed.as_object().unwrap().len(), 4);
        assert_eq!(submit(&home, DRAFT), proposed);
        assert!(home
            .core
            .load_ritual("proposed-write", None)
            .unwrap()
            .is_none());

        let home = home.restart();
        let id = json!({"id": proposed["id"]});
        let shown = home.call("proposal_show", id.clone()).unwrap();
        assert_eq!(shown["definition"], DRAFT);
        assert_eq!(shown["submitter"], "local:owner");
        assert!(shown["created"].as_i64().unwrap() > 0);
        assert_eq!(
            shown["review"]["requires"],
            compiled["definition"]["requires"]
        );
        assert_eq!(shown["review"]["effects"], compiled["effects"]);
        assert_eq!(shown["review"]["mana"]["requests"], 0);
        assert_eq!(shown["review"]["inputs"]["text"]["user_only"], true);
        let listed = home.call("proposal_list", json!({})).unwrap();
        assert_eq!(listed[0]["submitter"], shown["submitter"]);
        assert_eq!(listed[0]["created"], shown["created"]);
        assert!(listed[0].get("definition").is_none());

        let accepted = home.call("proposal_accept", id.clone()).unwrap();
        assert_eq!(accepted["version"], 1);
        assert_eq!(accepted["hash"], proposed["hash"]);
        assert_eq!(accepted["status"], "accepted");
        assert_eq!(home.call("proposal_accept", id.clone()).unwrap(), accepted);
        assert_eq!(
            home.call("proposal_reject", id.clone()).unwrap_err().code,
            "state_conflict"
        );
        assert_eq!(submit(&home, DRAFT)["status"], "accepted");
        assert_eq!(home.call("proposal_list", json!({})).unwrap(), json!([]));
        assert_eq!(home.call("proposal_show", id).unwrap()["definition"], DRAFT);
        let stored = home
            .call("ritual_read", json!({"name":"proposed-write", "version":1}))
            .unwrap();
        assert_eq!(stored["definition"], compiled["definition"]);
        assert_eq!(stored["hash"], compiled["hash"]);
        assert_eq!(stored["grants"], json!([]));
        assert_eq!(home.call("audit_verify", json!({})).unwrap()["ok"], true);
    }

    #[test]
    fn deciding_a_full_queue_makes_room_and_preserves_the_decision() {
        let home = Home::new("");
        let first_source = format!("ritual: queued-0\n{TRIM}");
        let first = submit(&home, &first_source);
        for n in 1..MAX_PENDING {
            submit(&home, &format!("ritual: queued-{n}\n{TRIM}"));
        }
        let next = format!("ritual: queued-next\n{TRIM}");
        assert_eq!(
            home.call("propose_ritual", json!({"definition": next}))
                .unwrap_err()
                .code,
            "state_conflict"
        );
        assert_eq!(submit(&home, &first_source), first);
        let id = json!({"id": first["id"]});
        let rejected = home.call("proposal_reject", id.clone()).unwrap();
        assert_eq!(rejected["status"], "rejected");
        assert_eq!(submit(&home, &next)["status"], "pending");
        assert_eq!(
            home.call("proposal_list", json!({}))
                .unwrap()
                .as_array()
                .unwrap()
                .len() as i64,
            MAX_PENDING
        );
        assert_eq!(home.call("proposal_reject", id.clone()).unwrap(), rejected);
        assert_eq!(
            home.call("proposal_show", id.clone()).unwrap()["status"],
            "rejected"
        );
        assert_eq!(
            home.call("proposal_accept", id).unwrap_err().code,
            "state_conflict"
        );
        assert!(home.core.load_ritual("queued-0", None).unwrap().is_none());
    }

    #[test]
    fn acceptance_refuses_existing_versions_and_dormant_name_authority() {
        let home = Home::new("");
        home.call("familiar_new", json!({"name":"old"})).unwrap();
        {
            let db = home.core.db.lock().unwrap();
            db.execute("INSERT INTO rituals (name,version,hash,def,created) VALUES ('old-name',3,'old','{}',0)", []).unwrap();
            db.execute("INSERT INTO grants (ritual, grant_json, created) VALUES ('old-grant','{}',0)", [])
                .unwrap();
            db.execute(
                "UPDATE familiars SET allowed='[\"old-allowance\"]' WHERE name='old'",
                [],
            )
            .unwrap();
            db.execute("INSERT INTO rbac_role_permissions VALUES ('admin','ritual','old-permission','invoke')", []).unwrap();
        }
        for name in ["old-name", "old-grant", "old-allowance", "old-permission"] {
            let proposal = submit(&home, &format!("ritual: {name}\n{TRIM}"));
            let id = json!({"id": proposal["id"]});
            assert_eq!(
                home.call("proposal_accept", id.clone()).unwrap_err().code,
                "state_conflict"
            );
            assert_eq!(home.call("proposal_show", id).unwrap()["status"], "pending");
            assert!(home.core.load_ritual(name, Some(1)).unwrap().is_none());
        }
    }

    #[test]
    fn two_pending_proposals_cannot_both_inscribe_the_same_name() {
        let home = Home::new("");
        let a = submit(&home, &format!("ritual: same\n{TRIM}"));
        let b = submit(&home, &format!("ritual: same\ndescription: second\n{TRIM}"));
        let (a, b) = std::thread::scope(|scope| {
            let a = scope.spawn(|| home.call("proposal_accept", json!({"id": a["id"]})));
            let b = scope.spawn(|| home.call("proposal_accept", json!({"id": b["id"]})));
            (a.join().unwrap(), b.join().unwrap())
        });
        let (accepted, denied) = if a.is_ok() { (a, b) } else { (b, a) };
        assert_eq!(denied.unwrap_err().code, "state_conflict");
        let (version, hash, _) = home.core.load_ritual("same", None).unwrap().unwrap();
        assert_eq!(version, 1);
        assert_eq!(accepted.unwrap()["hash"], hash);
    }

    #[test]
    fn input_is_a_bounded_inline_definition() {
        let home = Home::new("");
        for input in [
            json!({"definition": {"ritual": "object", "steps": []}}),
            json!({"definition": "x".repeat(MAX_PROPOSAL_DEFINITION_BYTES + 1)}),
            json!({"definition": "ritual: bound\nbindings: {notes: {document: /must-not-read}}\nsteps: []\n"}),
            json!({"definition": "ritual: fine\nsteps: []\n", "path": "host.yaml"}),
        ] {
            assert_eq!(home.call("propose_ritual", input).unwrap_err().exit, 2);
        }
        assert_eq!(home.call("proposal_list", json!({})).unwrap(), json!([]));
    }
}
