//! Tamper-evident administrative audit log: every policy, grant, identity,
//! config, and governance state change is appended to `audit_log`, hash-chained,
//! and signed with the core's Ed25519 key over `AUDIT_DOMAIN`.
use super::*;
use base64::Engine as _;
use std::cell::RefCell;

pub const AUDIT_DOMAIN: &[u8] = b"summonr-audit-v1\0";
pub const BUNDLE_DOMAIN: &[u8] = b"summonr-bundle-v1\0";
const ZEROS: &str = "0000000000000000000000000000000000000000000000000000000000000000";

thread_local! {
    static CURRENT_ACTOR: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// RAII guard that binds the current thread's actor ID (e.g. from `SO_PEERCRED`)
/// for the lifetime of a socket connection or RPC dispatch.
pub(super) struct ActorGuard {
    prev: Option<String>,
}

/// Runs that ended before this time (2026-12-01T00:00:00Z) may predate audit
/// cross-anchoring; every released build anchors its runs.
const LEGACY_ANCHOR_CUTOFF_MS: i64 = 1_796_083_200_000;

impl ActorGuard {
    pub(super) fn enter(actor: String) -> Self {
        let prev = CURRENT_ACTOR.with(|c| c.borrow_mut().replace(actor));
        Self { prev }
    }
}

impl Drop for ActorGuard {
    fn drop(&mut self) {
        let prev = self.prev.take();
        CURRENT_ACTOR.with(|c| {
            *c.borrow_mut() = prev;
        });
    }
}

pub(super) fn current_actor() -> String {
    CURRENT_ACTOR.with(|c| {
        c.borrow()
            .clone()
            .unwrap_or_else(|| "local:owner".to_string())
    })
}

/// Extract the peer UID from a connected Unix domain socket via `SO_PEERCRED` on Linux.
#[cfg(target_os = "linux")]
pub(super) fn peer_cred_uid(stream: &std::os::unix::net::UnixStream) -> Option<u32> {
    let mut cred = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    let rc = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut cred as *mut libc::ucred).cast(),
            &mut len,
        )
    };
    (rc == 0).then_some(cred.uid)
}

#[cfg(not(target_os = "linux"))]
pub(super) fn peer_cred_uid(_stream: &std::os::unix::net::UnixStream) -> Option<u32> {
    None
}

/// Extract `(uid, pid)` from a connected Unix domain socket via `SO_PEERCRED` on Linux.
#[cfg(target_os = "linux")]
pub(super) fn peer_cred_actor(stream: &std::os::unix::net::UnixStream) -> String {
    let mut cred = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    let rc = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut cred as *mut libc::ucred).cast(),
            &mut len,
        )
    };
    if rc == 0 {
        format!("local:uid={}:pid={}", cred.uid, cred.pid)
    } else {
        "local:owner".to_string()
    }
}

#[cfg(not(target_os = "linux"))]
pub(super) fn peer_cred_actor(_stream: &std::os::unix::net::UnixStream) -> String {
    "local:owner".to_string()
}

#[allow(clippy::too_many_arguments)]
fn canonical_audit_entry(
    seq: i64,
    prev: &str,
    ts: i64,
    actor: &str,
    action: &str,
    target: &str,
    outcome: &str,
    detail: &Value,
) -> String {
    crate::util::canonical_json(&json!({
        "v": 1,
        "seq": seq,
        "prev": prev,
        "ts": ts,
        "actor": actor,
        "action": action,
        "target": target,
        "outcome": outcome,
        "detail": detail,
    }))
}

