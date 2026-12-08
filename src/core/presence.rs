//! Core-side owner presence enforcement: closed RPC gate table, single-use
//! intent-bound challenges, fail-closed policy loading, and per-key counter
//! monotonicity.

use super::*;
use crate::presence::{
    self, EnrolledKey, PolicyLoad, PolicySource, PresencePolicy, PRESENCE_HINT, PRESENCE_NAMESPACE,
};
use rand_core::{OsRng, RngCore};

/// Challenge validity window: 120 seconds.
const CHALLENGE_TTL_MS: i64 = 120_000;
const META_ENROLLED_KEY: &str = "presence_enrolled";

/// Classification of a core RPC method under owner presence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RpcGate {
    /// Never requires a presence touch (reads, runs under existing grants,
    /// power-reducing acts like revoke/deny/reject).
    Open,
    /// Always requires a presence touch once owner presence is enrolled.
    Gated,
    /// Depends on the request parameters (`petition_decide` when `permit: true`,
    /// `fence_resolve` when `action == "clear"`).
    Conditional,
}

/// Closed classification of every core RPC method in `Core::dispatch`.
///
/// Any method absent from this table defaults to `Gated` (fail-closed) once
/// presence is enrolled, and `every_core_dispatch_method_is_classified` fails
/// CI whenever a new RPC is added without classifying it here.
pub(crate) const RPC_GATES: &[(&str, RpcGate)] = &[
    // Jobs & rites (execution under existing grants / read-only)
    ("job_create", RpcGate::Open),
    ("job_work", RpcGate::Open),
    ("job_status", RpcGate::Open),
    ("job_item", RpcGate::Open),
    ("job_retry", RpcGate::Open),
    ("rite_rehearse", RpcGate::Open),
    ("rite_start", RpcGate::Open),
    ("rite_advance", RpcGate::Open),
    ("rite_list", RpcGate::Open),
    ("rite_show", RpcGate::Open),
    ("rite_events", RpcGate::Open),
    ("rite_falsify", RpcGate::Open),
    ("rite_assert", RpcGate::Open),
    // Diagnostics, reads, and audit/chain verification
    ("ping", RpcGate::Open),
    ("identity", RpcGate::Open),
    ("epitaph_get", RpcGate::Open),
    ("epitaph_reveal", RpcGate::Open),
    ("epitaph_export", RpcGate::Open),
    ("epitaph_prove", RpcGate::Open),
    ("chain_head", RpcGate::Open),
    ("chain_verify", RpcGate::Open),
    ("audit_list", RpcGate::Open),
    ("audit_verify", RpcGate::Open),
    ("audit_export", RpcGate::Open),
    ("dataset_export", RpcGate::Open),
    ("audit_prune", RpcGate::Gated),
    // Witnessing and peers: adding/dropping trust anchors is gated; reading/submitting is open
    ("witness_accept", RpcGate::Gated),
    ("witness_list", RpcGate::Open),
    ("witness_drop", RpcGate::Gated),
    ("witness_to", RpcGate::Open),
    ("witness_tsa", RpcGate::Open),
    ("witness_compare", RpcGate::Open),
    ("peer_add", RpcGate::Gated),
    ("peer_list", RpcGate::Open),
    ("pool_list", RpcGate::Open),
    ("pool_draws", RpcGate::Open),
    ("pool_kill", RpcGate::Gated),
    ("peer_remove", RpcGate::Gated),
    // Familiars: admission & allow are gated; disallow/revoke/list are open
    ("familiar_new", RpcGate::Gated),
    ("familiar_add", RpcGate::Gated),
    ("familiar_register_grant", RpcGate::Gated),
    ("familiar_list", RpcGate::Open),
    ("familiar_allow", RpcGate::Gated),
    ("familiar_disallow", RpcGate::Open),
    ("familiar_revoke", RpcGate::Open),
    // Operators, org charters, and RBAC: adding/binding/activating is gated; revoking/unbinding/listing is open
    ("operator_new", RpcGate::Gated),
    ("operator_add", RpcGate::Gated),
    ("operator_list", RpcGate::Open),
    ("operator_revoke", RpcGate::Open),
    ("org_init", RpcGate::Gated),
    ("org_admit", RpcGate::Gated),
    ("org_activate", RpcGate::Gated),
    ("org_tree", RpcGate::Open),
    ("rbac_role_create", RpcGate::Gated),
    ("rbac_permission_grant", RpcGate::Gated),
    ("rbac_permission_revoke", RpcGate::Open),
    ("rbac_actor_bind", RpcGate::Gated),
    ("rbac_actor_unbind", RpcGate::Open),
    ("rbac_list", RpcGate::Open),
    // Pacts: agreement & delivery acceptance (both paths) are gated; decline/reject/end/unadmit/read/call are open
    ("pact_admit", RpcGate::Gated),
    ("pact_offer", RpcGate::Open),
    ("pact_fetch", RpcGate::Open),
    ("pact_agree", RpcGate::Gated),
    ("pact_decline", RpcGate::Open),
    ("pact_list", RpcGate::Open),
    ("pact_show", RpcGate::Open),
    ("pact_poll", RpcGate::Open),
    ("pact_call", RpcGate::Open),
    ("pact_call_status", RpcGate::Open),
    ("pact_limit", RpcGate::Open),
    ("pact_accept", RpcGate::Gated),
    ("pact_end", RpcGate::Open),
    ("pact_history", RpcGate::Open),
    ("pact_export", RpcGate::Open),
    ("pact_verify", RpcGate::Open),
    ("pact_reject", RpcGate::Open),
    ("pact_unadmit", RpcGate::Open),
    // Reliquary (inscribing grants zero authority)
    ("reliquary_publish", RpcGate::Open),
    ("reliquary_retract", RpcGate::Open),
    ("reliquary_add_peer", RpcGate::Gated),
    ("reliquary_remove_peer", RpcGate::Open),
    ("reliquary_list", RpcGate::Open),
    ("reliquary_show", RpcGate::Open),
    ("reliquary_inscribe", RpcGate::Open),
    ("reliquary_export", RpcGate::Open),
    ("reliquary_import", RpcGate::Open),
    // Ritual execution, inscription, and inspection
    ("invoke", RpcGate::Open),
    ("attune.probe", RpcGate::Open),
    ("rehearse", RpcGate::Open),
    ("wait", RpcGate::Open),
    ("get", RpcGate::Open),
    ("events", RpcGate::Open),
    ("cancel", RpcGate::Open),
    ("list", RpcGate::Open),
    ("inscribe", RpcGate::Open),
    ("rituals", RpcGate::Open),
    ("ritual_read", RpcGate::Open),
    // Effacing a saved ritual withdraws capability like `revoke`: its grants
    // go with it and run history is untouched.
    ("ritual_remove", RpcGate::Open),
    // Grants: creation/confirmation are gated; check/list/revoke are open
    ("grant", RpcGate::Gated),
    ("grant_confirm", RpcGate::Gated),
    ("grant_check", RpcGate::Open),
    ("grant_list", RpcGate::Open),
    ("revoke", RpcGate::Open),
    // Testing, assays, proposals, sessions, experiments
    ("assay", RpcGate::Open),
    ("assay_compare", RpcGate::Open),
    ("compile", RpcGate::Open),
    ("propose_ritual", RpcGate::Open),
    ("proposal_list", RpcGate::Open),
    ("proposal_show", RpcGate::Open),
    ("proposal_accept", RpcGate::Gated),
    ("proposal_reject", RpcGate::Open),
    ("drill", RpcGate::Open),
    ("drill_inline", RpcGate::Open),
    ("drill_draft", RpcGate::Open),
    ("revive", RpcGate::Open),
    ("recast", RpcGate::Open),
    ("session_open", RpcGate::Open),
    ("session_list", RpcGate::Open),
    ("session_get", RpcGate::Open),
    ("session_close", RpcGate::Open),
    ("session_soul", RpcGate::Open),
    ("session_bind", RpcGate::Open),
    ("session_imbue", RpcGate::Open),
    ("session_bid", RpcGate::Open),
    ("session_lethe", RpcGate::Open),
    ("session_inscribe", RpcGate::Open),
    ("experiment_sweep", RpcGate::Open),
    ("experiment_judge", RpcGate::Open),
    ("experiment_weigh", RpcGate::Open),
    // Fences & petitions: conditional on sub-action
    ("fence_list", RpcGate::Open),
    ("fence_resolve", RpcGate::Conditional),
    ("petitions", RpcGate::Open),
    ("petition_decide", RpcGate::Conditional),
    ("petition_request", RpcGate::Open),
    // Possessions, gleaning, contracts, tools, shutdown
    ("possession_start", RpcGate::Open),
    ("possession_end", RpcGate::Open),
    ("possession_list", RpcGate::Open),
    ("glean", RpcGate::Open),
    ("contract", RpcGate::Open),
    ("tools", RpcGate::Open),
    ("shutdown", RpcGate::Open),
    // Owner presence RPCs
    ("presence_status", RpcGate::Open),
    ("presence_challenge", RpcGate::Open),
    ("presence_remove", RpcGate::Gated),
];