/// Append one signed, hash-chained audit entry inside an open SQLite transaction.
pub(super) fn append_audit_tx(
    tx: &rusqlite::Transaction,
    core: &crate::keys::Keypair,
    actor: &str,
    action: &str,
    target: &str,
    outcome: &str,
    detail: &Value,
) -> rusqlite::Result<String> {
    let (last_seq, prev): (i64, String) = tx
        .query_row(
            "SELECT seq, hash FROM audit_log ORDER BY seq DESC LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .unwrap_or((0, ZEROS.to_string()));
    let seq = last_seq + 1;
    let ts = now_ms();
    let payload = canonical_audit_entry(seq, &prev, ts, actor, action, target, outcome, detail);
    let hash = sha256_hex(payload.as_bytes());
    let sig_bytes = core.sign(AUDIT_DOMAIN, payload.as_bytes());
    let sig = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(sig_bytes);
    tx.execute(
        "INSERT INTO audit_log (seq, ts, actor, action, target, outcome, detail, prev_hash, hash, sig)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![
            seq,
            ts,
            actor,
            action,
            target,
            outcome,
            detail.to_string(),
            prev,
            hash,
            sig
        ],
    )?;
    Ok(hash)
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct AuditListArgs {
    #[serde(default)]
    action: Option<String>,
    #[serde(default)]
    actor: Option<String>,
    #[serde(default)]
    limit: Option<i64>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct AuditExportArgs {
    #[serde(default)]
    file: Option<String>,
    #[serde(default)]
    format: Option<String>,
    #[serde(default)]
    from_ms: Option<i64>,
    #[serde(default)]
    to_ms: Option<i64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AuditPruneArgs {
    days: u64,
    #[serde(default)]
    dry_run: bool,
}

impl Core {
    pub(super) fn audit_mutation(
        &self, tx: &rusqlite::Transaction, action: &str, target: &str, detail: Value,
    ) -> Result<(), RpcErr> {
        append_audit_tx(tx, &self.key, &current_actor(), action, target, "ok", &detail)
            .map_err(storage_error)?;
        Ok(())
    }

    /// Record an administrative/policy audit entry attributed to the current actor.
    pub(super) fn record_audit(&self, action: &str, target: &str, outcome: &str, detail: Value) {
        let actor = current_actor();
        self.record_audit_as(&actor, action, target, outcome, detail);
    }

    /// Record an administrative/policy audit entry with an explicit actor string.
    pub(crate) fn record_audit_as(
        &self,
        actor: &str,
        action: &str,
        target: &str,
        outcome: &str,
        detail: Value,
    ) {
        let mut db = self.db.lock().unwrap();
        let res = db.transaction().and_then(|tx| {
            append_audit_tx(&tx, &self.key, actor, action, target, outcome, &detail)?;
            tx.commit()
        });
        if let Err(e) = res {
            self.note_storage_error(format!("audit_log write failed: {e}"));
        }
    }

    /// Hash `config.yaml` at startup and anchor it into `audit_log` whenever it changes.
    pub(super) fn anchor_config_on_boot(&self) {
        let cfg_path = self.paths.config.join("config.yaml");
        let (cfg_hash, present) = match std::fs::read(&cfg_path) {
            Ok(bytes) => (sha256_hex(&bytes), true),
            Err(_) => (sha256_hex(b""), false),
        };
        let detail = json!({
            "config_sha256": cfg_hash,
            "present": present,
            "mcp_reagents": self.cfg.mcp_reagents.keys().collect::<Vec<_>>(),
            "wasm_reagents": self.cfg.wasm_reagents.iter().map(|(k, v)| (k, &v.sha256)).collect::<BTreeMap<_, _>>(),
            "commands": self.cfg.commands.keys().collect::<Vec<_>>(),
            "pricing_rules": self.cfg.pricing.len(),
        });
        let mut db = self.db.lock().unwrap();
        let res = db.transaction().and_then(|tx| {
            let last_hash: Option<String> = tx
                .query_row(
                    "SELECT detail FROM audit_log WHERE action='config.loaded' ORDER BY seq DESC LIMIT 1",
                    [],
                    |r| r.get::<_, String>(0),
                )
                .optional()?
                .and_then(|s| serde_json::from_str::<Value>(&s).ok())
                .and_then(|v| v["config_sha256"].as_str().map(str::to_string));
            if last_hash.as_deref() != Some(cfg_hash.as_str()) {
                append_audit_tx(
                    &tx,
                    &self.key,
                    "core:boot",
                    "config.loaded",
                    "config.yaml",
                    "ok",
                    &detail,
                )?;
            }
            tx.commit()
        });
        if let Err(e) = res {
            self.note_storage_error(format!("audit_log write failed: {e}"));
        }
    }

    /// Verify both `epitaphs` and `audit_log` integrity on startup; if either chain
    /// was tampered with while the core was offline, fail closed via `storage_error`.
    pub(super) fn verify_integrity_on_startup(&self) {
        let checked = |chain, result: Result<Value, RpcErr>| {
            let problem = match result {
                Ok(report) if report["ok"] == true => return true,
                Ok(report) => report["problem"].to_string(),
                Err(error) => error.message,
            };
            let message = startup_recovery(format!("startup {chain} verification failed: {problem}"));
            self.note_storage_error(message.clone());
            eprintln!("summonr core: {message}");
            false
        };
        if checked("audit_log", self.audit_verify()) {
            checked("epitaph chain", self.chain_verify(json!({})));
        }
    }

    pub(super) fn audit_verify(&self) -> Result<Value, RpcErr> {
        let key = self.key.public();
        let db = self.db.lock().unwrap();
        let mut st = db
            .prepare(
                "SELECT seq, ts, actor, action, target, outcome, detail, prev_hash, hash, sig
                 FROM audit_log ORDER BY seq",
            )
            .map_err(storage_error)?;
        struct AuditRow {
            seq: i64,
            ts: i64,
            actor: String,
            action: String,
            target: String,
            outcome: String,
            detail_s: String,
            prev_hash: String,
            hash: String,
            sig: String,
        }
        let rows: Vec<AuditRow> = st
            .query_map([], |r| {
                Ok(AuditRow {
                    seq: r.get(0)?,
                    ts: r.get(1)?,
                    actor: r.get(2)?,
                    action: r.get(3)?,
                    target: r.get(4)?,
                    outcome: r.get(5)?,
                    detail_s: r.get(6)?,
                    prev_hash: r.get(7)?,
                    hash: r.get(8)?,
                    sig: r.get(9)?,
                })
            })
            .map_err(storage_error)?
            .collect::<Result<_, _>>()
            .map_err(storage_error)?;

        let mut prev = ZEROS.to_string();
        let mut checked = 0usize;
        let mut problem: Option<(i64, String)> = None;
        let mut finished_anchors: HashMap<String, (i64, String)> = HashMap::new();
        let mut legacy_unanchored = 0usize;
        for (expected_seq, row) in (1i64..).zip(rows) {
            let AuditRow {
                seq,
                ts,
                actor,
                action,
                target,
                outcome,
                detail_s,
                prev_hash,
                hash,
                sig,
            } = row;
            if seq != expected_seq {
                problem = Some((
                    expected_seq,
                    format!("audit entry {expected_seq} is missing or out of order (saw {seq})"),
                ));
                break;
            }
            if prev_hash != prev {
                problem = Some((seq, "prev_hash does not link to previous audit entry".into()));
                break;
            }
            let detail: Value = match serde_json::from_str(&detail_s) {
                Ok(v) => v,
                Err(e) => {
                    problem = Some((seq, format!("corrupt detail JSON: {e}")));
                    break;
                }
            };
            let payload =
                canonical_audit_entry(seq, &prev, ts, &actor, &action, &target, &outcome, &detail);
            let computed = sha256_hex(payload.as_bytes());
            if computed != hash {
                problem = Some((seq, "stored hash does not match entry content".into()));
                break;
            }
            let raw_sig = match base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(&sig) {
                Ok(b) => b,
                Err(e) => {
                    problem = Some((seq, format!("invalid signature encoding: {e}")));
                    break;
                }
            };
            let sig_arr: [u8; 64] = match raw_sig.try_into() {
                Ok(a) => a,
                Err(_) => {
                    problem = Some((seq, "invalid signature length".into()));
                    break;
                }
            };
            if !key.verify(AUDIT_DOMAIN, payload.as_bytes(), &sig_arr) {
                problem = Some((seq, "Ed25519 signature verification failed".into()));
                break;
            }
            if action == "summon.finished" {
                let ep_seq = detail["epitaph_seq"].as_i64().unwrap_or(0);
                let ep_hash = detail["epitaph_hash"].as_str().unwrap_or("").to_string();
                finished_anchors.insert(target, (ep_seq, ep_hash));
            }
            prev = hash;
            checked += 1;
        }
        if problem.is_none() {
            let mut ep_st = db
                .prepare(
                    "SELECT seq, run, hash, body FROM epitaphs
                     WHERE run NOT LIKE 'petition:%' AND run NOT LIKE 'pact:%'
                     ORDER BY seq",
                )
                .map_err(storage_error)?;
            let run_epitaphs: Vec<(i64, String, String, String)> = ep_st
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
                .map_err(storage_error)?
                .collect::<Result<_, _>>()
                .map_err(storage_error)?;
            // Runs recorded before cross-anchoring existed (local builds from before
            // 2026-12-01) have epitaphs but no `summon.finished` entry. Such an epitaph is
            // legacy only if it comes before the first anchored epitaph AND its signed
            // `ended` time is before the cutoff. Truncating the audit tail can remove
            // anchors, so the seq floor alone is not enough; the cutoff keeps every run
            // from a released build fully checked. (The epitaph chain, verified next,
            // covers the body's integrity.)
            let anchor_floor = finished_anchors
                .values()
                .map(|(s, _)| *s)
                .filter(|s| *s > 0)
                .min()
                .unwrap_or(i64::MAX);
            for (ep_seq, run, ep_hash, body) in run_epitaphs {
                let ended = serde_json::from_str::<Value>(&body)
                    .ok()
                    .and_then(|b| b["ended"].as_i64())
                    .unwrap_or(i64::MAX);
                match finished_anchors.get(&run) {
                    None if ep_seq < anchor_floor && ended < LEGACY_ANCHOR_CUTOFF_MS => {
                        legacy_unanchored += 1;
                    }
                    None => {
                        problem = Some((
                            checked as i64 + 1,
                            format!(
                                "audit_log is missing summon.finished cross-anchor for run `{run}` (epitaph seq {ep_seq})"
                            ),
                        ));
                        break;
                    }
                    Some((a_seq, a_hash)) if *a_seq != ep_seq || *a_hash != ep_hash => {
                        problem = Some((
                            checked as i64,
                            format!(
                                "audit_log summon.finished cross-anchor for run `{run}` does not match epitaph seq {ep_seq}"
                            ),
                        ));
                        break;
                    }
                    Some(_) => {}
                }
            }
        }
        Ok(json!({
            "ok": problem.is_none(),
            "checked": checked,
            "head": if checked == 0 { Value::Null } else { json!(prev) },
            "legacy_unanchored_runs": legacy_unanchored,
            "problem": problem.map(|(seq, reason)| json!({"seq": seq, "reason": reason})),
        }))
    }

    pub(super) fn audit_list(&self, p: Value) -> Result<Value, RpcErr> {
        let args: AuditListArgs = if p.is_object() && p.as_object().unwrap().is_empty() {
            AuditListArgs::default()
        } else {
            serde_json::from_value(p).map_err(|e| RpcErr::invalid(e.to_string()))?
        };
        let limit = args.limit.unwrap_or(100).clamp(1, 1000);
        let action = args.action.as_deref().unwrap_or("");
        let actor = args.actor.as_deref().unwrap_or("");
        let db = self.db.lock().unwrap();
        let mut st = db
            .prepare(
                "SELECT seq, ts, actor, action, target, outcome, detail, hash
                 FROM audit_log
                 WHERE (?1 = '' OR action = ?1) AND (?2 = '' OR actor = ?2)
                 ORDER BY seq DESC LIMIT ?3",
            )
            .map_err(storage_error)?;
        let rows: Vec<Value> = st
            .query_map(params![action, actor, limit], |r| {
                let d: String = r.get(6)?;
                Ok(json!({
                    "seq": r.get::<_, i64>(0)?,
                    "ts": r.get::<_, i64>(1)?,
                    "actor": r.get::<_, String>(2)?,
                    "action": r.get::<_, String>(3)?,
                    "target": r.get::<_, String>(4)?,
                    "outcome": r.get::<_, String>(5)?,
                    "detail": serde_json::from_str::<Value>(&d).unwrap_or(Value::Null),
                    "hash": r.get::<_, String>(7)?,
                }))
            })
            .map_err(storage_error)?
            .collect::<Result<_, _>>()
            .map_err(storage_error)?;
        Ok(Value::Array(rows))
    }

    /// Export a self-contained, Ed25519-signed compliance evidence bundle
    /// containing the `audit_log`, `epitaphs` chain + Merkle root, peer witnessings,
    /// RFC 3161 timestamps, and active governance controls summary.
    pub(super) fn audit_export(&self, p: Value) -> Result<Value, RpcErr> {
        let who = principal::require_principal()?;
        if !self.can_see_all(&who) {
            return Err(RpcErr::new(
                "not_authorized",
                4,
                "audit_export requires full audit visibility",
            ));
        }
        let args: AuditExportArgs = if p.is_object() && p.as_object().unwrap().is_empty() {
            AuditExportArgs::default()
        } else {
            serde_json::from_value(p).map_err(|e| RpcErr::invalid(e.to_string()))?
        };
        let fmt = args.format.as_deref().unwrap_or("json");
        if !matches!(fmt, "json" | "ndjson") {
            return Err(RpcErr::invalid(format!(
                "unknown export format `{fmt}`; use `json` or `ndjson`"
            )));
        }
        if let Some(ref file) = args.file {
            let who = principal::require_principal()?;
            if self
                .authorize(
                    &who,
                    &principal::Act::WritePath {
                        method: "audit_export",
                        path: std::path::Path::new(file),
                    },
                )
                .is_err()
            {
                self.record_audit(
                    "rbac.denied",
                    "audit_export.file",
                    "denied",
                    json!({"reason": "non-admin operators must omit `file` and stream audit exports inline"}),
                );
                return Err(RpcErr::new(
                    "not_authorized",
                    4,
                    "non-admin operators may not write audit exports to arbitrary host paths; omit `file` to stream inline",
                ));
            }
        }
        let audit_ver = self.audit_verify()?;
        let chain_ver = self.chain_verify(json!({}))?;
        let exported_at = now_ms();

        let (audit_rows, epitaph_rows, epitaph_hashes, witnessings, timestamps, controls) = {
            let db = self.db.lock().unwrap();
            let mut ast = db
                .prepare(
                    "SELECT seq, ts, actor, action, target, outcome, detail, prev_hash, hash, sig
                     FROM audit_log ORDER BY seq",
                )
                .map_err(storage_error)?;
            let audit_rows: Vec<Value> = ast
                .query_map([], |r| {
                    let ts: i64 = r.get(1)?;
                    let d: String = r.get(6)?;
                    Ok((
                        ts,
                        json!({
                            "seq": r.get::<_, i64>(0)?,
                            "ts": ts,
                            "actor": r.get::<_, String>(2)?,
                            "action": r.get::<_, String>(3)?,
                            "target": r.get::<_, String>(4)?,
                            "outcome": r.get::<_, String>(5)?,
                            "detail": serde_json::from_str::<Value>(&d).unwrap_or(Value::Null),
                            "prev_hash": r.get::<_, String>(7)?,
                            "hash": r.get::<_, String>(8)?,
                            "sig": r.get::<_, String>(9)?,
                        }),
                    ))
                })
                .map_err(storage_error)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(storage_error)?
                .into_iter()
                .filter(|(ts, _)| {
                    args.from_ms.is_none_or(|f| *ts >= f) && args.to_ms.is_none_or(|t| *ts <= t)
                })
                .map(|(_, v)| v)
                .collect();

            let mut est = db
                .prepare("SELECT seq, run, link, body, sig, hash FROM epitaphs ORDER BY seq")
                .map_err(storage_error)?;
            let mut ep_rows = Vec::new();
            let mut ep_hashes = Vec::new();
            for row in est
                .query_map([], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, String>(5)?,
                    ))
                })
                .map_err(storage_error)?
            {
                let (seq, run, link, body, sig, hash) = row.map_err(storage_error)?;
                ep_hashes.push(hash.clone());
                ep_rows.push(json!({
                    "seq": seq,
                    "run": run,
                    "link": link,
                    "body": body,
                    "sig": sig,
                    "hash": hash,
                }));
            }

            let mut wst = db
                .prepare("SELECT peer, seq, hash, time, sig FROM witnessings ORDER BY seq, peer")
                .map_err(storage_error)?;
            let witnessings: Vec<Value> = wst
                .query_map([], |r| {
                    Ok(json!({
                        "peer": r.get::<_, String>(0)?,
                        "seq": r.get::<_, i64>(1)?,
                        "hash": r.get::<_, String>(2)?,
                        "time": r.get::<_, i64>(3)?,
                        "sig": r.get::<_, String>(4)?,
                    }))
                })
                .map_err(storage_error)?
                .collect::<Result<_, _>>()
                .map_err(storage_error)?;

            let mut tst = db
                .prepare("SELECT seq, hash, url, time FROM timestamps ORDER BY seq")
                .map_err(storage_error)?;
            let timestamps: Vec<Value> = tst
                .query_map([], |r| {
                    Ok(json!({
                        "seq": r.get::<_, i64>(0)?,
                        "hash": r.get::<_, String>(1)?,
                        "url": r.get::<_, String>(2)?,
                        "time": r.get::<_, i64>(3)?,
                    }))
                })
                .map_err(storage_error)?
                .collect::<Result<_, _>>()
                .map_err(storage_error)?;

            let operators: i64 = db
                .query_row(
                    "SELECT COUNT(*) FROM principals WHERE kind='operator' AND revoked IS NULL",
                    [],
                    |r| r.get(0),
                )
                .unwrap_or(0);
            let familiars: i64 = db
                .query_row(
                    "SELECT COUNT(*) FROM principals WHERE kind='familiar' AND revoked IS NULL",
                    [],
                    |r| r.get(0),
                )
                .unwrap_or(0);
            let grants: i64 = db
                .query_row("SELECT COUNT(*) FROM grants", [], |r| r.get(0))
                .unwrap_or(0);
            let cfg_hash = std::fs::read(self.paths.config.join("config.yaml"))
                .map(|b| sha256_hex(&b))
                .unwrap_or_else(|_| sha256_hex(b""));
            let controls = json!({
                "owner_channel": self.cfg.core.owner_channel.as_str(),
                "independent_reviewer": self.cfg.petitions.independent_reviewer,
                "active_operators": operators,
                "active_familiars": familiars,
                "active_grants": grants,
                "config_sha256": cfg_hash,
            });
            (audit_rows, ep_rows, ep_hashes, witnessings, timestamps, controls)
        };

        let merkle_root = crate::epitaph::merkle_root(&epitaph_hashes);
        let body = json!({
            "format": "summonr-evidence-bundle-v1",
            "core_key": self.key.public().text(),
            "core_id": self.key.public().id(),
            "exported_at": exported_at,
            "window": {"from_ms": args.from_ms, "to_ms": args.to_ms},
            "controls": controls,
            "audit_verification": audit_ver,
            "chain_verification": chain_ver,
            "epitaph_merkle_root": merkle_root,
            "audit_log": audit_rows,
            "epitaphs": epitaph_rows,
            "witnessings": witnessings,
            "timestamps": timestamps,
        });
        let canonical = crate::util::canonical_json(&body);
        let bundle_hash = sha256_hex(canonical.as_bytes());
        let sig_bytes = self.key.sign(BUNDLE_DOMAIN, canonical.as_bytes());
        let sig = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(sig_bytes);
        let envelope = json!({
            "bundle": body,
            "bundle_hash": bundle_hash,
            "signature": sig,
        });
        let audit_count = body["audit_log"].as_array().map(std::vec::Vec::len).unwrap_or(0);
        let epitaph_count = body["epitaphs"].as_array().map(std::vec::Vec::len).unwrap_or(0);

        let rendered_ndjson = if fmt == "ndjson" {
            let mut lines = Vec::with_capacity(audit_count + 1);
            if let Some(entries) = body["audit_log"].as_array() {
                for entry in entries {
                    lines.push(serde_json::to_string(entry).unwrap_or_default());
                }
            }
            lines.push(
                serde_json::to_string(&json!({
                    "record_type": "summonr-siem-manifest-v1",
                    "core_id": body["core_id"],
                    "exported_at": exported_at,
                    "audit_entries": audit_count,
                    "epitaphs": epitaph_count,
                    "epitaph_merkle_root": merkle_root,
                    "bundle_hash": bundle_hash,
                    "signature": sig,
                }))
                .unwrap_or_default(),
            );
            Some(lines.join("\n") + "\n")
        } else {
            None
        };

        let export_detail = json!({
            "format": fmt,
            "bundle_hash": bundle_hash,
            "audit_entries": audit_count,
            "epitaphs": epitaph_count,
        });
        if let Some(ref file) = args.file {
            let content = match &rendered_ndjson {
                Some(nd) => nd.clone(),
                None => serde_json::to_string_pretty(&envelope).unwrap_or_default() + "\n",
            };
            let target_path = Path::new(file);
            let parent = target_path
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."));
            let temp_path = parent.join(new_id(".audit-export"));
            struct StagedExport(PathBuf);
            impl Drop for StagedExport {
                fn drop(&mut self) {
                    let _ = std::fs::remove_file(&self.0);
                }
            }
            {
                use std::io::Write as _;
                let mut f = std::fs::OpenOptions::new()
                    .create_new(true)
                    .write(true)
                    .mode(0o600)
                    .open(&temp_path)
                    .map_err(|e| RpcErr::invalid(format!("cannot write {file}: {e}")))?;
                f.write_all(content.as_bytes())
                    .and_then(|()| f.sync_all())
                    .map_err(|e| {
                        let _ = std::fs::remove_file(&temp_path);
                        RpcErr::invalid(format!("cannot write {file}: {e}"))
                    })?;
            }
            let staged = StagedExport(temp_path);
            let mut db = self.db.lock().unwrap();
            let tx = db.transaction().map_err(storage_error)?;
            self.audit_mutation(&tx, "audit.export", file, export_detail)?;
            std::fs::rename(&staged.0, target_path)
                .map_err(|e| RpcErr::invalid(format!("cannot write {file}: {e}")))?;
            let _ = std::fs::File::open(parent).and_then(|d| d.sync_all());
            tx.commit().map_err(storage_error)?;
            Ok(json!({
                "file": file,
                "format": fmt,
                "bundle_hash": bundle_hash,
                "audit_entries": audit_count,
                "epitaphs": epitaph_count,
                "epitaph_merkle_root": merkle_root,
            }))
        } else {
            {
                let mut db = self.db.lock().unwrap();
                let tx = db.transaction().map_err(storage_error)?;
                self.audit_mutation(&tx, "audit.export", "stdout", export_detail)?;
                tx.commit().map_err(storage_error)?;
            }
            if let Some(nd) = rendered_ndjson {
                Ok(json!({
                    "format": "ndjson",
                    "ndjson": nd,
                    "bundle_hash": bundle_hash,
                    "audit_entries": audit_count,
                    "epitaphs": epitaph_count,
                    "epitaph_merkle_root": merkle_root,
                }))
            } else {
                Ok(envelope)
            }
        }
    }

    /// Prune plaintext elegy payloads (`summons`, `events`, `epitaph_salts`) for
    /// ended runs older than `days` that have no pending petitions, while preserving
    /// the signed `epitaphs` chain, Merkle root, and `audit_log` intact.
    pub(super) fn audit_prune(&self, p: Value) -> Result<Value, RpcErr> {
        let args: AuditPruneArgs =
            serde_json::from_value(p).map_err(|e| RpcErr::invalid(e.to_string()))?;
        let window_ms: i64 = args
            .days
            .checked_mul(86_400_000)
            .and_then(|w| i64::try_from(w).ok())
            .ok_or_else(|| RpcErr::invalid("days overflow"))?;
        let cutoff_ms = now_ms().saturating_sub(window_ms);

        const PRUNE_CANDIDATES_SQL: &str = "WITH RECURSIVE protected(id) AS (
               SELECT p.summon FROM petitions p WHERE p.status IN ('pending', 'executing')
               UNION
               SELECT s.parent FROM summons s
               JOIN protected pr ON s.id = pr.id
               WHERE s.parent IS NOT NULL
             )
             SELECT s.id FROM summons s
             WHERE s.status = 'ended' AND s.ended IS NOT NULL AND s.ended <= ?1
               AND NOT EXISTS (SELECT 1 FROM protected pr WHERE pr.id = s.id)
             ORDER BY s.ended";

        if args.dry_run {
            let victims: Vec<String> = {
                let db = self.db.lock().unwrap();
                let mut st = db.prepare(PRUNE_CANDIDATES_SQL).map_err(storage_error)?;
                let rows = st
                    .query_map(params![cutoff_ms], |r| r.get::<_, String>(0))
                    .map_err(storage_error)?;
                rows.collect::<Result<_, _>>().map_err(storage_error)?
            };
            return Ok(json!({
                "dry_run": true,
                "cutoff_ms": cutoff_ms,
                "would_prune": victims.len(),
                "summons": victims,
            }));
        }

        let victims: Vec<String> = {
            let mut db = self.db.lock().unwrap();
            let tx = db.transaction().map_err(storage_error)?;
            let victims: Vec<String> = {
                let mut st = tx.prepare(PRUNE_CANDIDATES_SQL).map_err(storage_error)?;
                let rows = st
                    .query_map(params![cutoff_ms], |r| r.get::<_, String>(0))
                    .map_err(storage_error)?;
                rows.collect::<Result<_, _>>().map_err(storage_error)?
            };
            for id in &victims {
                tx.execute("DELETE FROM events WHERE summon=?1", params![id])
                    .map_err(storage_error)?;
                tx.execute("DELETE FROM epitaph_salts WHERE run=?1", params![id])
                    .map_err(storage_error)?;
                tx.execute("DELETE FROM summons WHERE id=?1", params![id])
                    .map_err(storage_error)?;
            }
            let mut pruned_ids = victims.clone();
            pruned_ids.sort();
            self.audit_mutation(
                &tx,
                "elegy.pruned",
                "summons",
                json!({"days": args.days, "cutoff_ms": cutoff_ms, "pruned": victims.len(), "runs": pruned_ids}),
            )?;
            tx.commit().map_err(storage_error)?;
            victims
        };
        Ok(json!({
            "dry_run": false,
            "cutoff_ms": cutoff_ms,
            "pruned": victims.len(),
            "summons": victims,
        }))
    }
}

/// Offline verification of an exported compliance evidence bundle against an
/// explicitly trusted core `PublicKey`.
pub(crate) fn verify_evidence_bundle(
    file: &str,
    trusted_key: &crate::keys::PublicKey,
) -> Result<Value, RpcErr> {
    let text = std::fs::read_to_string(file)
        .map_err(|e| RpcErr::not_found(format!("cannot read {file}: {e}")))?;
    let env: Value = serde_json::from_str(&text)
        .map_err(|e| RpcErr::invalid(format!("invalid bundle JSON: {e}")))?;
    let body = &env["bundle"];
    if body["format"].as_str() != Some("summonr-evidence-bundle-v1") {
        return Err(RpcErr::new(
            "verification_failed",
            15,
            "unsupported evidence bundle format",
        ));
    }
    if body["core_key"].as_str() != Some(trusted_key.text().as_str()) {
        return Err(RpcErr::new(
            "verification_failed",
            15,
            "bundle core_key does not match trusted key",
        ));
    }
    let canonical = crate::util::canonical_json(body);
    let computed_hash = sha256_hex(canonical.as_bytes());
    if env["bundle_hash"].as_str() != Some(computed_hash.as_str()) {
        return Err(RpcErr::new(
            "verification_failed",
            15,
            "bundle_hash mismatch",
        ));
    }
    let sig_s = env["signature"].as_str().unwrap_or("");
    let raw_sig = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(sig_s)
        .map_err(|_| RpcErr::new("verification_failed", 15, "invalid bundle signature encoding"))?;
    let sig_arr: [u8; 64] = raw_sig
        .try_into()
        .map_err(|_| RpcErr::new("verification_failed", 15, "invalid bundle signature length"))?;
    if !trusted_key.verify(BUNDLE_DOMAIN, canonical.as_bytes(), &sig_arr) {
        return Err(RpcErr::new(
            "verification_failed",
            15,
            "bundle Ed25519 signature verification failed",
        ));
    }

    if body["audit_verification"]["ok"] != true {
        return Err(RpcErr::new(
            "verification_failed",
            15,
            "bundle audit_verification status is not ok",
        ));
    }
    if body["chain_verification"]["ok"] != true {
        return Err(RpcErr::new(
            "verification_failed",
            15,
            "bundle chain_verification status is not ok",
        ));
    }

    // Re-verify every audit_log entry's sequence continuity, prev_hash linkage,
    // canonical SHA-256 hash, and Ed25519 signature.
    let audit_entries = body["audit_log"].as_array().cloned().unwrap_or_default();
    let unfiltered_start = body["window"]["from_ms"].is_null();
    let unfiltered_end = body["window"]["to_ms"].is_null();
    let mut audit_hashes: HashMap<i64, String> = HashMap::with_capacity(audit_entries.len());
    let mut min_audit_seq: Option<i64> = None;
    let mut max_audit_seq: Option<i64> = None;
    let mut expected_prev: Option<(i64, String)> = None;
    for entry in &audit_entries {
        let seq = entry["seq"].as_i64().unwrap_or(0);
        let ts = entry["ts"].as_i64().unwrap_or(0);
        let actor = entry["actor"].as_str().unwrap_or("");
        let action = entry["action"].as_str().unwrap_or("");
        let target = entry["target"].as_str().unwrap_or("");
        let outcome = entry["outcome"].as_str().unwrap_or("");
        let prev = entry["prev_hash"].as_str().unwrap_or("");
        let hash = entry["hash"].as_str().unwrap_or("");
        let sig = entry["sig"].as_str().unwrap_or("");
        match &expected_prev {
            None => {
                if unfiltered_start && (seq != 1 || prev != ZEROS) {
                    return Err(RpcErr::new(
                        "verification_failed",
                        15,
                        format!("unfiltered audit_log must start at seq 1 with zero prev_hash (saw seq {seq})"),
                    ));
                }
            }
            Some((p_seq, p_hash)) => {
                if seq != p_seq + 1 {
                    return Err(RpcErr::new(
                        "verification_failed",
                        15,
                        format!("audit_log sequence gap: expected {}, saw {seq}", p_seq + 1),
                    ));
                }
                if prev != p_hash {
                    return Err(RpcErr::new(
                        "verification_failed",
                        15,
                        format!("audit entry #{seq} prev_hash does not link to entry #{p_seq}"),
                    ));
                }
            }
        }
        let payload =
            canonical_audit_entry(seq, prev, ts, actor, action, target, outcome, &entry["detail"]);
        if sha256_hex(payload.as_bytes()) != hash {
            return Err(RpcErr::new(
                "verification_failed",
                15,
                format!("audit entry #{seq} hash mismatch"),
            ));
        }
        let rs = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(sig)
            .map_err(|_| {
                RpcErr::new(
                    "verification_failed",
                    15,
                    format!("audit entry #{seq} invalid signature"),
                )
            })?;
        let arr: [u8; 64] = rs.try_into().map_err(|_| {
            RpcErr::new(
                "verification_failed",
                15,
                format!("audit entry #{seq} invalid signature length"),
            )
        })?;
        if !trusted_key.verify(AUDIT_DOMAIN, payload.as_bytes(), &arr) {
            return Err(RpcErr::new(
                "verification_failed",
                15,
                format!("audit entry #{seq} signature verification failed"),
            ));
        }
        audit_hashes.insert(seq, hash.to_string());
        min_audit_seq = Some(min_audit_seq.map_or(seq, |m| m.min(seq)));
        max_audit_seq = Some(max_audit_seq.map_or(seq, |m| m.max(seq)));
        expected_prev = Some((seq, hash.to_string()));
    }

    // Re-verify epitaph links, bodies, sequence/prev continuity, and Merkle root.
    // Unlike `audit_log`, `audit_export` never windows `epitaphs`: epitaph links carry
    // no timestamp (nor do pact epitaph bodies), and `epitaph_merkle_root`, peer
    // `witnessings`, and RFC 3161 `timestamps` commit to the full chain from `seq 1`.
    // Every non-empty `epitaphs` list must therefore start at `seq 1` with zero `prev`,
    // whether `window.from_ms` is set or not.
    let Some(epitaphs) = body["epitaphs"].as_array() else {
        return Err(RpcErr::new(
            "verification_failed",
            15,
            "bundle epitaphs must be an array",
        ));
    };
    let mut hashes = Vec::with_capacity(epitaphs.len());
    let mut expected_ep_prev: Option<(i64, String)> = None;
    let mut prev_ep_audit_seq: Option<i64> = None;
    for ep in epitaphs {
        let link = ep["link"].as_str().unwrap_or("");
        let sig = ep["sig"].as_str().unwrap_or("");
        let hash = ep["hash"].as_str().unwrap_or("");
        let link_val = crate::epitaph::check_link(link, sig, trusted_key)
            .map_err(|e| RpcErr::new("verification_failed", 15, format!("epitaph link: {e}")))?;
        let Some(seq) = link_val["seq"].as_i64().filter(|&s| s >= 1) else {
            return Err(RpcErr::new(
                "verification_failed",
                15,
                "epitaph link has invalid seq",
            ));
        };
        if ep["seq"].as_i64() != Some(seq) {
            return Err(RpcErr::new(
                "verification_failed",
                15,
                format!("epitaph #{seq} seq column does not match signed link"),
            ));
        }
        let prev = link_val["prev"].as_str().unwrap_or("");
        match &expected_ep_prev {
            None => {
                if seq != 1 || prev != ZEROS {
                    return Err(RpcErr::new(
                        "verification_failed",
                        15,
                        format!("epitaphs must start at seq 1 with zero prev (saw seq {seq})"),
                    ));
                }
            }
            Some((p_seq, p_hash)) => {
                if seq != p_seq + 1 {
                    return Err(RpcErr::new(
                        "verification_failed",
                        15,
                        format!("epitaphs sequence gap: expected {}, saw {seq}", p_seq + 1),
                    ));
                }
                if prev != p_hash {
                    return Err(RpcErr::new(
                        "verification_failed",
                        15,
                        format!("epitaph #{seq} prev does not link to epitaph #{p_seq}"),
                    ));
                }
            }
        }
        let Some(ep_body) = ep["body"].as_str() else {
            return Err(RpcErr::new(
                "verification_failed",
                15,
                format!("epitaph #{seq} body is missing or not a string"),
            ));
        };
        let body_val = crate::epitaph::check_body(&link_val, ep_body)
            .map_err(|e| RpcErr::new("verification_failed", 15, format!("epitaph #{seq} body: {e}")))?;
        if body_val["run"].as_str().is_none() || ep["run"].as_str() != body_val["run"].as_str() {
            return Err(RpcErr::new(
                "verification_failed",
                15,
                format!("epitaph #{seq} run column does not match signed body"),
            ));
        }
        // W-07: check anchored `audit_head` against verified `audit_log` entries.
        if let Some(ah) = body_val.get("audit_head") {
            let Some(aseq) = ah["seq"].as_i64().filter(|&s| s >= 0) else {
                return Err(RpcErr::new(
                    "verification_failed",
                    15,
                    format!("epitaph #{seq} audit_head has invalid seq"),
                ));
            };
            let Some(ahash) = ah["hash"].as_str() else {
                return Err(RpcErr::new(
                    "verification_failed",
                    15,
                    format!("epitaph #{seq} audit_head has invalid hash"),
                ));
            };
            if prev_ep_audit_seq.is_some_and(|p| aseq < p) {
                return Err(RpcErr::new(
                    "verification_failed",
                    15,
                    format!("epitaph #{seq} audit_head seq {aseq} regressed"),
                ));
            }
            if aseq == 0 {
                if ahash != ZEROS {
                    return Err(RpcErr::new(
                        "verification_failed",
                        15,
                        format!("epitaph #{seq} audit_head seq 0 must carry zero hash"),
                    ));
                }
            } else {
                let in_window = (unfiltered_start || min_audit_seq.is_some_and(|m| aseq >= m))
                    && (unfiltered_end || max_audit_seq.is_some_and(|m| aseq <= m));
                if let Some(stored) = audit_hashes.get(&aseq) {
                    if stored != ahash {
                        return Err(RpcErr::new(
                            "verification_failed",
                            15,
                            format!(
                                "epitaph #{seq} audit_head #{aseq} hash does not match bundle audit_log"
                            ),
                        ));
                    }
                } else if in_window {
                    return Err(RpcErr::new(
                        "verification_failed",
                        15,
                        format!(
                            "epitaph #{seq} anchors audit_log #{aseq}, which is missing from bundle audit_log"
                        ),
                    ));
                }
            }
            prev_ep_audit_seq = Some(aseq);
        }
        if crate::epitaph::hash(link) != hash {
            return Err(RpcErr::new(
                "verification_failed",
                15,
                "epitaph hash column mismatch",
            ));
        }
        hashes.push(hash.to_string());
        expected_ep_prev = Some((seq, hash.to_string()));
    }
    let expected_merkle = crate::epitaph::merkle_root(&hashes);
    if body["epitaph_merkle_root"].as_str() != Some(expected_merkle.as_str()) {
        return Err(RpcErr::new(
            "verification_failed",
            15,
            "epitaph Merkle root mismatch",
        ));
    }

    Ok(json!({
        "ok": true,
        "file": file,
        "core_id": trusted_key.id(),
        "bundle_hash": computed_hash,
        "audit_entries": audit_entries.len(),
        "epitaphs": epitaphs.len(),
        "epitaph_merkle_root": expected_merkle,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_paths(label: &str) -> (crate::store::test_support::TempDir, Paths) {
        let dir = crate::store::test_support::TempDir::new(&format!("summonr-audit-{label}"));
        let p = Paths {
            config: dir.join("config"),
            state: dir.join("state"),
            runtime: dir.join("run"),
        };
        std::fs::create_dir_all(&p.config).unwrap();
        std::fs::create_dir_all(&p.state).unwrap();
        std::fs::create_dir_all(&p.runtime).unwrap();
        (dir, p)
    }

    #[test]
    fn audit_log_chains_admin_mutations_and_blocks_update_delete() {
        let (_temp, p) = test_paths("chain");
        let core = Core::open(p.clone()).unwrap();

        // Boot should have anchored config.loaded.
        let list = core.audit_list(json!({})).unwrap();
        assert!(
            list.as_array()
                .unwrap()
                .iter()
                .any(|e| e["action"] == "config.loaded"),
            "expected config.loaded audit entry: {list}"
        );

        // Inscribe + grant + revoke + familiar_new should all append signed audit rows.
        let dir = p.state.parent().unwrap();
        let rf = dir.join("r.yaml");
        std::fs::write(
            &rf,
            "ritual: r1\nmana: {requests: 0, time: 1m}\nrequires:\n  - reagent: mail\n    action: locate\nsteps:\n  - id: s\n    operation: mail.locate\n    arguments: {message: \"m1\"}\nreturn:\n  ok: true\n",
        )
        .unwrap();
        let _owner = crate::core::principal::PrincipalGuard::enter(
            crate::core::principal::PrincipalId::Owner,
        );
        core.inscribe(json!({"path": rf.to_str().unwrap()})).unwrap();
        core.grant(json!({"ritual": "r1", "scopes": [{"reagent": "mail", "select": ["locate"]}]})).unwrap();
        core.revoke(json!({"ritual": "r1", "scopes": [{"reagent": "mail", "select": ["locate"]}]})).unwrap();
        core.familiar_new(json!({"name": "bot"})).unwrap();

        let verified = core.audit_verify().unwrap();
        assert_eq!(verified["ok"], true, "{verified}");
        assert!(verified["checked"].as_u64().unwrap() >= 5, "{verified}");

        // Immutability triggers must reject UPDATE and DELETE on audit_log.
        let db = core.db.lock().unwrap();
        assert!(
            db.execute("UPDATE audit_log SET outcome='tampered' WHERE seq=1", [])
                .is_err(),
            "UPDATE on audit_log must be blocked by trigger"
        );
        assert!(
            db.execute("DELETE FROM audit_log WHERE seq=1", []).is_err(),
            "DELETE on audit_log must be blocked by trigger"
        );
        drop(db);

        drop(core);
    }

    #[test]
    fn startup_verification_fails_closed_when_a_query_errors() {
        let (_temp, paths) = test_paths("failed-query");
        let core = Core::open(paths).unwrap();
        core.db.lock().unwrap().execute_batch("CREATE TEMP TABLE audit_log (broken)").unwrap();
        core.verify_integrity_on_startup();
        let error = core.storage_health().unwrap_err();
        assert!(error.message.contains("startup audit_log verification"), "{error:?}");
        assert!(error.message.contains("\nnext: run `summonr audit verify --json`"), "{error:?}");
        assert!(error.message.contains("Upgrading and recovering"), "{error:?}");
    }

    #[test]
    fn startup_verification_fails_closed_on_offline_tampering() {
        let (_temp, p) = test_paths("tamper");
        {
            let core = Core::open(p.clone()).unwrap();
            assert_eq!(core.audit_verify().unwrap()["ok"], true);
        }
        // Simulate offline attacker dropping the trigger and mutating row 1.
        {
            let conn = Connection::open(p.db()).unwrap();
            conn.execute_batch(
                "DROP TRIGGER IF EXISTS audit_log_no_update;
                 UPDATE audit_log SET outcome='forged' WHERE seq=1;",
            )
            .unwrap();
        }
        // Re-opening Core must detect the broken chain and fail closed on new RPCs,
        // while still allowing `audit_verify` to report the exact tampered seq.
        let core = Core::open(p.clone()).unwrap();
        let _principal = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);
        let err = core.dispatch("rituals", json!({})).unwrap_err();
        assert_eq!(err.code, "storage_failed", "{err:?}");
        let av = core.dispatch("audit_verify", json!({})).unwrap();
        assert_eq!(av["ok"], false, "{av}");
        assert_eq!(av["problem"]["seq"], 1, "{av}");

        drop(core);
    }

    #[test]
    fn audit_export_verify_bundle_and_prune_preserve_chain() {
        let _principal = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);
        let (_temp, p) = test_paths("bundle-prune");
        let core = Core::open(p.clone()).unwrap();
        let dir = p.state.parent().unwrap();

        // Run a pure ritual so we have an ended summon + epitaph + audit entries.
        let rf = dir.join("pure.yaml");
        std::fs::write(
            &rf,
            "ritual: pure1\nmana: {requests: 0, time: 1m}\nsteps:\n  - id: s\n    operation: data.trim\n    arguments: {text: \"  secret  \"}\nreturn:\n  out: \"${steps.s.output}\"\n",
        )
        .unwrap();
        core.inscribe(json!({"path": rf.to_str().unwrap()})).unwrap();
        let started = core.invoke(json!({"target": "pure1", "cwd": "/"})).unwrap();
        let sid = started["summon"].as_str().unwrap().to_string();
        let ended = core.wait(json!({"summon": sid, "timeout_ms": 10_000})).unwrap();
        assert_eq!(ended["outcome"], "returned");

        // Export signed compliance evidence bundle and verify offline.
        let bundle_file = dir.join("evidence.bundle.json");
        let exp = core
            .audit_export(json!({"file": bundle_file.to_str().unwrap()}))
            .unwrap();
        assert_eq!(exp["epitaphs"], 1);
        let verified =
            verify_evidence_bundle(bundle_file.to_str().unwrap(), &core.key.public()).unwrap();
        assert_eq!(verified["ok"], true, "{verified}");
        assert_eq!(verified["epitaphs"], 1);

        // Tampering with the exported bundle must be caught offline.
        let mut bad: Value =
            serde_json::from_str(&std::fs::read_to_string(&bundle_file).unwrap()).unwrap();
        bad["bundle"]["controls"]["owner_channel"] = json!("key");
        let bad_file = dir.join("bad.bundle.json");
        std::fs::write(&bad_file, serde_json::to_string(&bad).unwrap()).unwrap();
        let err = verify_evidence_bundle(bad_file.to_str().unwrap(), &core.key.public())
            .unwrap_err();
        assert_eq!(err.exit, 15);

        // Prune ended summons (days=0 -> prune everything ended <= now) and confirm
        // plaintext summon/events are removed while epitaph chain + audit_log still verify ok!
        let dry = core.audit_prune(json!({"days": 0, "dry_run": true})).unwrap();
        assert_eq!(dry["would_prune"], 1);
        let pruned = core.audit_prune(json!({"days": 0})).unwrap();
        assert_eq!(pruned["pruned"], 1);
        let cv = core.chain_verify(json!({})).unwrap();
        assert_eq!(cv["ok"], true, "chain_verify must remain ok after pruning: {cv}");
        assert_eq!(cv["not_checkable"].as_array().unwrap().len(), 1);
        assert_eq!(core.audit_verify().unwrap()["ok"], true);

        drop(core);
    }

    #[test]
    fn execution_record_chaining_siem_export_and_tamper_detection() {
        let _principal = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);
        let (_temp, p) = test_paths("siem-tamper");
        let core = Core::open(p.clone()).unwrap();
        let dir = p.state.parent().unwrap().to_path_buf();

        // 1. Run a ritual so `finish_summon` cross-anchors `summon.finished` into `audit_log`.
        let rf = dir.join("pure.yaml");
        std::fs::write(
            &rf,
            "ritual: pure-audit\nmana: {requests: 0, time: 1m}\nsteps:\n  - id: s\n    operation: data.trim\n    arguments: {text: \"  ok  \"}\nreturn:\n  out: \"${steps.s.output}\"\n",
        )
        .unwrap();
        core.inscribe(json!({"path": rf.to_str().unwrap()})).unwrap();
        let started = core.invoke(json!({"target": "pure-audit", "cwd": "/"})).unwrap();
        let sid = started["summon"].as_str().unwrap().to_string();
        let ended = core.wait(json!({"summon": sid, "timeout_ms": 10_000})).unwrap();
        assert_eq!(ended["outcome"], "returned");

        // 2. Also record a policy denial so both execution records & denials are chained.
        core.record_audit_as(
            "operator:eve",
            "rbac.reagent_denied",
            "mail.send",
            "denied",
            json!({"reason": "no write permission"}),
        );

        let before = core.audit_verify().unwrap();
        assert_eq!(before["ok"], true, "{before}");

        // 3. Export clean JSON (stdout mode) & NDJSON (SIEM mode) and verify contents.
        let json_out = core.audit_export(json!({"format": "json"})).unwrap();
        let entries = json_out["bundle"]["audit_log"].as_array().unwrap();
        let exec_entry = entries
            .iter()
            .find(|e| e["action"] == "summon.finished" && e["target"] == sid)
            .expect("summon.finished must be hash-chained in audit_log");
        assert_eq!(exec_entry["outcome"], "returned");
        assert!(!exec_entry["detail"]["epitaph_hash"].as_str().unwrap_or("").is_empty());
        assert!(entries.iter().any(|e| e["action"] == "rbac.reagent_denied" && e["outcome"] == "denied"));
        let exec_seq = exec_entry["seq"].as_i64().unwrap();

        let ndjson_out = core.audit_export(json!({"format": "ndjson"})).unwrap();
        let lines: Vec<&str> = ndjson_out["ndjson"].as_str().unwrap().lines().collect();
        assert!(lines.len() >= 3);
        let manifest: Value = serde_json::from_str(lines.last().unwrap()).unwrap();
        assert_eq!(manifest["record_type"], "summonr-siem-manifest-v1");

        // 4. Simulate tampering with the execution record row in SQLite and verify detection.
        {
            let db = core.db.lock().unwrap();
            db.execute_batch(&format!(
                "DROP TRIGGER IF EXISTS audit_log_no_update;
                 UPDATE audit_log SET outcome='failed' WHERE seq={exec_seq};"
            ))
            .unwrap();
        }
        let after = core.audit_verify().unwrap();
        assert_eq!(after["ok"], false, "expected tamper detection: {after}");
        assert_eq!(after["problem"]["seq"], exec_seq, "{after}");

        drop(core);
    }

    #[test]
    fn pre_anchoring_epitaphs_are_legacy_but_later_gaps_fail() {
        let _principal = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);
        let (_temp, p) = test_paths("legacy-anchors");
        let core = Core::open(p.clone()).unwrap();
        let dir = p.state.parent().unwrap().to_path_buf();
        // Two runs recorded before cross-anchoring existed: epitaphs, no summon.finished.
        {
            let db = core.db.lock().unwrap();
            for (seq, run) in [(1, "s-legacy-one"), (2, "s-legacy-two")] {
                db.execute(
                    "INSERT INTO epitaphs (seq, run, link, body, sig, hash) VALUES (?1, ?2, '', '{\"ended\":1794831937477}', '', ?3)",
                    rusqlite::params![seq, run, format!("h{seq}")],
                )
                .unwrap();
            }
        }
        let only_legacy = core.audit_verify().unwrap();
        assert_eq!(only_legacy["ok"], true, "{only_legacy}");
        assert_eq!(only_legacy["legacy_unanchored_runs"], 2, "{only_legacy}");

        // A run under the current version is anchored; the legacy ones stay legacy.
        let rf = dir.join("pure.yaml");
        std::fs::write(
            &rf,
            "ritual: pure-legacy\nmana: {requests: 0, time: 1m}\nsteps:\n  - id: s\n    operation: data.trim\n    arguments: {text: \"  ok  \"}\nreturn:\n  out: \"${steps.s.output}\"\n",
        )
        .unwrap();
        core.inscribe(json!({"path": rf.to_str().unwrap()})).unwrap();
        let started = core.invoke(json!({"target": "pure-legacy", "cwd": "/"})).unwrap();
        let sid = started["summon"].as_str().unwrap().to_string();
        core.wait(json!({"summon": sid, "timeout_ms": 10_000})).unwrap();
        let mixed = core.audit_verify().unwrap();
        assert_eq!(mixed["ok"], true, "{mixed}");
        assert_eq!(mixed["legacy_unanchored_runs"], 2, "{mixed}");

        // An unanchored epitaph after the first anchored one is still a failure.
        {
            let db = core.db.lock().unwrap();
            db.execute(
                "INSERT INTO epitaphs (seq, run, link, body, sig, hash) VALUES (100, 's-forged', '', '{}', '', 'hx')",
                [],
            )
            .unwrap();
        }
        let gap = core.audit_verify().unwrap();
        assert_eq!(gap["ok"], false, "{gap}");
        assert!(
            gap["problem"]["reason"].as_str().unwrap().contains("s-forged"),
            "{gap}"
        );
        drop(core);
    }

    #[test]
    fn verify_evidence_bundle_rejects_omitted_audit_entries() {
        let _principal = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);
        let (_temp, p) = test_paths("bundle-gap");
        let core = Core::open(p.clone()).unwrap();
        let dir = p.state.parent().unwrap().to_path_buf();

        core.record_audit("test.one", "t1", "ok", json!({}));
        core.record_audit("test.two", "t2", "ok", json!({}));

        let bundle_file = dir.join("orig.bundle.json");
        core.audit_export(json!({"file": bundle_file.to_str().unwrap()}))
            .unwrap();

        // Remove the middle audit entry and re-sign the bundle with the core's key
        // to simulate a compromised exporter omitting a row.
        let mut env: Value =
            serde_json::from_str(&std::fs::read_to_string(&bundle_file).unwrap()).unwrap();
        let entries = env["bundle"]["audit_log"].as_array_mut().unwrap();
        assert!(entries.len() >= 3);
        entries.remove(1);
        let canonical = crate::util::canonical_json(&env["bundle"]);
        let new_hash = sha256_hex(canonical.as_bytes());
        let new_sig = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(core.key.sign(BUNDLE_DOMAIN, canonical.as_bytes()));
        env["bundle_hash"] = json!(new_hash);
        env["signature"] = json!(new_sig);

        let gap_file = dir.join("gap.bundle.json");
        std::fs::write(&gap_file, serde_json::to_string(&env).unwrap()).unwrap();
        let err = verify_evidence_bundle(gap_file.to_str().unwrap(), &core.key.public())
            .unwrap_err();
        assert_eq!(err.exit, 15);
        assert!(
            err.message.contains("sequence gap"),
            "expected sequence gap error, got: {}",
            err.message
        );

        drop(core);
    }

    fn resign_bundle_envelope(env: &mut Value, key: &crate::keys::Keypair) {
        let canonical = crate::util::canonical_json(&env["bundle"]);
        let new_hash = sha256_hex(canonical.as_bytes());
        let new_sig = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(key.sign(BUNDLE_DOMAIN, canonical.as_bytes()));
        env["bundle_hash"] = json!(new_hash);
        env["signature"] = json!(new_sig);
    }

    #[test]
    fn verify_evidence_bundle_rejects_tampered_epitaph_body() {
        let _principal = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);
        let (_temp, p) = test_paths("bundle-ep-body");
        let core = Core::open(p.clone()).unwrap();
        let dir = p.state.parent().unwrap().to_path_buf();

        let rf = dir.join("pure.yaml");
        std::fs::write(
            &rf,
            "ritual: pure-ep-body\nmana: {requests: 0, time: 1m}\nsteps:\n  - id: s\n    operation: data.trim\n    arguments: {text: \"  ok  \"}\nreturn:\n  out: \"${steps.s.output}\"\n",
        )
        .unwrap();
        core.inscribe(json!({"path": rf.to_str().unwrap()})).unwrap();
        let started = core.invoke(json!({"target": "pure-ep-body", "cwd": "/"})).unwrap();
        let sid = started["summon"].as_str().unwrap().to_string();
        let ended = core.wait(json!({"summon": sid, "timeout_ms": 10_000})).unwrap();
        assert_eq!(ended["outcome"], "returned");

        let bundle_file = dir.join("orig.bundle.json");
        core.audit_export(json!({"file": bundle_file.to_str().unwrap()}))
            .unwrap();

        let mut env: Value =
            serde_json::from_str(&std::fs::read_to_string(&bundle_file).unwrap()).unwrap();
        let orig_body = env["bundle"]["epitaphs"][0]["body"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(orig_body.contains("\"outcome\":\"returned\""), "{orig_body}");
        let tampered_body = orig_body.replacen("\"outcome\":\"returned\"", "\"outcome\":\"failed\"", 1);
        assert_ne!(orig_body, tampered_body);
        env["bundle"]["epitaphs"][0]["body"] = json!(tampered_body);
        resign_bundle_envelope(&mut env, &core.key);

        let tampered_file = dir.join("tampered-body.bundle.json");
        std::fs::write(&tampered_file, serde_json::to_string(&env).unwrap()).unwrap();
        let err = verify_evidence_bundle(tampered_file.to_str().unwrap(), &core.key.public())
            .expect_err("tampered epitaph body must fail verification");
        assert_eq!(err.code, "verification_failed", "{err:?}");
        assert_eq!(err.exit, 15, "{err:?}");
        assert!(
            err.message.contains("body does not match its link"),
            "expected body mismatch error, got: {}",
            err.message
        );

        drop(core);
    }

    #[test]
    fn verify_evidence_bundle_rejects_omitted_middle_epitaph() {
        let _principal = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);
        let (_temp, p) = test_paths("bundle-ep-gap");
        let core = Core::open(p.clone()).unwrap();
        let dir = p.state.parent().unwrap().to_path_buf();

        let rf = dir.join("pure.yaml");
        std::fs::write(
            &rf,
            "ritual: pure-ep-gap\nmana: {requests: 0, time: 1m}\nsteps:\n  - id: s\n    operation: data.trim\n    arguments: {text: \"  ok  \"}\nreturn:\n  out: \"${steps.s.output}\"\n",
        )
        .unwrap();
        core.inscribe(json!({"path": rf.to_str().unwrap()})).unwrap();
        for _ in 0..3 {
            let started = core.invoke(json!({"target": "pure-ep-gap", "cwd": "/"})).unwrap();
            let sid = started["summon"].as_str().unwrap().to_string();
            let ended = core.wait(json!({"summon": sid, "timeout_ms": 10_000})).unwrap();
            assert_eq!(ended["outcome"], "returned");
        }

        let bundle_file = dir.join("orig.bundle.json");
        core.audit_export(json!({"file": bundle_file.to_str().unwrap()}))
            .unwrap();

        let mut env: Value =
            serde_json::from_str(&std::fs::read_to_string(&bundle_file).unwrap()).unwrap();
        let remaining_hashes: Vec<String> = {
            let epitaphs = env["bundle"]["epitaphs"].as_array_mut().unwrap();
            assert_eq!(epitaphs.len(), 3);
            epitaphs.remove(1);
            epitaphs
                .iter()
                .map(|e| e["hash"].as_str().unwrap().to_string())
                .collect()
        };
        env["bundle"]["epitaph_merkle_root"] =
            json!(crate::epitaph::merkle_root(&remaining_hashes));
        resign_bundle_envelope(&mut env, &core.key);

        let gap_file = dir.join("ep-gap.bundle.json");
        std::fs::write(&gap_file, serde_json::to_string(&env).unwrap()).unwrap();
        let err = verify_evidence_bundle(gap_file.to_str().unwrap(), &core.key.public())
            .expect_err("omitted middle epitaph must fail verification");
        assert_eq!(err.code, "verification_failed", "{err:?}");
        assert_eq!(err.exit, 15, "{err:?}");
        assert!(
            err.message.contains("sequence gap"),
            "expected sequence gap error, got: {}",
            err.message
        );

        drop(core);
    }

    #[test]
    fn verify_evidence_bundle_checks_epitaph_continuity_and_windowing() {
        let _principal = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);
        let (_temp, p) = test_paths("bundle-ep-window");
        let core = Core::open(p.clone()).unwrap();
        let dir = p.state.parent().unwrap().to_path_buf();

        let rf = dir.join("pure.yaml");
        std::fs::write(
            &rf,
            "ritual: pure-ep-win\nmana: {requests: 0, time: 1m}\nsteps:\n  - id: s\n    operation: data.trim\n    arguments: {text: \"  ok  \"}\nreturn:\n  out: \"${steps.s.output}\"\n",
        )
        .unwrap();
        core.inscribe(json!({"path": rf.to_str().unwrap()})).unwrap();
        for _ in 0..4 {
            let started = core.invoke(json!({"target": "pure-ep-win", "cwd": "/"})).unwrap();
            let sid = started["summon"].as_str().unwrap().to_string();
            let ended = core.wait(json!({"summon": sid, "timeout_ms": 10_000})).unwrap();
            assert_eq!(ended["outcome"], "returned");
        }

        let bundle_file = dir.join("orig.bundle.json");
        core.audit_export(json!({"file": bundle_file.to_str().unwrap()}))
            .unwrap();
        let orig_env: Value =
            serde_json::from_str(&std::fs::read_to_string(&bundle_file).unwrap()).unwrap();

        let write_and_verify = |name: &str, mut env: Value| {
            let hashes: Vec<String> = env["bundle"]["epitaphs"]
                .as_array()
                .unwrap()
                .iter()
                .map(|e| e["hash"].as_str().unwrap().to_string())
                .collect();
            env["bundle"]["epitaph_merkle_root"] = json!(crate::epitaph::merkle_root(&hashes));
            resign_bundle_envelope(&mut env, &core.key);
            let f = dir.join(name);
            std::fs::write(&f, serde_json::to_string(&env).unwrap()).unwrap();
            verify_evidence_bundle(f.to_str().unwrap(), &core.key.public())
        };

        // 1. Unfiltered bundle dropping leading epitaph #1 must fail.
        let mut no_head = orig_env.clone();
        no_head["bundle"]["epitaphs"]
            .as_array_mut()
            .unwrap()
            .remove(0);
        let err = write_and_verify("no-head.bundle.json", no_head).unwrap_err();
        assert_eq!(err.exit, 15);
        assert!(
            err.message.contains("must start at seq 1"),
            "got: {}",
            err.message
        );

        // 2. Full windowed export from `audit_export` (`window.from_ms` set) keeps all epitaphs from seq 1 and passes.
        let win_full_file = dir.join("win-full.bundle.json");
        core.audit_export(json!({
            "file": win_full_file.to_str().unwrap(),
            "from_ms": 1
        }))
        .unwrap();
        let ok_full =
            verify_evidence_bundle(win_full_file.to_str().unwrap(), &core.key.public()).unwrap();
        assert_eq!(ok_full["ok"], true);
        assert_eq!(ok_full["epitaphs"], 4);

        // 3. Empty epitaphs list (with matching empty Merkle root) remains valid.
        let mut empty_ep = orig_env.clone();
        empty_ep["bundle"]["epitaphs"] = json!([]);
        let ok_empty = write_and_verify("empty-ep.bundle.json", empty_ep).unwrap();
        assert_eq!(ok_empty["ok"], true);
        assert_eq!(ok_empty["epitaphs"], 0);

        // 4. Spliced epitaph #2 signed by the same core key with wrong `prev` hash fails.
        let mut spliced = orig_env.clone();
        let orig_ep2_body: Value = serde_json::from_str(
            spliced["bundle"]["epitaphs"][1]["body"].as_str().unwrap(),
        )
        .unwrap();
        let forged_ep2 = crate::epitaph::seal(&core.key, 2, &"f".repeat(64), &orig_ep2_body);
        spliced["bundle"]["epitaphs"][1] = json!({
            "seq": 2,
            "run": orig_ep2_body["run"],
            "link": forged_ep2.link,
            "body": forged_ep2.body,
            "sig": forged_ep2.sig,
            "hash": forged_ep2.hash,
        });
        let err = write_and_verify("spliced.bundle.json", spliced).unwrap_err();
        assert_eq!(err.exit, 15);
        assert!(
            err.message.contains("prev does not link"),
            "got: {}",
            err.message
        );

        // 5. Tampered outer `seq` or `run` column on an epitaph fails even when link & body match each other.
        let mut bad_seq_col = orig_env.clone();
        bad_seq_col["bundle"]["epitaphs"][0]["seq"] = json!(99);
        let err = write_and_verify("bad-seq-col.bundle.json", bad_seq_col).unwrap_err();
        assert_eq!(err.exit, 15);
        assert!(err.message.contains("seq column"), "got: {}", err.message);

        let mut bad_run_col = orig_env;
        bad_run_col["bundle"]["epitaphs"][0]["run"] = json!("s-forged");
        let err = write_and_verify("bad-run-col.bundle.json", bad_run_col).unwrap_err();
        assert_eq!(err.exit, 15);
        assert!(err.message.contains("run column"), "got: {}", err.message);

        drop(core);
    }

    #[test]
    fn verify_evidence_bundle_rejects_windowed_bundle_with_dropped_leading_epitaphs() {
        let _principal = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);
        let (_temp, p) = test_paths("bundle-ep-win-drop-head");
        let core = Core::open(p.clone()).unwrap();
        let dir = p.state.parent().unwrap().to_path_buf();

        let rf = dir.join("pure.yaml");
        std::fs::write(
            &rf,
            "ritual: pure-ep-win-head\nmana: {requests: 0, time: 1m}\nsteps:\n  - id: s\n    operation: data.trim\n    arguments: {text: \"  ok  \"}\nreturn:\n  out: \"${steps.s.output}\"\n",
        )
        .unwrap();
        core.inscribe(json!({"path": rf.to_str().unwrap()})).unwrap();
        for _ in 0..3 {
            let started = core
                .invoke(json!({"target": "pure-ep-win-head", "cwd": "/"}))
                .unwrap();
            let sid = started["summon"].as_str().unwrap().to_string();
            let ended = core.wait(json!({"summon": sid, "timeout_ms": 10_000})).unwrap();
            assert_eq!(ended["outcome"], "returned");
        }

        let bundle_file = dir.join("win.bundle.json");
        core.audit_export(json!({
            "file": bundle_file.to_str().unwrap(),
            "from_ms": 1
        }))
        .unwrap();

        let mut env: Value =
            serde_json::from_str(&std::fs::read_to_string(&bundle_file).unwrap()).unwrap();
        assert!(!env["bundle"]["window"]["from_ms"].is_null());
        let remaining_hashes: Vec<String> = {
            let epitaphs = env["bundle"]["epitaphs"].as_array_mut().unwrap();
            assert_eq!(epitaphs.len(), 3);
            epitaphs.remove(0);
            epitaphs
                .iter()
                .map(|e| e["hash"].as_str().unwrap().to_string())
                .collect()
        };
        env["bundle"]["epitaph_merkle_root"] =
            json!(crate::epitaph::merkle_root(&remaining_hashes));
        resign_bundle_envelope(&mut env, &core.key);

        let dropped_file = dir.join("win-dropped-head.bundle.json");
        std::fs::write(&dropped_file, serde_json::to_string(&env).unwrap()).unwrap();
        let err = verify_evidence_bundle(dropped_file.to_str().unwrap(), &core.key.public())
            .expect_err("windowed bundle with dropped leading epitaphs must fail verification");
        assert_eq!(err.code, "verification_failed", "{err:?}");
        assert_eq!(err.exit, 15, "{err:?}");
        assert!(
            err.message.contains("must start at seq 1"),
            "expected seq 1 start error, got: {}",
            err.message
        );

        drop(core);
    }

    #[test]
    fn audit_prune_rejects_i64_overflow_days_and_auditor_cannot_write_host_files() {
        let (_temp, p) = test_paths("prune-overflow-auditor-file");
        let core = Core::open(p.clone()).unwrap();
        let dir = p.state.parent().unwrap().to_path_buf();

        // 1. days * 86_400_000 fits in u64 but exceeds i64::MAX -> must fail with days overflow.
        let err = core
            .audit_prune(json!({"days": 106_751_991_168_u64}))
            .unwrap_err();
        assert_eq!(err.code, "invalid_input");
        assert!(err.message.contains("days overflow"), "{err:?}");

        // 2. Read-only auditor must NOT be able to overwrite arbitrary host files via audit_export.
        let victim = dir.join("do-not-overwrite.txt");
        std::fs::write(&victim, "original-secret-config").unwrap();
        let aud_key = crate::keys::generate();
        core.operator_add(json!({
            "name": "carol",
            "template": "auditor",
            "key": aud_key.public().text()
        }))
        .unwrap();

        let nonce = crate::envelope::new_nonce();
        let req = crate::envelope::seal_request(
            &aud_key,
            &core.key.public().id(),
            "audit_export",
            &json!({"file": victim.to_str().unwrap()}),
            now_ms(),
            &nonce,
        );
        let rep = core.handle_signed(&req);
        let denied = crate::envelope::open_reply(&rep, &core.key.public(), &nonce)
            .unwrap()
            .unwrap_err();
        assert_eq!(denied.code, "not_authorized", "{denied:?}");
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "original-secret-config");

        // Streaming inline (without `file`) must still succeed for auditor.
        let nonce2 = crate::envelope::new_nonce();
        let req2 = crate::envelope::seal_request(
            &aud_key,
            &core.key.public().id(),
            "audit_export",
            &json!({"format": "json"}),
            now_ms(),
            &nonce2,
        );
        let rep2 = core.handle_signed(&req2);
        let ok = crate::envelope::open_reply(&rep2, &core.key.public(), &nonce2)
            .unwrap()
            .unwrap();
        assert!(ok["bundle"]["audit_log"].is_array());

        drop(core);
    }

    #[test]
    fn audit_verify_catches_tail_truncation_of_summon_finished() {
        let (_temp, p) = test_paths("audit-tail-trunc");
        let core = Core::open(p.clone()).unwrap();
        let _principal = principal::PrincipalGuard::enter(principal::PrincipalId::Owner);
        let yaml = "language_version: 1\nritual: echo\nsteps:\n  - id: a\n    operation: data.trim\n    arguments: {text: ' hi '}\nreturn: {v: '${steps.a.output}'}\n";
        let f = p.state.parent().unwrap().join("echo.yaml");
        std::fs::write(&f, yaml).unwrap();
        core.dispatch("inscribe", json!({"path": f.to_str().unwrap()})).unwrap();
        let started = core.dispatch("invoke", json!({"target": "echo"})).unwrap();
        let sid = started["summon"].as_str().unwrap().to_string();
        core.dispatch("wait", json!({"summon": sid})).unwrap();

        let ok = core.audit_verify().unwrap();
        assert_eq!(ok["ok"], true, "{ok}");

        // Delete the tail `summon.finished` row from `audit_log` while leaving the epitaph intact.
        {
            let db = core.db.lock().unwrap();
            db.execute_batch(
                "DROP TRIGGER IF EXISTS audit_log_no_delete;
                 DELETE FROM audit_log WHERE action='summon.finished';",
            )
            .unwrap();
        }
        let after = core.audit_verify().unwrap();
        assert_eq!(after["ok"], false, "expected tail truncation detection: {after}");
        assert!(
            after["problem"]["reason"].as_str().unwrap_or("").contains("summon.finished"),
            "{after}"
        );
        drop(core);
    }

    #[test]
    fn inscribe_and_grant_confirm_roll_back_on_audit_or_state_failure() {
        use super::test_home::Home;
        let home = Home::new("");
        let v1 = json!({
            "ritual": "atomic-ritual",
            "reagents": {"mail": {"select": ["search"]}},
            "requires": [{"reagent": "mail", "action": "search", "on": {"folder": "Inbox"}}],
            "steps": [{"id": "s1", "operation": "mail.search", "arguments": {"folder": "Inbox"}}]
        });
        let v2 = json!({
            "ritual": "atomic-ritual",
            "reagents": {"mail": {"select": ["search"]}},
            "requires": [{"reagent": "mail", "action": "search", "on": {"folder": "Inbox"}}],
            "steps": [{"id": "s2", "operation": "mail.search", "arguments": {"folder": "Inbox"}}]
        });
        let path = home.root.join("atomic-ritual.yaml");
        std::fs::write(&path, v1.to_string()).unwrap();

        let sql = |q: &str| home.core.db.lock().unwrap().execute_batch(q).unwrap();
        let audit_count = |action: &str| -> i64 {
            home.core
                .db
                .lock()
                .unwrap()
                .query_row(
                    "SELECT COUNT(*) FROM audit_log WHERE action=?1",
                    params![action],
                    |r| r.get(0),
                )
                .unwrap()
        };

        // 1. inscribe: audit failure rolls back rituals insert
        sql("CREATE TRIGGER fail_audit BEFORE INSERT ON audit_log WHEN NEW.action='ritual.inscribe'
             BEGIN SELECT RAISE(FAIL, 'test: inscribe audit failed'); END;");
        let err = home
            .call("inscribe", json!({"path": path.to_str().unwrap()}))
            .unwrap_err();
        assert_eq!(err.code, "storage_failed", "{err:?}");
        sql("DROP TRIGGER fail_audit;");
        assert!(home.core.load_ritual("atomic-ritual", None).unwrap().is_none());
        assert_eq!(audit_count("ritual.inscribe"), 0);

        // 2. inscribe reverse: rituals insert failure leaves no audit row
        sql("CREATE TRIGGER fail_rituals BEFORE INSERT ON rituals
             BEGIN SELECT RAISE(FAIL, 'test: rituals insert failed'); END;");
        let err = home
            .call("inscribe", json!({"path": path.to_str().unwrap()}))
            .unwrap_err();
        assert_eq!(err.code, "storage_failed", "{err:?}");
        sql("DROP TRIGGER fail_rituals;");
        assert!(home.core.load_ritual("atomic-ritual", None).unwrap().is_none());
        assert_eq!(audit_count("ritual.inscribe"), 0);

        // Normal inscribe v1 + grant + inscribe v2 (suspends grant)
        home.call("inscribe", json!({"path": path.to_str().unwrap()}))
            .unwrap();
        home.call(
            "grant",
            json!({
                "ritual": "atomic-ritual",
                "scopes": [{"reagent": "mail", "select": ["search"]}],
                "on": {"folder": "Inbox"}
            }),
        )
        .unwrap();
        std::fs::write(&path, v2.to_string()).unwrap();
        let saved_v2 = home
            .call("inscribe", json!({"path": path.to_str().unwrap(), "replace": true}))
            .unwrap();
        let v2_hash = saved_v2["hash"].as_str().unwrap().to_string();

        // 3. grant_confirm: audit failure rolls back grant confirmation
        sql("CREATE TRIGGER fail_audit BEFORE INSERT ON audit_log WHEN NEW.action='grant.confirm'
             BEGIN SELECT RAISE(FAIL, 'test: confirm audit failed'); END;");
        let err = home
            .call(
                "grant_confirm",
                json!({"ritual": "atomic-ritual", "expected_hash": v2_hash}),
            )
            .unwrap_err();
        assert_eq!(err.code, "storage_failed", "{err:?}");
        sql("DROP TRIGGER fail_audit;");
        assert!(home.core.grants_for("atomic-ritual", &v2_hash).unwrap().is_empty());
        assert_eq!(audit_count("grant.confirm"), 0);

        // 4. grant_confirm reverse: grants insert failure leaves no audit row
        sql("CREATE TRIGGER fail_grants BEFORE INSERT ON grants
             BEGIN SELECT RAISE(FAIL, 'test: grants insert failed'); END;");
        let err = home
            .call(
                "grant_confirm",
                json!({"ritual": "atomic-ritual", "expected_hash": v2_hash}),
            )
            .unwrap_err();
        assert_eq!(err.code, "storage_failed", "{err:?}");
        sql("DROP TRIGGER fail_grants;");
        assert!(home.core.grants_for("atomic-ritual", &v2_hash).unwrap().is_empty());
        assert_eq!(audit_count("grant.confirm"), 0);

        // Normal confirm succeeds and verification passes
        let confirmed = home
            .call(
                "grant_confirm",
                json!({"ritual": "atomic-ritual", "expected_hash": v2_hash}),
            )
            .unwrap();
        assert_eq!(confirmed["approved"], true);
        assert_eq!(home.core.grants_for("atomic-ritual", &v2_hash).unwrap().len(), 1);
        assert_eq!(audit_count("grant.confirm"), 1);
        assert_eq!(home.call("audit_verify", json!({})).unwrap()["ok"], true);
        assert_eq!(home.call("chain_verify", json!({})).unwrap()["ok"], true);
    }

    #[test]
    fn familiar_allow_and_disallow_roll_back_on_audit_or_state_failure() {
        use super::test_home::Home;
        let home = Home::new("");
        home.inscribe_def(
            json!({
                "ritual": "echo",
                "steps": [{"id": "a", "operation": "data.trim", "arguments": {"text": " hi "}}],
                "return": {"v": "${steps.a.output}"}
            }),
            false,
        );
        home.call("familiar_new", json!({"name": "scout"})).unwrap();

        let sql = |q: &str| home.core.db.lock().unwrap().execute_batch(q).unwrap();
        let audit_count = |action: &str| -> i64 {
            home.core
                .db
                .lock()
                .unwrap()
                .query_row(
                    "SELECT COUNT(*) FROM audit_log WHERE action=?1",
                    params![action],
                    |r| r.get(0),
                )
                .unwrap()
        };

        let scout_rituals = || -> Vec<String> {
            home.core
                .principal_row(&super::principal::PrincipalId::Familiar("scout".into()))
                .unwrap()
                .unwrap()
                .scope
                .rituals
        };

        // 1. familiar_allow: audit failure rolls back scope rituals
        sql("CREATE TRIGGER fail_audit BEFORE INSERT ON audit_log WHEN NEW.action='familiar.allow'
             BEGIN SELECT RAISE(FAIL, 'test: familiar allow audit failed'); END;");
        let err = home
            .call("familiar_allow", json!({"name": "scout", "rituals": ["echo"]}))
            .unwrap_err();
        assert_eq!(err.code, "storage_failed", "{err:?}");
        sql("DROP TRIGGER fail_audit;");
        assert_eq!(scout_rituals(), Vec::<String>::new());
        assert_eq!(audit_count("familiar.allow"), 0);

        // 2. familiar_allow reverse: principals update failure leaves no audit row
        sql("CREATE TRIGGER fail_fam BEFORE UPDATE ON principals
             BEGIN SELECT RAISE(FAIL, 'test: familiar update failed'); END;");
        let err = home
            .call("familiar_allow", json!({"name": "scout", "rituals": ["echo"]}))
            .unwrap_err();
        assert_eq!(err.code, "storage_failed", "{err:?}");
        sql("DROP TRIGGER fail_fam;");
        assert_eq!(scout_rituals(), Vec::<String>::new());
        assert_eq!(audit_count("familiar.allow"), 0);

        // Normal allow succeeds
        home.call("familiar_allow", json!({"name": "scout", "rituals": ["echo"]}))
            .unwrap();
        assert_eq!(scout_rituals(), vec!["echo".to_string()]);
        assert_eq!(audit_count("familiar.allow"), 1);

        // 3. familiar_disallow: audit failure rolls back scope rituals
        sql("CREATE TRIGGER fail_audit BEFORE INSERT ON audit_log WHEN NEW.action='familiar.disallow'
             BEGIN SELECT RAISE(FAIL, 'test: familiar disallow audit failed'); END;");
        let err = home
            .call("familiar_disallow", json!({"name": "scout", "rituals": ["echo"]}))
            .unwrap_err();
        assert_eq!(err.code, "storage_failed", "{err:?}");
        sql("DROP TRIGGER fail_audit;");
        assert_eq!(scout_rituals(), vec!["echo".to_string()]);
        assert_eq!(audit_count("familiar.disallow"), 0);

        // 4. familiar_disallow reverse: principals update failure leaves no audit row
        sql("CREATE TRIGGER fail_fam BEFORE UPDATE ON principals
             BEGIN SELECT RAISE(FAIL, 'test: familiar update failed'); END;");
        let err = home
            .call("familiar_disallow", json!({"name": "scout", "rituals": ["echo"]}))
            .unwrap_err();
        assert_eq!(err.code, "storage_failed", "{err:?}");
        sql("DROP TRIGGER fail_fam;");
        assert_eq!(scout_rituals(), vec!["echo".to_string()]);
        assert_eq!(audit_count("familiar.disallow"), 0);

        // Normal disallow succeeds and verify passes
        home.call("familiar_disallow", json!({"name": "scout", "rituals": ["echo"]}))
            .unwrap();
        assert_eq!(scout_rituals(), Vec::<String>::new());
        assert_eq!(audit_count("familiar.disallow"), 1);
        assert_eq!(home.call("audit_verify", json!({})).unwrap()["ok"], true);
        assert_eq!(home.call("chain_verify", json!({})).unwrap()["ok"], true);
    }

    #[test]
    fn petition_deny_and_permit_roll_back_on_audit_or_state_failure() {
        use super::test_home::Home;
        let setup_held = || {
            let (home, mail_root) = Home::triage();
            home.run(json!({
                "target": "inbox-triage",
                "model": "mock/keyword",
                "args": {"count": 1, "apply": true, "hold": true}
            }));
            let pets = home.call("petitions", json!({"status": "pending"})).unwrap();
            let pid = pets[0]["id"].as_str().unwrap().to_string();
            (home, mail_root, pid)
        };

        // --- Part A: Petition DENY rolls back cleanly to `pending` ---
        let (home, _mail, pid) = setup_held();
        let sql = |h: &Home, q: &str| h.core.db.lock().unwrap().execute_batch(q).unwrap();
        let pet_status = |h: &Home, id: &str| -> String {
            h.core
                .db
                .lock()
                .unwrap()
                .query_row("SELECT status FROM petitions WHERE id=?1", params![id], |r| r.get(0))
                .unwrap()
        };
        let ep_count = |h: &Home, id: &str| -> i64 {
            let run = format!("petition:{id}");
            h.core
                .db
                .lock()
                .unwrap()
                .query_row("SELECT COUNT(*) FROM epitaphs WHERE run=?1", params![run], |r| r.get(0))
                .unwrap()
        };
        let audit_count = |h: &Home, action: &str| -> i64 {
            h.core
                .db
                .lock()
                .unwrap()
                .query_row(
                    "SELECT COUNT(*) FROM audit_log WHERE action=?1",
                    params![action],
                    |r| r.get(0),
                )
                .unwrap()
        };

        // Audit failure on deny -> petition stays `pending`, no epitaph, no audit row
        sql(
            &home,
            "CREATE TRIGGER fail_audit BEFORE INSERT ON audit_log WHEN NEW.action='petition.decide'
             BEGIN SELECT RAISE(FAIL, 'test: petition deny audit failed'); END;",
        );
        let err = home
            .call("petition_decide", json!({"ids": [&pid], "permit": false}))
            .unwrap_err();
        assert_eq!(err.code, "storage_failed", "{err:?}");
        sql(&home, "DROP TRIGGER fail_audit;");
        assert_eq!(pet_status(&home, &pid), "pending");
        assert_eq!(ep_count(&home, &pid), 0);
        assert_eq!(audit_count(&home, "petition.decide"), 0);

        // Reverse: petitions update failure on deny -> no epitaph, no audit row
        sql(
            &home,
            "CREATE TRIGGER fail_pet BEFORE UPDATE ON petitions
             BEGIN SELECT RAISE(FAIL, 'test: petition update failed'); END;",
        );
        let err = home
            .call("petition_decide", json!({"ids": [&pid], "permit": false}))
            .unwrap_err();
        assert_eq!(err.code, "storage_failed", "{err:?}");
        sql(&home, "DROP TRIGGER fail_pet;");
        assert_eq!(pet_status(&home, &pid), "pending");
        assert_eq!(ep_count(&home, &pid), 0);
        assert_eq!(audit_count(&home, "petition.decide"), 0);

        // Normal deny succeeds and verify passes
        home.call("petition_decide", json!({"ids": [&pid], "permit": false}))
            .unwrap();
        assert_eq!(pet_status(&home, &pid), "denied");
        assert_eq!(ep_count(&home, &pid), 1);
        assert_eq!(audit_count(&home, "petition.decide"), 1);
        assert_eq!(home.call("audit_verify", json!({})).unwrap()["ok"], true);
        assert_eq!(home.call("chain_verify", json!({})).unwrap()["ok"], true);

        // --- Part B: Petition PERMIT rolls back status + epitaph on audit failure ---
        let (home_p, _mail_p, pid_p) = setup_held();
        sql(
            &home_p,
            "CREATE TRIGGER fail_audit BEFORE INSERT ON audit_log WHEN NEW.action='petition.decide'
             BEGIN SELECT RAISE(FAIL, 'test: petition permit audit failed'); END;",
        );
        let err = home_p
            .call("petition_decide", json!({"ids": [&pid_p], "permit": true}))
            .unwrap_err();
        assert_eq!(err.code, "storage_failed", "{err:?}");
        sql(&home_p, "DROP TRIGGER fail_audit;");
        assert_ne!(pet_status(&home_p, &pid_p), "applied");
        assert_eq!(ep_count(&home_p, &pid_p), 0);
        assert_eq!(audit_count(&home_p, "petition.decide"), 0);

        // Reverse: petitions update to `applied` fails -> no epitaph, no audit row
        let (home_r, _mail_r, pid_r) = setup_held();
        sql(
            &home_r,
            "CREATE TRIGGER fail_pet BEFORE UPDATE ON petitions WHEN NEW.status='applied'
             BEGIN SELECT RAISE(FAIL, 'test: petition applied update failed'); END;",
        );
        let err = home_r
            .call("petition_decide", json!({"ids": [&pid_r], "permit": true}))
            .unwrap_err();
        assert_eq!(err.code, "storage_failed", "{err:?}");
        sql(&home_r, "DROP TRIGGER fail_pet;");
        assert_ne!(pet_status(&home_r, &pid_r), "applied");
        assert_eq!(ep_count(&home_r, &pid_r), 0);
        assert_eq!(audit_count(&home_r, "petition.decide"), 0);

        // Normal permit succeeds, moves message, and verify passes
        let (home_ok, mail_ok, pid_ok) = setup_held();
        home_ok
            .call("petition_decide", json!({"ids": [&pid_ok], "permit": true}))
            .unwrap();
        assert_eq!(pet_status(&home_ok, &pid_ok), "applied");
        assert!(mail_ok.join("mail/Receipts/001.eml").exists());
        assert_eq!(ep_count(&home_ok, &pid_ok), 1);
        assert_eq!(audit_count(&home_ok, "petition.decide"), 1);
        assert_eq!(home_ok.call("audit_verify", json!({})).unwrap()["ok"], true);
        assert_eq!(home_ok.call("chain_verify", json!({})).unwrap()["ok"], true);
    }

    #[test]
    fn audit_prune_and_audit_export_roll_back_on_audit_or_state_failure() {
        use super::test_home::Home;
        let home = Home::new("");
        home.inscribe_def(
            json!({
                "ritual": "echo",
                "steps": [{"id": "a", "operation": "data.trim", "arguments": {"text": " hi "}}],
                "return": {"v": "${steps.a.output}"}
            }),
            false,
        );
        let started = home.call("invoke", json!({"target": "echo"})).unwrap();
        home.call("wait", json!({"summon": started["summon"]})).unwrap();

        let sql = |q: &str| home.core.db.lock().unwrap().execute_batch(q).unwrap();
        let count = |table: &str| -> i64 {
            home.core
                .db
                .lock()
                .unwrap()
                .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
                .unwrap()
        };
        let audit_count = |action: &str| -> i64 {
            home.core
                .db
                .lock()
                .unwrap()
                .query_row(
                    "SELECT COUNT(*) FROM audit_log WHERE action=?1",
                    params![action],
                    |r| r.get(0),
                )
                .unwrap()
        };

        assert_eq!(count("summons"), 1);
        let events_before = count("events");
        assert!(events_before > 0);

        // 1. audit_prune: audit failure rolls back deletions
        sql("CREATE TRIGGER fail_audit BEFORE INSERT ON audit_log WHEN NEW.action='elegy.pruned'
             BEGIN SELECT RAISE(FAIL, 'test: prune audit failed'); END;");
        let err = home.call("audit_prune", json!({"days": 0})).unwrap_err();
        assert_eq!(err.code, "storage_failed", "{err:?}");
        sql("DROP TRIGGER fail_audit;");
        assert_eq!(count("summons"), 1);
        assert_eq!(count("events"), events_before);
        assert_eq!(audit_count("elegy.pruned"), 0);

        // 2. audit_prune reverse: summons delete failure rolls back events delete and leaves no audit row
        sql("CREATE TRIGGER fail_prune BEFORE DELETE ON summons
             BEGIN SELECT RAISE(FAIL, 'test: summons delete failed'); END;");
        let err = home.call("audit_prune", json!({"days": 0})).unwrap_err();
        assert_eq!(err.code, "storage_failed", "{err:?}");
        sql("DROP TRIGGER fail_prune;");
        assert_eq!(count("summons"), 1);
        assert_eq!(count("events"), events_before);
        assert_eq!(audit_count("elegy.pruned"), 0);

        // 3. audit_export (file): audit failure leaves no target file and no audit row
        let out_file = home.root.join("evidence.json");
        sql("CREATE TRIGGER fail_audit BEFORE INSERT ON audit_log WHEN NEW.action='audit.export'
             BEGIN SELECT RAISE(FAIL, 'test: export audit failed'); END;");
        let err = home
            .call("audit_export", json!({"file": out_file.to_str().unwrap()}))
            .unwrap_err();
        assert_eq!(err.code, "storage_failed", "{err:?}");
        assert!(!out_file.exists(), "target file must not be created when audit fails");
        assert_eq!(audit_count("audit.export"), 0);

        // 4. audit_export (stdout): audit failure returns error and no audit row
        let err = home.call("audit_export", json!({})).unwrap_err();
        assert_eq!(err.code, "storage_failed", "{err:?}");
        assert_eq!(audit_count("audit.export"), 0);
        sql("DROP TRIGGER fail_audit;");

        // 5. audit_export reverse: rename onto a directory fails and rolls back audit row
        let bad_target = home.root.join("dir-target");
        std::fs::create_dir_all(&bad_target).unwrap();
        let err = home
            .call("audit_export", json!({"file": bad_target.to_str().unwrap()}))
            .unwrap_err();
        assert_eq!(err.code, "invalid_input", "{err:?}");
        assert_eq!(audit_count("audit.export"), 0);

        // Normal audit_export + audit_prune succeed and verify passes
        home.call("audit_export", json!({"file": out_file.to_str().unwrap()}))
            .unwrap();
        assert!(out_file.exists());
        assert_eq!(audit_count("audit.export"), 1);
        let pruned = home.call("audit_prune", json!({"days": 0})).unwrap();
        assert_eq!(pruned["pruned"], 1);
        assert_eq!(count("summons"), 0);
        assert_eq!(audit_count("elegy.pruned"), 1);
        assert_eq!(home.call("audit_verify", json!({})).unwrap()["ok"], true);
        assert_eq!(home.call("chain_verify", json!({})).unwrap()["ok"], true);
    }

    #[test]
    fn audit_prune_preserves_ancestor_chain_of_pending_and_executing_child_petitions() {
        use super::test_home::Home;
        let home = Home::new("");
        let out_dir = home.root.join("out");
        std::fs::create_dir_all(&out_dir).unwrap();

        home.inscribe_def(
            json!({
                "ritual": "child-writer",
                "reagents": {"file": {"select": ["write_text"]}},
                "requires": [{"reagent": "file", "action": "write_text", "on": {"root": out_dir.to_str().unwrap()}}],
                "mana": {"requests": 0, "time": "1m"},
                "steps": [{
                    "id": "w",
                    "operation": "file.write_text",
                    "arguments": {"root": out_dir.to_str().unwrap(), "path": "child.txt", "text": "from-child"},
                    "hold": true
                }],
                "return": {"ok": true}
            }),
            false,
        );
        home.inscribe_def(
            json!({
                "ritual": "parent-caller",
                "reagents": {"file": {"select": ["write_text"]}},
                "requires": [{"reagent": "file", "action": "write_text", "on": {"root": out_dir.to_str().unwrap()}}],
                "mana": {"requests": 0, "time": "1m"},
                "steps": [{
                    "id": "sub",
                    "ritual": "child-writer",
                    "arguments": {}
                }],
                "return": {"ok": true}
            }),
            false,
        );
        home.call(
            "grant",
            json!({
                "ritual": "parent-caller",
                "scopes": [{"reagent": "file", "select": ["write_text"]}],
                "on": {"root": out_dir.to_str().unwrap()}
            }),
        )
        .unwrap();
        home.call(
            "grant",
            json!({
                "ritual": "child-writer",
                "scopes": [{"reagent": "file", "select": ["write_text"]}],
                "on": {"root": out_dir.to_str().unwrap()}
            }),
        )
        .unwrap();

        // Also run an unrelated ritual that SHOULD be pruned.
        home.inscribe_def(
            json!({
                "ritual": "unrelated",
                "steps": [{"id": "a", "operation": "data.trim", "arguments": {"text": "x"}}],
                "return": {"v": "${steps.a.output}"}
            }),
            false,
        );
        let un = home.call("invoke", json!({"target": "unrelated"})).unwrap();
        home.call("wait", json!({"summon": un["summon"], "timeout_ms": 10_000}))
            .unwrap();

        let started = home.call("invoke", json!({"target": "parent-caller"})).unwrap();
        let parent_id = started["summon"].as_str().unwrap().to_string();
        home.call("wait", json!({"summon": parent_id, "timeout_ms": 10_000}))
            .unwrap();

        let pets = home.call("petitions", json!({"status": "pending"})).unwrap();
        assert_eq!(pets.as_array().unwrap().len(), 1, "{pets}");
        let pid = pets[0]["id"].as_str().unwrap().to_string();
        let child_id = pets[0]["summon"].as_str().unwrap().to_string();
        assert_ne!(child_id, parent_id, "petition must belong to child summon");

        // Dry run and real prune with days=0 must prune ONLY `unrelated`, protecting both child and parent.
        let dry = home.call("audit_prune", json!({"days": 0, "dry_run": true})).unwrap();
        assert_eq!(dry["would_prune"], 1, "{dry}");
        let pruned = home.call("audit_prune", json!({"days": 0})).unwrap();
        assert_eq!(pruned["pruned"], 1, "{pruned}");

        // Mark petition as executing transiently and verify dry_run still protects both child and parent.
        home.core
            .db
            .lock()
            .unwrap()
            .execute("UPDATE petitions SET status='executing' WHERE id=?1", params![pid])
            .unwrap();
        let dry_exec = home.call("audit_prune", json!({"days": 0, "dry_run": true})).unwrap();
        assert_eq!(dry_exec["would_prune"], 0, "{dry_exec}");
        home.core
            .db
            .lock()
            .unwrap()
            .execute("UPDATE petitions SET status='pending' WHERE id=?1", params![pid])
            .unwrap();

        // Now permit the child's pending petition: it must succeed using the preserved root hash.
        let decided = home
            .call("petition_decide", json!({"ids": [&pid], "permit": true, "unbound": true}))
            .unwrap();
        assert_eq!(decided["decided"][0]["status"], "applied", "{decided}");
        assert_eq!(
            std::fs::read_to_string(out_dir.join("child.txt")).unwrap(),
            "from-child"
        );
    }
}