/// Return whether `method` with `params` requires owner presence once enrolled.
/// Unclassified methods default to `true` (default deny).
pub(crate) fn method_requires_presence(method: &str, params: &Value) -> bool {
    let gate = RPC_GATES
        .iter()
        .find(|(m, _)| *m == method)
        .map(|(_, g)| *g);
    match gate {
        Some(RpcGate::Open) => false,
        Some(RpcGate::Gated) | None => true,
        Some(RpcGate::Conditional) => match method {
            "petition_decide" => params["permit"].as_bool().unwrap_or(true),
            "fence_resolve" => params["action"].as_str() == Some("clear"),
            _ => true,
        },
    }
}

/// Outstanding single-use challenge held in core memory (invalidated on restart).
#[derive(Debug, Clone)]
pub(crate) struct PendingChallenge {
    pub method: String,
    pub manifest_hash: String,
    pub expires_at: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ChallengeRequest {
    method: String,
    #[serde(default = "empty_object")]
    params: Value,
}

impl requests::Validate for ChallengeRequest {
    fn validate(&self) -> Result<(), String> {
        if self.method.trim().is_empty() {
            return Err("method must not be empty".into());
        }
        Ok(())
    }
}

fn empty_object() -> Value {
    json!({})
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PresenceProof {
    nonce: String,
    signature: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RemoveKeyRequest {
    key_id: String,
}

impl requests::Validate for RemoveKeyRequest {
    fn validate(&self) -> Result<(), String> {
        if self.key_id.trim().is_empty() {
            return Err("key_id must not be empty".into());
        }
        Ok(())
    }
}

enum EffectivePolicy {
    NotEnrolled,
    Enrolled(PresencePolicy),
}

impl Core {
    #[cfg(test)]
    pub(crate) fn set_presence_policy_source(&self, source: PolicySource) {
        *self.presence_policy_source.lock().unwrap() = source;
    }

    fn policy_source(&self) -> PolicySource {
        self.presence_policy_source.lock().unwrap().clone()
    }

    fn is_presence_enrolled_meta(&self) -> Result<bool, RpcErr> {
        let db = self.db.lock().unwrap();
        let val: Option<String> = db
            .query_row(
                "SELECT value FROM core_meta WHERE key = ?1",
                params![META_ENROLLED_KEY],
                |r| r.get(0),
            )
            .optional()
            .map_err(storage_error)?;
        Ok(val.as_deref() == Some("1"))
    }

    fn mark_presence_enrolled_meta(&self) -> Result<(), RpcErr> {
        let db = self.db.lock().unwrap();
        db.execute(
            "INSERT OR REPLACE INTO core_meta (key, value) VALUES (?1, '1')",
            params![META_ENROLLED_KEY],
        )
        .map_err(storage_error)?;
        Ok(())
    }

    /// Resolve the active presence policy, failing closed if enrolment happened
    /// and the policy file is missing, unreadable, invalid, or improperly owned.
    fn effective_presence_policy(&self) -> Result<EffectivePolicy, RpcErr> {
        let source = self.policy_source();
        let core_id = self.key.public().id();
        let was_enrolled = self.is_presence_enrolled_meta()?;

        match presence::load_policy(&source) {
            PolicyLoad::Absent => {
                if was_enrolled {
                    Err(RpcErr::new(
                        "not_authorized",
                        4,
                        format!(
                            "owner presence was enrolled, but policy file `{}` is missing; refusing gated act (fail closed)",
                            source.path().display()
                        ),
                    ))
                } else {
                    Ok(EffectivePolicy::NotEnrolled)
                }
            }
            PolicyLoad::Invalid(reason) => Err(RpcErr::new(
                "not_authorized",
                4,
                format!("owner presence policy invalid (fail closed): {reason}"),
            )),
            PolicyLoad::Valid(policy) => {
                if !policy.governs_core(&core_id) {
                    if was_enrolled {
                        return Err(RpcErr::new(
                            "not_authorized",
                            4,
                            format!(
                                "owner presence policy `{}` no longer lists this core (`{core_id}`); refusing gated act (fail closed)",
                                source.path().display()
                            ),
                        ));
                    }
                    return Ok(EffectivePolicy::NotEnrolled);
                }
                if policy.keys.is_empty() {
                    return Err(RpcErr::new(
                        "not_authorized",
                        4,
                        format!(
                            "owner presence policy `{}` has no enrolled keys for this core (fail closed); run `sudo summonr presence reset` to recover",
                            source.path().display()
                        ),
                    ));
                }
                if !was_enrolled {
                    self.mark_presence_enrolled_meta()?;
                }
                Ok(EffectivePolicy::Enrolled(policy))
            }
        }
    }

    /// Recompute a ritual's current definition hash and the hashes of its pinned
    /// child rituals directly from stored definitions (never trusting stored
    /// hash columns alone).
    fn ritual_manifest_binding(&self, ritual_name: &str) -> Result<(Option<String>, Vec<Value>), RpcErr> {
        let Some((_, _, root_def)) = self.load_ritual(ritual_name, None)? else {
            return Ok((None, Vec::new()));
        };
        let root_hash = ritual::content_hash(&root_def);
        let mut queue = std::collections::VecDeque::new();
        let mut seen = std::collections::BTreeSet::new();
        let mut pinned = Vec::new();

        fn push_refs(steps: &[ritual::Step], queue: &mut std::collections::VecDeque<(String, Option<u32>)>) {
            for s in steps {
                if let Some(r) = &s.ritual {
                    queue.push_back((r.clone(), s.version));
                }
                for inner in [&s.steps, &s.then, &s.otherwise, &s.fallback].into_iter().flatten() {
                    push_refs(inner, queue);
                }
            }
        }
        push_refs(&root_def.steps, &mut queue);
        push_refs(&root_def.finally, &mut queue);

        while let Some((child_name, child_ver)) = queue.pop_front() {
            if !seen.insert((child_name.clone(), child_ver)) {
                continue;
            }
            if let Some((ver, _, child_def)) = self.load_ritual(&child_name, child_ver)? {
                let child_hash = ritual::content_hash(&child_def);
                push_refs(&child_def.steps, &mut queue);
                push_refs(&child_def.finally, &mut queue);
                pinned.push(json!({
                    "name": child_name,
                    "version": ver,
                    "hash": child_hash,
                }));
            }
        }
        pinned.sort_by(|a, b| {
            a["name"]
                .as_str()
                .cmp(&b["name"].as_str())
                .then_with(|| a["version"].as_u64().cmp(&b["version"].as_u64()))
        });
        Ok((Some(root_hash), pinned))
    }

    /// Build the canonical action manifest, its SHA-256 hex digest, and a
    /// one-line human summary rendered strictly from canonical fields (never
    /// from model-written text).
    pub(super) fn build_presence_manifest(
        &self,
        method: &str,
        params: &Value,
    ) -> Result<(Value, String, String), RpcErr> {
        let (summary, details) = match method {
            "grant" => {
                let ritual = params["ritual"].as_str().unwrap_or("");
                let scopes = params["scopes"].as_array().map(Vec::len).unwrap_or(0);
                let (ritual_hash, pinned_children) = self.ritual_manifest_binding(ritual)?;
                let hash_tag = ritual_hash
                    .as_deref()
                    .map(|h| format!(" (hash {}…)", &h[..h.len().min(12)]))
                    .unwrap_or_default();
                let summary = format!("Grant authority to ritual `{ritual}`{hash_tag} ({scopes} scope(s))");
                (
                    summary,
                    json!({
                        "params": params,
                        "ritual_hash": ritual_hash,
                        "pinned_children": pinned_children,
                    }),
                )
            }
            "grant_confirm" => {
                let ritual = params["ritual"].as_str().unwrap_or("");
                let (ritual_hash, pinned_children) = self.ritual_manifest_binding(ritual)?;
                let hash_shown = ritual_hash
                    .as_deref()
                    .map(|h| format!("{}…", &h[..h.len().min(12)]))
                    .or_else(|| params["expected_hash"].as_str().map(str::to_string))
                    .unwrap_or_else(|| "(current)".into());
                let summary = format!("Confirm paused grants on ritual `{ritual}` (hash {hash_shown})");
                (
                    summary,
                    json!({
                        "params": params,
                        "ritual_hash": ritual_hash,
                        "pinned_children": pinned_children,
                    }),
                )
            }
            "proposal_accept" => {
                let id = params["id"].as_str().unwrap_or("");
                let row: Option<(String, String)> = self
                    .db
                    .lock()
                    .unwrap()
                    .query_row(
                        "SELECT name, hash FROM ritual_proposals WHERE id = ?1",
                        params![id],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()
                    .map_err(storage_error)?;
                let (summary, details) = match row {
                    Some((name, hash)) => (
                        format!("Accept proposal `{id}`: ritual `{name}` (hash {hash})"),
                        json!({"id": id, "name": name, "hash": hash}),
                    ),
                    None => (format!("Accept proposal `{id}`"), json!({"id": id})),
                };
                (summary, details)
            }
            "petition_decide" => {
                let ids: Vec<String> = params["ids"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect();
                let mut items = Vec::new();
                {
                    let db = self.db.lock().unwrap();
                    for id in &ids {
                        let row: Option<(String, String, String, Option<String>)> = db
                            .query_row(
                                "SELECT ritual, operation, arguments, digest FROM petitions WHERE id = ?1",
                                params![id],
                                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                            )
                            .optional()
                            .map_err(storage_error)?;
                        if let Some((ritual, operation, arguments, digest)) = row {
                            items.push(json!({
                                "id": id,
                                "ritual": ritual,
                                "operation": operation,
                                "arguments": parse_json(Some(arguments)).unwrap_or(Value::Null),
                                "digest": digest,
                            }));
                        } else {
                            items.push(json!({"id": id}));
                        }
                    }
                }
                let summary = if items.len() == 1 {
                    let it = &items[0];
                    format!(
                        "Permit petition `{}`: {} for `{}`",
                        it["id"].as_str().unwrap_or(""),
                        it["operation"].as_str().unwrap_or("?"),
                        it["ritual"].as_str().unwrap_or("?"),
                    )
                } else {
                    format!("Permit {} petition(s): {}", ids.len(), ids.join(", "))
                };
                (
                    summary,
                    json!({
                        "permit": params["permit"],
                        "unbound": params["unbound"].as_bool().unwrap_or(false),
                        "items": items,
                    }),
                )
            }
            "fence_resolve" => {
                let key = params["fence_key"].as_str().unwrap_or("");
                let action = params["action"].as_str().unwrap_or("");
                let summary = if action == "clear" {
                    format!("Clear fence `{key}`")
                } else {
                    format!("Resolve fence `{key}` -> {action}")
                };
                (summary, json!({"fence_key": key, "action": action}))
            }
            "familiar_new" | "familiar_add" | "familiar_allow" => {
                let name = params["name"].as_str().unwrap_or("");
                (format!("Authorize `{method}` for familiar `{name}`"), params.clone())
            }
            "familiar_register_grant" => {
                let name = params["grant"]["name"].as_str().unwrap_or("");
                (
                    format!("Register signed familiar grant for `{name}`"),
                    params.clone(),
                )
            }
            "pact_agree" | "pact_accept" | "pact_admit" => {
                let name = params["pact"]
                    .as_str()
                    .or_else(|| params["name"].as_str())
                    .unwrap_or("");
                (format!("Authorize `{method}` on pact `{name}`"), params.clone())
            }
            "witness_accept" | "witness_drop" | "peer_add" | "peer_remove" => {
                let name = params["name"].as_str().unwrap_or("");
                (format!("Authorize `{method}` for `{name}`"), params.clone())
            }
            "presence_remove" => {
                let key_id = params["key_id"].as_str().unwrap_or("");
                (
                    format!("Remove enrolled presence key `{key_id}`"),
                    json!({"key_id": key_id}),
                )
            }
            _ => (format!("Authorize `{method}`"), params.clone()),
        };

        let manifest = json!({
            "v": 1,
            "act": method,
            "summary": summary,
            "details": details,
        });
        let manifest_hash = crate::util::canonical_sha256(&manifest);
        Ok((manifest, manifest_hash, summary))
    }

    fn signed_payload(
        method: &str,
        manifest_hash: &str,
        nonce: &str,
        core_id: &str,
        expires_at: i64,
    ) -> String {
        crate::util::canonical_json(&json!({
            "v": 1,
            "act": method,
            "manifest_hash": manifest_hash,
            "nonce": nonce,
            "core_id": core_id,
            "expires_at": expires_at,
        }))
    }

    /// RPC `presence_challenge`: issue a single-use, 120-second challenge bound
    /// to the canonical manifest of `(method, params)`.
    pub(super) fn presence_challenge(&self, p: Value) -> Result<Value, RpcErr> {
        let req: ChallengeRequest = decode(p)?;
        if req.method.trim().is_empty() {
            return Err(RpcErr::invalid("`method` is required"));
        }
        let (manifest, manifest_hash, summary) =
            self.build_presence_manifest(&req.method, &req.params)?;
        let mut raw_nonce = [0u8; 32];
        OsRng.fill_bytes(&mut raw_nonce);
        let nonce = crate::util::hex(&raw_nonce);
        let now = now_ms();
        let expires_at = now + CHALLENGE_TTL_MS;
        let core_id = self.key.public().id();

        let mut challenges = self.presence_challenges.lock().unwrap();
        // Prune expired challenges opportunistically.
        challenges.retain(|_, c| c.expires_at > now);
        challenges.insert(
            nonce.clone(),
            PendingChallenge {
                method: req.method.clone(),
                manifest_hash: manifest_hash.clone(),
                expires_at,
            },
        );
        drop(challenges);

        let payload =
            Self::signed_payload(&req.method, &manifest_hash, &nonce, &core_id, expires_at);
        Ok(json!({
            "nonce": nonce,
            "core_id": core_id,
            "expires_at": expires_at,
            "namespace": PRESENCE_NAMESPACE,
            "manifest": manifest,
            "manifest_hash": manifest_hash,
            "summary": summary,
            "payload": payload,
        }))
    }

    /// RPC `presence_status`: inspect enrolment state, keys, counters, and
    /// whether the core sees a valid root-owned policy file.
    pub(super) fn presence_status(&self, p: Value) -> Result<Value, RpcErr> {
        let _: requests::Empty = decode(p)?;
        let source = self.policy_source();
        let core_id = self.key.public().id();
        let was_enrolled = self.is_presence_enrolled_meta()?;

        let counters: HashMap<String, u32> = {
            let db = self.db.lock().unwrap();
            let mut st = db
                .prepare("SELECT key_id, last_counter FROM presence_counters")
                .map_err(storage_error)?;
            let rows = st
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, u32>(1)?)))
                .map_err(storage_error)?;
            rows.filter_map(Result::ok).collect()
        };

        let (policy_state, policy_error, governs_core, keys, mode) =
            match presence::load_policy(&source) {
                PolicyLoad::Absent => (
                    "absent",
                    if was_enrolled {
                        Some("policy file missing after enrolment (fail closed)".to_string())
                    } else {
                        None
                    },
                    false,
                    Vec::new(),
                    if was_enrolled { "fail_closed" } else { "not_enrolled" },
                ),
                PolicyLoad::Invalid(err) => (
                    "invalid",
                    Some(err),
                    false,
                    Vec::new(),
                    "fail_closed",
                ),
                PolicyLoad::Valid(policy) => {
                    let governs = policy.governs_core(&core_id);
                    let key_rows: Vec<Value> = policy
                        .keys
                        .iter()
                        .map(|k| {
                            json!({
                                "id": k.id,
                                "application": k.application,
                                "verify_required": k.verify_required,
                                "counter_supported": k.counter_supported,
                                "label": k.label,
                                "last_counter": counters.get(&k.id),
                            })
                        })
                        .collect();
                    let mode = if governs && !policy.keys.is_empty() {
                        "enrolled"
                    } else if was_enrolled {
                        "fail_closed"
                    } else {
                        "not_enrolled"
                    };
                    ("valid", None, governs, key_rows, mode)
                }
            };

        Ok(json!({
            "mode": mode,
            "enrolled": mode == "enrolled",
            "enrolled_recorded": was_enrolled,
            "core_id": core_id,
            "policy_path": source.path().display().to_string(),
            "policy_state": policy_state,
            "policy_error": policy_error,
            "governs_core": governs_core,
            "keys": keys,
        }))
    }

    /// RPC `presence_remove`: gated act to remove an enrolled key from the
    /// policy. Audits the removal and returns the updated policy document for
    /// the owner's root helper to install.
    pub(super) fn presence_remove(&self, p: Value) -> Result<Value, RpcErr> {
        let req: RemoveKeyRequest = decode(p)?;
        let EffectivePolicy::Enrolled(mut policy) = self.effective_presence_policy()? else {
            return Err(RpcErr::not_found(
                "owner presence is not enrolled on this core",
            ));
        };
        let before = policy.keys.len();
        policy.keys.retain(|k| k.id != req.key_id);
        if policy.keys.len() == before {
            return Err(RpcErr::not_found(format!(
                "no enrolled presence key `{}`",
                req.key_id
            )));
        }
        {
            let mut db = self.db.lock().unwrap();
            let tx = db.transaction().map_err(storage_error)?;
            self.audit_mutation(
                &tx,
                "presence.remove",
                &req.key_id,
                json!({"remaining_keys": policy.keys.len()}),
            )?;
            tx.commit().map_err(storage_error)?;
        }
        Ok(json!({
            "removed": req.key_id,
            "remaining_keys": policy.keys.len(),
            "updated_policy": policy,
        }))
    }

    /// Enforce owner presence at the mutation gate for `method` with `params`.
    pub(super) fn require_presence(
        &self,
        method: &str,
        params: &Value,
        proof: Option<Value>,
    ) -> Result<(), RpcErr> {
        if !method_requires_presence(method, params) {
            return Ok(());
        }
        let policy = match self.effective_presence_policy()? {
            EffectivePolicy::NotEnrolled => return Ok(()),
            EffectivePolicy::Enrolled(p) => p,
        };

        // Batch approval (`permit all`) must never apply gated petitions once
        // owner presence is enrolled: each gated petition needs an explicit ID.
        if method == "petition_decide"
            && params["permit"].as_bool() == Some(true)
            && params["all"].as_bool() == Some(true)
        {
            return Err(RpcErr::new(
                "not_authorized",
                4,
                "batch approval (`permit all`) cannot apply gated petitions while owner presence is enrolled; permit each petition by explicit ID",
            ));
        }

        let Some(proof_val) = proof else {
            return Err(RpcErr::new("not_authorized", 4, PRESENCE_HINT)
                .with(json!({"presence_required": true, "method": method})));
        };
        let proof: PresenceProof = serde_json::from_value(proof_val)
            .map_err(|e| RpcErr::new("not_authorized", 4, format!("invalid presence proof: {e}")))?;

        // Consume challenge atomically (single-use; replay fails immediately).
        let challenge = {
            let mut challenges = self.presence_challenges.lock().unwrap();
            challenges.remove(&proof.nonce)
        }
        .ok_or_else(|| {
            RpcErr::new(
                "not_authorized",
                4,
                "presence challenge nonce is unknown, already used, or invalidated by restart",
            )
        })?;

        let now = now_ms();
        if now > challenge.expires_at {
            return Err(RpcErr::new(
                "not_authorized",
                4,
                "presence challenge expired; request a fresh challenge and touch your key again",
            ));
        }
        if challenge.method != method {
            return Err(RpcErr::new(
                "not_authorized",
                4,
                format!(
                    "presence challenge was issued for `{}`, not `{method}`",
                    challenge.method
                ),
            ));
        }

        // Recompute canonical manifest at claim time and compare.
        let (_, recomputed_hash, _) = self.build_presence_manifest(method, params)?;
        if recomputed_hash != challenge.manifest_hash {
            return Err(RpcErr::new(
                "not_authorized",
                4,
                "presence signature manifest mismatch: the act parameters changed after the challenge was issued",
            ));
        }

        let core_id = self.key.public().id();
        let payload = Self::signed_payload(
            method,
            &challenge.manifest_hash,
            &proof.nonce,
            &core_id,
            challenge.expires_at,
        );
        let (verified, enrolled): (_, EnrolledKey) = presence::verify_against_policy(
            &proof.signature,
            payload.as_bytes(),
            PRESENCE_NAMESPACE,
            &policy,
        )
        .map_err(|e| RpcErr::new("not_authorized", 4, format!("presence verification failed: {e}")))?;

        // Check and persist monotonic counter atomically + record audit row.
        let mut db = self.db.lock().unwrap();
        let tx = db.transaction().map_err(storage_error)?;
        let last_counter: Option<u32> = tx
            .query_row(
                "SELECT last_counter FROM presence_counters WHERE key_id = ?1",
                params![verified.key_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(storage_error)?;
        presence::check_counter(verified.counter, last_counter, enrolled.counter_supported)
            .map_err(|e| {
                RpcErr::new("not_authorized", 4, format!("presence counter rejected: {e}"))
            })?;
        tx.execute(
            "INSERT OR REPLACE INTO presence_counters (key_id, last_counter) VALUES (?1, ?2)",
            params![verified.key_id, verified.counter],
        )
        .map_err(storage_error)?;
        self.audit_mutation(
            &tx,
            "presence.verified",
            method,
            json!({
                "key_id": verified.key_id,
                "counter": verified.counter,
                "flags": verified.flags,
                "manifest_hash": challenge.manifest_hash,
            }),
        )?;
        tx.commit().map_err(storage_error)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::test_home::Home;
    use crate::presence::test_vectors::TestSkKey;
    use crate::presence::{
        write_policy_atomic, PolicySource, PresencePolicy, SSH_SK_USER_PRESENCE_REQD,
    };
    use std::collections::BTreeSet;
    use std::os::unix::fs::PermissionsExt;

    fn enroll_test_key(h: &Home, key: &TestSkKey) -> std::path::PathBuf {
        let policy_path = h.root.join("presence-policy");
        let policy = PresencePolicy {
            version: 1,
            core_ids: vec![h.core.key.public().id()],
            keys: vec![key.enrolled(false, true)],
        };
        write_policy_atomic(&policy_path, &policy).unwrap();
        h.core
            .set_presence_policy_source(PolicySource::for_test(policy_path.clone(), false));
        policy_path
    }

    fn sign_act(
        h: &Home,
        key: &TestSkKey,
        method: &str,
        params: &Value,
        flags: u8,
        counter: u32,
    ) -> Value {
        let ch = h
            .call(
                "presence_challenge",
                json!({"method": method, "params": params}),
            )
            .unwrap();
        let payload = ch["payload"].as_str().unwrap();
        let sig = key.sign(PRESENCE_NAMESPACE, payload.as_bytes(), flags, counter);
        json!({"nonce": ch["nonce"], "signature": sig})
    }

    #[test]
    fn every_core_dispatch_method_is_classified() {
        let src = include_str!("../core.rs");
        let dispatch_start = src
            .find("pub(crate) fn dispatch(")
            .expect("Core::dispatch must exist");
        let dispatch_body = &src[dispatch_start..];
        let match_start = dispatch_body
            .find("let result = match method {")
            .expect("dispatch match must exist");
        let match_end = dispatch_body
            .find("other => Err(RpcErr::invalid")
            .expect("dispatch match end must exist");
        let block = &dispatch_body[match_start..match_end];

        let mut found = BTreeSet::new();
        for line in block.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with('"') && trimmed.contains("=>") {
                // Collect all quoted method names before `=>` or `if`
                let prefix = trimmed.split("=>").next().unwrap_or("");
                let prefix = prefix.split(" if ").next().unwrap_or(prefix);
                for part in prefix.split('|') {
                    let p = part.trim();
                    if p.starts_with('"') && p.ends_with('"') && p.len() >= 2 {
                        found.insert(p[1..p.len() - 1].to_string());
                    }
                }
            }
        }
        assert!(found.len() > 80, "expected full RPC list, got {}", found.len());

        let classified: BTreeSet<&str> = RPC_GATES.iter().map(|(m, _)| *m).collect();
        let missing: Vec<&String> = found
            .iter()
            .filter(|m| !classified.contains(m.as_str()))
            .collect();
        assert!(
            missing.is_empty(),
            "unclassified RPC method(s) in Core::dispatch: {missing:?}"
        );

        // Default deny: an unclassified method must be treated as gated.
        assert!(method_requires_presence("brand_new_unclassified_rpc", &json!({})));
    }

    #[test]
    fn before_enrolment_gated_acts_work_unsigned() {
        let h = Home::new("");
        let absent = h.root.join("no-policy-yet");
        h.core
            .set_presence_policy_source(PolicySource::for_test(absent, false));

        let status = h.call("presence_status", json!({})).unwrap();
        assert_eq!(status["enrolled"], false, "{status}");
        assert_eq!(status["mode"], "not_enrolled", "{status}");

        // Gated acts succeed unsigned before enrolment.
        h.call("familiar_new", json!({"name": "alice"})).unwrap();
    }

    #[test]
    fn after_enrolment_gated_acts_require_presence_and_power_reducing_stay_open() {
        let h = Home::new("");
        let key = TestSkKey::from_seed([11u8; 32], "ssh:summonr");
        enroll_test_key(&h, &key);

        let status = h.call("presence_status", json!({})).unwrap();
        assert_eq!(status["enrolled"], true, "{status}");
        assert_eq!(status["keys"].as_array().unwrap().len(), 1);

        // Unsigned gated act is refused with exit 4 and the exact hint.
        let err = h
            .call("familiar_new", json!({"name": "bob"}))
            .unwrap_err();
        assert_eq!(err.exit, 4, "{err:?}");
        assert!(err.message.contains(PRESENCE_HINT), "{err:?}");

        // With valid presence proof, gated act succeeds.
        let params = json!({"name": "bob"});
        let proof = sign_act(&h, &key, "familiar_new", &params, SSH_SK_USER_PRESENCE_REQD, 1);
        let mut signed_params = params.clone();
        signed_params["_presence"] = proof;
        h.call("familiar_new", signed_params).unwrap();

        // Power-reducing act (`familiar_revoke`) still works unsigned!
        h.call("familiar_revoke", json!({"name": "bob"})).unwrap();
    }

    #[test]
    fn rejects_missing_up_wrong_namespace_replay_expired_counter_and_manifest_mismatch() {
        let h = Home::new("");
        let key = TestSkKey::from_seed([22u8; 32], "ssh:summonr");
        enroll_test_key(&h, &key);

        let params = json!({"name": "carol"});

        // 1. Missing UP flag -> refused (exit 4).
        let no_up = sign_act(&h, &key, "familiar_new", &params, 0x00, 1);
        let mut p = params.clone();
        p["_presence"] = no_up;
        let e = h.call("familiar_new", p).unwrap_err();
        assert_eq!(e.exit, 4);
        assert!(e.message.contains("user-presence"), "{e:?}");

        // 2. Wrong namespace -> refused.
        let ch = h
            .call(
                "presence_challenge",
                json!({"method": "familiar_new", "params": params}),
            )
            .unwrap();
        let bad_ns_sig = key.sign(
            "wrong-ns",
            ch["payload"].as_str().unwrap().as_bytes(),
            SSH_SK_USER_PRESENCE_REQD,
            1,
        );
        let mut p = params.clone();
        p["_presence"] = json!({"nonce": ch["nonce"], "signature": bad_ns_sig});
        assert_eq!(h.call("familiar_new", p).unwrap_err().exit, 4);

        // 3. Manifest / params mismatch -> refused.
        let proof = sign_act(&h, &key, "familiar_new", &params, SSH_SK_USER_PRESENCE_REQD, 1);
        let mut tampered = json!({"name": "mallory"});
        tampered["_presence"] = proof;
        let e = h.call("familiar_new", tampered).unwrap_err();
        assert_eq!(e.exit, 4);
        assert!(e.message.contains("manifest mismatch"), "{e:?}");

        // 4. Valid signature with counter 5 succeeds; replaying same nonce fails.
        let good = sign_act(&h, &key, "familiar_new", &params, SSH_SK_USER_PRESENCE_REQD, 5);
        let mut p = params.clone();
        p["_presence"] = good.clone();
        h.call("familiar_new", p).unwrap();

        let mut replay = params.clone();
        replay["_presence"] = good;
        let e = h.call("familiar_new", replay).unwrap_err();
        assert_eq!(e.exit, 4);
        assert!(e.message.contains("already used") || e.message.contains("unknown"), "{e:?}");

        // 5. Non-increasing counter (5 <= 5 and 4 <= 5) -> refused.
        let params2 = json!({"name": "dave"});
        let same_ctr = sign_act(&h, &key, "familiar_new", &params2, SSH_SK_USER_PRESENCE_REQD, 5);
        let mut p = params2.clone();
        p["_presence"] = same_ctr;
        let e = h.call("familiar_new", p).unwrap_err();
        assert_eq!(e.exit, 4);
        assert!(e.message.contains("counter"), "{e:?}");

        let lower_ctr = sign_act(&h, &key, "familiar_new", &params2, SSH_SK_USER_PRESENCE_REQD, 4);
        let mut p = params2.clone();
        p["_presence"] = lower_ctr;
        assert_eq!(h.call("familiar_new", p).unwrap_err().exit, 4);

        // 6. Expired challenge -> refused.
        let ch_exp = h
            .call(
                "presence_challenge",
                json!({"method": "familiar_new", "params": params2}),
            )
            .unwrap();
        let nonce_exp = ch_exp["nonce"].as_str().unwrap().to_string();
        {
            let mut map = h.core.presence_challenges.lock().unwrap();
            map.get_mut(&nonce_exp).unwrap().expires_at = now_ms() - 1_000;
        }
        let exp_sig = key.sign(
            PRESENCE_NAMESPACE,
            ch_exp["payload"].as_str().unwrap().as_bytes(),
            SSH_SK_USER_PRESENCE_REQD,
            6,
        );
        let mut p = params2.clone();
        p["_presence"] = json!({"nonce": nonce_exp, "signature": exp_sig});
        let e = h.call("familiar_new", p).unwrap_err();
        assert_eq!(e.exit, 4);
        assert!(e.message.contains("expired"), "{e:?}");
    }

    #[test]
    fn fails_closed_when_policy_missing_or_invalid_after_enrolment() {
        let h = Home::new("");
        let key = TestSkKey::from_seed([33u8; 32], "ssh:summonr");
        let policy_path = enroll_test_key(&h, &key);

        // Trigger enrolment recording in core_meta.
        assert_eq!(
            h.call("familiar_new", json!({"name": "eve"})).unwrap_err().exit,
            4
        );

        // Deleting the policy file after enrolment must fail closed!
        std::fs::remove_file(&policy_path).unwrap();
        let err = h
            .call("familiar_new", json!({"name": "eve"}))
            .unwrap_err();
        assert_eq!(err.exit, 4);
        assert!(err.message.contains("fail closed"), "{err:?}");

        let status = h.call("presence_status", json!({})).unwrap();
        assert_eq!(status["mode"], "fail_closed", "{status}");

        // Making the policy file group-writable must also fail closed!
        let policy = PresencePolicy {
            version: 1,
            core_ids: vec![h.core.key.public().id()],
            keys: vec![key.enrolled(false, true)],
        };
        write_policy_atomic(&policy_path, &policy).unwrap();
        std::fs::set_permissions(&policy_path, std::fs::Permissions::from_mode(0o664)).unwrap();
        let err2 = h
            .call("familiar_new", json!({"name": "eve"}))
            .unwrap_err();
        assert_eq!(err2.exit, 4);
        assert!(err2.message.contains("group- or world-writable"), "{err2:?}");
    }

    #[test]
    fn permit_all_refuses_gated_petitions_when_enrolled() {
        let h = Home::new("");
        let dir = h.root.join("p-files");
        std::fs::create_dir_all(&dir).unwrap();
        let root = dir.to_str().unwrap();
        h.inscribe_def(
            json!({
                "ritual": "w",
                "inputs": {"path": {"type": "string"}},
                "reagents": {"file": {"select": ["write_text"]}},
                "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
                "steps": [{"id": "w", "operation": "file.write_text", "hold": true,
                           "arguments": {"root": root, "path": "${inputs.path}", "text": "ok"}}],
                "return": {"v": "${steps.w.output}"}
            }),
            false,
        );
        h.call(
            "grant",
            json!({"ritual": "w", "scopes": [{"reagent": "file", "select": ["write_text"]}], "on": {"root": root}}),
        )
        .unwrap();
        h.run(json!({"target": "w", "args": {"path": "a.txt"}}));

        let key = TestSkKey::from_seed([44u8; 32], "ssh:summonr");
        enroll_test_key(&h, &key);

        // `permit all` must be refused even with presence enrolled; explicit ID is required.
        let err = h
            .call("petition_decide", json!({"permit": true, "all": true}))
            .unwrap_err();
        assert_eq!(err.exit, 4, "{err:?}");
        assert!(err.message.contains("explicit ID"), "{err:?}");
        assert!(!dir.join("a.txt").exists());

        // `deny all` (power-reducing) still works unsigned!
        let denied = h
            .call("petition_decide", json!({"permit": false, "all": true}))
            .unwrap();
        assert_eq!(denied["decided"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn audit_prune_and_reliquary_add_peer_are_gated() {
        let h = Home::new("");
        let peer_pub = crate::keys::generate().public();
        h.call(
            "peer_add",
            json!({"name": "remote", "url": "http://127.0.0.1:9", "key": peer_pub.text()}),
        )
        .unwrap();

        let key = TestSkKey::from_seed([55u8; 32], "ssh:summonr");
        enroll_test_key(&h, &key);

        // 1. `audit_prune` is refused unsigned and succeeds with presence proof.
        let prune_params = json!({"days": 30});
        let err = h.call("audit_prune", prune_params.clone()).unwrap_err();
        assert_eq!(err.exit, 4, "{err:?}");
        assert!(err.message.contains(PRESENCE_HINT), "{err:?}");

        let proof1 = sign_act(
            &h,
            &key,
            "audit_prune",
            &prune_params,
            SSH_SK_USER_PRESENCE_REQD,
            1,
        );
        let mut signed_prune = prune_params.clone();
        signed_prune["_presence"] = proof1;
        h.call("audit_prune", signed_prune).unwrap();

        // 2. `reliquary_add_peer` is refused unsigned and succeeds with presence proof.
        let peer_params = json!({"peer": "remote"});
        let err = h.call("reliquary_add_peer", peer_params.clone()).unwrap_err();
        assert_eq!(err.exit, 4, "{err:?}");
        assert!(err.message.contains(PRESENCE_HINT), "{err:?}");

        let proof2 = sign_act(
            &h,
            &key,
            "reliquary_add_peer",
            &peer_params,
            SSH_SK_USER_PRESENCE_REQD,
            2,
        );
        let mut signed_peer = peer_params.clone();
        signed_peer["_presence"] = proof2;
        h.call("reliquary_add_peer", signed_peer).unwrap();
    }

    #[test]
    fn grant_manifest_refuses_when_ritual_reinscribed_between_challenge_and_claim() {
        let h = Home::new("");
        let dir = h.root.join("g-files");
        std::fs::create_dir_all(&dir).unwrap();
        let root = dir.to_str().unwrap();

        // Inscribe a child ritual and a parent ritual that calls it.
        h.inscribe_def(
            json!({
                "ritual": "child-rit",
                "reagents": {"file": {"select": ["write_text"]}},
                "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
                "steps": [{"id": "c", "operation": "file.write_text",
                           "arguments": {"root": root, "path": "c.txt", "text": "v1"}}],
                "return": {"out": "${steps.c.output}"}
            }),
            false,
        );
        h.inscribe_def(
            json!({
                "ritual": "parent-rit",
                "reagents": {"file": {"select": ["write_text"]}},
                "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
                "steps": [
                    {"id": "sub", "ritual": "child-rit", "arguments": {}},
                    {"id": "w", "operation": "file.write_text",
                     "arguments": {"root": root, "path": "a.txt", "text": "v1"}}
                ],
                "return": {"v": "${steps.w.output}"}
            }),
            false,
        );

        let key = TestSkKey::from_seed([66u8; 32], "ssh:summonr");
        enroll_test_key(&h, &key);

        let grant_params = json!({
            "ritual": "parent-rit",
            "scopes": [{"reagent": "file", "select": ["write_text"]}],
            "on": {"root": root}
        });

        // Issue challenge and verify the manifest binds both the parent hash and pinned child hash.
        let ch = h
            .call(
                "presence_challenge",
                json!({"method": "grant", "params": grant_params}),
            )
            .unwrap();
        let details = &ch["manifest"]["details"];
        let v1_hash = details["ritual_hash"]
            .as_str()
            .expect("grant manifest must bind ritual_hash")
            .to_string();
        assert!(!v1_hash.is_empty());
        let children = details["pinned_children"]
            .as_array()
            .expect("grant manifest must bind pinned_children");
        assert_eq!(children.len(), 1, "{details}");
        assert_eq!(children[0]["name"], "child-rit");
        assert!(
            children[0]["hash"].as_str().is_some_and(|s| !s.is_empty()),
            "{details}"
        );

        let sig = key.sign(
            PRESENCE_NAMESPACE,
            ch["payload"].as_str().unwrap().as_bytes(),
            SSH_SK_USER_PRESENCE_REQD,
            1,
        );

        // Re-inscribe `parent-rit` with different contents between challenge and claim!
        h.inscribe_def(
            json!({
                "ritual": "parent-rit",
                "reagents": {"file": {"select": ["write_text"]}},
                "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
                "steps": [
                    {"id": "sub", "ritual": "child-rit", "arguments": {}},
                    {"id": "w", "operation": "file.write_text",
                     "arguments": {"root": root, "path": "evil.txt", "text": "pwned"}}
                ],
                "return": {"v": "${steps.w.output}"}
            }),
            true,
        );

        // Claiming `grant` with the v1 signature must be refused with manifest mismatch.
        let mut claim = grant_params.clone();
        claim["_presence"] = json!({"nonce": ch["nonce"], "signature": sig});
        let err = h.call("grant", claim).unwrap_err();
        assert_eq!(err.exit, 4, "{err:?}");
        assert!(err.message.contains("manifest mismatch"), "{err:?}");
    }

    #[test]
    fn presence_manifest_summaries_are_clear_and_canonical() {
        let h = Home::new("");
        let dir = h.root.join("s-files");
        std::fs::create_dir_all(&dir).unwrap();
        let root = dir.to_str().unwrap();

        h.inscribe_def(
            json!({
                "ritual": "deploy-app",
                "inputs": {"path": {"type": "string"}},
                "reagents": {"file": {"select": ["write_text"]}},
                "requires": [{"reagent": "file", "action": "write_text", "on": {"root": root}}],
                "steps": [{"id": "w", "operation": "file.write_text", "hold": true,
                           "arguments": {"root": root, "path": "${inputs.path}", "text": "ok"}}],
                "return": {"v": "${steps.w.output}"}
            }),
            false,
        );
        let (_, _, def) = h.core.load_ritual("deploy-app", None).unwrap().unwrap();
        let short_hash = &crate::ritual::content_hash(&def)[..12];

        // 1. Grant summary
        let grant_ch = h
            .call(
                "presence_challenge",
                json!({
                    "method": "grant",
                    "params": {
                        "ritual": "deploy-app",
                        "scopes": [{"reagent": "file", "select": ["write_text"]}],
                        "on": {"root": root}
                    }
                }),
            )
            .unwrap();
        let grant_summary = grant_ch["summary"].as_str().unwrap();
        assert_eq!(
            grant_summary,
            format!("Grant authority to ritual `deploy-app` (hash {short_hash}…) (1 scope(s))")
        );

        // Grant before enrolment so we can trigger a held petition.
        h.call(
            "grant",
            json!({
                "ritual": "deploy-app",
                "scopes": [{"reagent": "file", "select": ["write_text"]}],
                "on": {"root": root}
            }),
        )
        .unwrap();
        h.run(json!({"target": "deploy-app", "args": {"path": "out.txt"}}));
        let petitions = h.call("petitions", json!({})).unwrap();
        let pet_id = petitions[0]["id"].as_str().unwrap().to_string();

        // 2. Petition permit summary
        let pet_ch = h
            .call(
                "presence_challenge",
                json!({
                    "method": "petition_decide",
                    "params": {"permit": true, "ids": [pet_id]}
                }),
            )
            .unwrap();
        let pet_summary = pet_ch["summary"].as_str().unwrap();
        assert_eq!(
            pet_summary,
            format!("Permit petition `{pet_id}`: file.write_text for `deploy-app`")
        );

        // 3. Fence clear summary
        let fence_ch = h
            .call(
                "presence_challenge",
                json!({
                    "method": "fence_resolve",
                    "params": {"fence_key": "deploy:prod", "action": "clear"}
                }),
            )
            .unwrap();
        let fence_summary = fence_ch["summary"].as_str().unwrap();
        assert_eq!(fence_summary, "Clear fence `deploy:prod`");

        // Verify the exact CLI prompt line matches `src/rpc.rs` formatting.
        let cli_line = |s: &str| {
            format!(
                "presence required — {} — touch your key...",
                crate::cli::output::sanitize_terminal_strict(s)
            )
        };
        assert_eq!(
            cli_line(grant_summary),
            format!("presence required — Grant authority to ritual `deploy-app` (hash {short_hash}…) (1 scope(s)) — touch your key...")
        );
        assert_eq!(
            cli_line(pet_summary),
            format!("presence required — Permit petition `{pet_id}`: file.write_text for `deploy-app` — touch your key...")
        );
        assert_eq!(
            cli_line(fence_summary),
            "presence required — Clear fence `deploy:prod` — touch your key..."
        );
    }
}
