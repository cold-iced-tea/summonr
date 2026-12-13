//! Core SQLite persistence: events, summons, checkpoints, effect fences, and
//! authorized atomic host exports.

use super::*;

/// Target specification for [`Core::write_host_export`].
pub(in crate::core) struct HostExport<'a> {
    pub(in crate::core) method: &'a str,
    pub(in crate::core) path: &'a Path,
    pub(in crate::core) tmp_prefix: &'a str,
    pub(in crate::core) replace: bool,
}

impl Core {
    // --------------------------------------------------------- host exports

    /// Authorize `Act::WritePath`, stage an export into a `0o600` `create_new`
    /// temp file with RAII cleanup, sync its contents, optionally record an
    /// audit entry in the same atomic publish boundary, publish via `rename`
    /// (`replace: true`) or `hard_link` + unlink (`replace: false`), sync the
    /// parent directory, and commit any audit transaction.
    pub(in crate::core) fn write_host_export<T>(
        &self,
        who: &principal::PrincipalId,
        spec: HostExport<'_>,
        write: impl FnOnce(&mut std::fs::File) -> Result<T, RpcErr>,
        audit: impl FnOnce(&T) -> Option<(&'static str, String, Value)>,
    ) -> Result<T, RpcErr> {
        let auth_write = |target: &Path| -> Result<(), RpcErr> {
            if let Err(err) = self.authorize(
                who,
                &principal::Act::WritePath {
                    method: spec.method,
                    path: target,
                },
            ) {
                if spec.method == "audit_export" {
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
                return Err(err);
            }
            Ok(())
        };

        // Authorize raw lexical path first so unauthorized callers cannot probe
        // parent directories or file existence.
        auth_write(spec.path)?;

        let conflict = || {
            RpcErr::conflict(format!(
                "{} already exists; use --replace to overwrite it",
                spec.path.display()
            ))
        };
        let write_err = |e: std::io::Error| {
            RpcErr::invalid(format!("cannot write {}: {e}", spec.path.display()))
        };

        let file_name = spec.path.file_name().ok_or_else(|| {
            RpcErr::invalid(format!(
                "cannot write {}: missing file name",
                spec.path.display()
            ))
        })?;
        let raw_parent = spec
            .path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let canon_parent = std::fs::canonicalize(raw_parent).map_err(write_err)?;
        let canon_target = canon_parent.join(file_name);

        // Re-authorize against the canonicalized destination so symlinks in
        // ancestor directories cannot escape `local_scope.paths`.
        auth_write(&canon_target)?;

        match std::fs::symlink_metadata(&canon_target) {
            Ok(_) if !spec.replace => return Err(conflict()),
            Ok(meta) if meta.file_type().is_symlink() || !meta.file_type().is_file() => {
                return Err(RpcErr::invalid(format!(
                    "refusing to overwrite symlink or non-regular file: {}",
                    spec.path.display()
                )));
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(write_err(e)),
        }

        struct StagedHostExport(PathBuf);
        impl Drop for StagedHostExport {
            fn drop(&mut self) {
                let _ = std::fs::remove_file(&self.0);
            }
        }

        let temp_path = canon_parent.join(new_id(spec.tmp_prefix));
        let mut file = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&temp_path)
            .map_err(write_err)?;
        let staged = StagedHostExport(temp_path);

        let result = write(&mut file)?;
        file.sync_all().map_err(write_err)?;
        drop(file);

        let publish = || -> Result<(), RpcErr> {
            if spec.replace {
                std::fs::rename(&staged.0, &canon_target).map_err(write_err)?;
            } else {
                std::fs::hard_link(&staged.0, &canon_target).map_err(|e| {
                    if e.kind() == std::io::ErrorKind::AlreadyExists {
                        conflict()
                    } else {
                        write_err(e)
                    }
                })?;
                let _ = std::fs::remove_file(&staged.0);
            }
            let _ = std::fs::File::open(&canon_parent).and_then(|d| d.sync_all());
            Ok(())
        };

        if let Some((action, target, detail)) = audit(&result) {
            self.db.tx(|tx| {
                self.audit_mutation(tx, action, &target, detail)?;
                publish()?;
                Ok(())
            })?;
        } else {
            publish()?;
        }
        Ok(result)
    }

    // ------------------------------------------------------------- storage

    pub fn emit(&self, summon: &str, kind: &str, text: &str, data: Value) {
        self.emit_with(summon, kind, text, data, true);
    }

    /// Record an audit entry and a summon event in a single SQLite transaction,
    /// publishing the event to live subscribers only after the transaction commits.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn record_audit_and_event(
        &self,
        summon: &str,
        actor: &str,
        action: &str,
        target: &str,
        outcome: &str,
        audit_detail: Value,
        event_kind: &str,
        event_text: &str,
        event_data: Value,
    ) {
        let ts = now_ms();
        let position: Option<(i64, i64)> = {
            let mut db = self.db.lock().unwrap();
            let res: rusqlite::Result<Option<i64>> = (|| {
                let tx = db.transaction()?;
                audit::append_audit_tx(
                    &tx,
                    &self.key,
                    actor,
                    action,
                    target,
                    outcome,
                    &audit_detail,
                )?;
                let seq = match tx.execute(
                    "INSERT INTO events (summon, seq, ts, kind, text, data)
                     VALUES (?1, (SELECT COALESCE(MAX(seq), 0) + 1 FROM events WHERE summon = ?1), ?2, ?3, ?4, ?5)",
                    params![summon, ts, event_kind, event_text, event_data.to_string()],
                ) {
                    Ok(_) => Some(tx.query_row(
                        "SELECT seq FROM events WHERE rowid = last_insert_rowid()",
                        [],
                        |row| row.get(0),
                    )?),
                    Err(error) if epitaphs::is_ended_event_refusal(&error) => None,
                    Err(error) => return Err(error),
                };
                tx.commit()?;
                Ok(seq)
            })();
            match res {
                Ok(Some(seq)) => Some((seq, ts)),
                Ok(None) => None,
                Err(error) => {
                    self.note_storage_error(format!("audit_log write failed: {error}"));
                    None
                }
            }
        };
        if let Some(position) = position {
            self.publish_event(summon, event_kind, event_text, &event_data, position);
        }
    }

    /// `durable: false` is for records of recomputable work (pure steps):
    /// the commit skips its fsync. Under WAL the next durable commit syncs
    /// it along with everything before it, in order, so a power loss can
    /// drop only a tail of such records, never reorder or tear them.
    pub fn emit_with(&self, summon: &str, kind: &str, text: &str, data: Value, durable: bool) {
        let position = {
            let db = self.db.lock().unwrap();
            self.record_event(&db, summon, kind, text, &data, durable)
        };
        if let Some(position) = position {
            self.publish_event(summon, kind, text, &data, position);
        }
    }

    /// Call with the database lock held. Events are stored before publication.
    pub(super) fn record_event(
        &self,
        db: &Connection,
        summon: &str,
        kind: &str,
        text: &str,
        data: &Value,
        durable: bool,
    ) -> Option<(i64, i64)> {
        let ts = now_ms();
        let result = relaxed(db, durable, |db| {
            db.execute(
                "INSERT INTO events (summon, seq, ts, kind, text, data)
                 VALUES (?1, (SELECT COALESCE(MAX(seq), 0) + 1 FROM events WHERE summon = ?1), ?2, ?3, ?4, ?5)",
                params![summon, ts, kind, text, data.to_string()],
            )?;
            db.query_row(
                "SELECT seq FROM events WHERE rowid = last_insert_rowid()",
                [],
                |row| row.get(0),
            )
        });
        match result {
            Ok(seq) => Some((seq, ts)),
            Err(error) if epitaphs::is_ended_event_refusal(&error) => {
                #[cfg(debug_assertions)]
                eprintln!("summonr core [debug]: dropped {kind} event for ended summon {summon}");
                None
            }
            Err(error) => {
                self.persisted(Err(error));
                None
            }
        }
    }

    pub(super) fn publish_event(&self, summon: &str, kind: &str, text: &str, data: &Value, (seq, ts): (i64, i64)) {
        let mut subs = self.event_subs.lock().unwrap();
        subs.retain(|sub| {
            if sub.summon.as_deref().is_some_and(|s| s != summon) {
                return true;
            }
            let mut ev = json!({"summon": summon, "seq": seq, "ts": ts, "kind": kind, "text": text});
            if !sub.slim {
                ev["data"] = data.clone();
            }
            // Never blocks the run that published it: a subscriber that
            // is gone, or that has stopped reading, is dropped.
            sub.tx.try_send(ev).is_ok()
        });
    }

    pub fn progress(&self, id: &str, done: u64, total: u64) {
        self.progress_with(id, done, total, true);
    }

    pub fn progress_with(&self, id: &str, done: u64, total: u64, durable: bool) {
        let db = self.db.lock().unwrap();
        self.persisted(relaxed(&db, durable, |db| {
            db.execute(
                "UPDATE summons SET done=?2, total=?3 WHERE id=?1",
                params![id, done as i64, total as i64],
            )
        }));
    }

    pub fn usage(&self, id: &str, requests: u64, tokens: u64, cost_microusd: Option<u64>) {
        self.usage_with(id, requests, tokens, cost_microusd, true);
    }

    pub fn usage_with(&self, id: &str, requests: u64, tokens: u64, cost_microusd: Option<u64>, durable: bool) {
        let db = self.db.lock().unwrap();
        self.persisted(relaxed(&db, durable, |db| {
            db.execute(
                "UPDATE summons SET requests=?2, tokens=?3, cost_microusd=?4 WHERE id=?1",
                params![id, requests as i64, tokens as i64, cost_microusd.map(|c| c as i64)],
            )
        }));
    }

    #[allow(clippy::too_many_arguments)]
    pub fn insert_summon(
        &self,
        id: &str,
        parent: Option<&str>,
        ritual: &str,
        version: u32,
        hash: &str,
        model: Option<&str>,
        inputs: &Value,
        mana: &Mana,
        series: Option<&str>,
    ) {
        self.insert_summon_with(id, parent, ritual, version, hash, model, inputs, mana, series, None, None, true);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn insert_summon_with(
        &self,
        id: &str,
        parent: Option<&str>,
        ritual: &str,
        version: u32,
        hash: &str,
        model: Option<&str>,
        inputs: &Value,
        mana: &Mana,
        series: Option<&str>,
        principal_id: Option<&str>,
        on_behalf: Option<&str>,
        durable: bool,
    ) {
        let db = self.db.lock().unwrap();
        self.persisted(relaxed(&db, durable, |db| {
            db.execute(
                "INSERT INTO summons (id, parent, series, ritual, version, hash, model, status, started, inputs, essence, principal_id, on_behalf)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'running', ?8, ?9, ?10, ?11, ?12)",
                params![id, parent, series, ritual, version, hash, model, now_ms(), inputs.to_string(), serde_json::to_string(mana).unwrap_or_default(), principal_id, on_behalf],
            )
        }));
    }

    pub fn finish_summon(&self, id: &str, fin: &Finished, cleanup: Value) {
        self.finish_summon_with_tools(id, fin, cleanup, None);
    }

    /// Atomically seal a summon's end inside `tx`: check pool watermarks,
    /// append `summon.end`, update the `summons` row to `status='ended'`,
    /// write the chained epitaph, finalize pool draws, and cross-anchor the
    /// `summon.finished` audit entry (preserving exact W-07 ordering).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn seal_summon_end_tx(
        &self,
        tx: &rusqlite::Transaction<'_>,
        id: &str,
        outcome: &str,
        event_text: &str,
        event_data: &Value,
        error: Option<&str>,
        result_fields: Option<(&Value, &Value, Option<u64>)>,
        fallback_actor: impl FnOnce() -> String,
    ) -> rusqlite::Result<usize> {
        let ended_ms = now_ms();
        let (ritual_name, familiar): (String, Option<String>) = tx
            .query_row(
                "SELECT ritual, familiar FROM summons WHERE id=?1",
                params![id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap_or_else(|_| (String::new(), None));
        let actor = familiar.unwrap_or_else(fallback_actor);
        // Evaluate pool watermarks BEFORE status='ended' so pool.watermark
        // events can be appended to this run and sealed into its epitaph.
        pools::check_watermarks_tx(tx, &self.key, &self.cfg, id, &actor, ended_ms)?;
        tx.execute(
            "INSERT INTO events (summon, seq, ts, kind, text, data) VALUES (?1, (SELECT COALESCE(MAX(seq),0)+1 FROM events WHERE summon=?1), ?2, 'summon.end', ?3, ?4)",
            params![id, ended_ms, event_text, event_data.to_string()],
        )?;
        let n = match result_fields {
            Some((result, cleanup, tool_calls)) => tx.execute(
                "UPDATE summons SET status='ended', outcome=?2, ended=?3, result=?4, error=?5, cleanup=?6, tool_calls=?7 WHERE id=?1",
                params![id, outcome, ended_ms, result.to_string(), error, cleanup.to_string(), tool_calls],
            )?,
            None => tx.execute(
                "UPDATE summons SET status='ended', outcome=?2, ended=?3, error=?4 WHERE id=?1",
                params![id, outcome, ended_ms, error],
            )?,
        };
        // Pitch #7 Simulation-Isolation Firewall: if a genuine simulation foil
        // envelope reaches live summon completion, refuse to write a real
        // epitaph and mark the summon failed cleanly WITHOUT returning a SQLite
        // error (which would otherwise poison durable storage_failed state).
        if let Some(marker) = epitaphs::detect_foil_in_summon_tx(tx, id)? {
            let foil_err = format!(
                "{}: simulation foil marker `{marker}` refused in real epitaph for `{id}`",
                crate::inoculation::E_FOIL_IN_LIVE_PATH
            );
            tx.execute(
                "UPDATE summons SET status='ended', outcome='failed', ended=?2, error=?3 WHERE id=?1",
                params![id, ended_ms, foil_err],
            )?;
            let (petitions, retries) = pools::summon_transaction_metrics_tx(tx, id)?;
            let shadow_cost_microusd = self.cfg.shadow_costs.cost_microusd(petitions, retries, 0);
            pools::finalize_draw_tx(tx, id, "", shadow_cost_microusd)?;
            audit::append_audit_tx(
                tx,
                &self.key,
                &actor,
                "summon.finished",
                id,
                "failed",
                &json!({
                    "ritual": ritual_name,
                    "epitaph_seq": 0,
                    "epitaph_hash": "",
                    "error": foil_err,
                }),
            )?;
            return Ok(n);
        }
        // No run ends without its epitaph: both commit together or not at all.
        epitaphs::write_epitaph(tx, &self.key, id)?;
        // Cross-anchor every completed execution record into the hash-chained audit_log.
        let (ep_seq, ep_hash): (i64, String) = tx
            .query_row(
                "SELECT seq, hash FROM epitaphs WHERE run=?1",
                params![id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap_or_else(|_| (0, String::new()));
        let (petitions, retries) = pools::summon_transaction_metrics_tx(tx, id)?;
        let shadow_cost_microusd = self.cfg.shadow_costs.cost_microusd(petitions, retries, 0);
        pools::finalize_draw_tx(tx, id, &ep_hash, shadow_cost_microusd)?;
        audit::append_audit_tx(
            tx,
            &self.key,
            &actor,
            "summon.finished",
            id,
            outcome,
            &json!({
                "ritual": ritual_name,
                "epitaph_seq": ep_seq,
                "epitaph_hash": ep_hash,
                "error": error,
            }),
        )?;
        Ok(n)
    }

    pub(super) fn finish_summon_with_tools(&self, id: &str, fin: &Finished, cleanup: Value, tool_calls: Option<u64>) {
        let text = match &fin.error {
            Some(e) => format!("{}: {e}", fin.outcome),
            None => fin.outcome.to_string(),
        };
        let result = (|| -> rusqlite::Result<usize> {
            let mut db = self.db.lock().unwrap();
            let tx = db.transaction()?;
            let n = self.seal_summon_end_tx(
                &tx,
                id,
                fin.outcome.as_str(),
                &text,
                &json!({"outcome": fin.outcome, "cleanup": cleanup}),
                fin.error.as_deref(),
                Some((&fin.result, &cleanup, tool_calls)),
                audit::current_actor,
            )?;
            tx.commit()?;
            Ok(n)
        })();
        self.persisted(result);
    }

    pub fn load_ritual(
        &self,
        name: &str,
        version: Option<u32>,
    ) -> Result<Option<ritual::Resolved>, RpcErr> {
        self.db.ritual(name, version)
    }
    pub(super) fn grants_for(&self, name: &str, hash: &str) -> Result<Vec<Grant>, RpcErr> {
        self.db.grants(name, hash)
    }

    pub(super) fn latest_pinned_work(&self, name: &str, version: u32) -> Result<Value, RpcErr> {
        let db = self.db.lock().unwrap();
        let latest: Option<u32> = db.query_row(
            "SELECT MAX(version) FROM rituals WHERE name=?1", [name], |row| row.get(0),
        ).map_err(storage_error)?;
        if latest == Some(version) {
            Store::older_pinned_work(&db, name, version)
        } else {
            Ok(json!({"jobs": [], "rite_steps": []}))
        }
    }
    pub(super) fn baseline(&self, name: &str, version: u32) -> Result<Option<Value>, RpcErr> {
        let mut baseline = self.db.baseline(name, version)?;
        let sites = baseline.as_mut()
            .and_then(|baseline| baseline.get_mut("fingerprint"))
            .and_then(|fingerprint| fingerprint.get_mut("sites"))
            .and_then(Value::as_object_mut);
        if let Some(sites) = sites {
            // Earlier baselines predate declarations. Treat their absent field
            // as undeclared so enabling attunement can still register as drift.
            for site in sites.values_mut().filter_map(Value::as_object_mut) {
                site.entry("attunement").or_insert_with(|| json!("undeclared"));
            }
        }
        Ok(baseline)
    }
    pub(super) fn summons(
        &self,
        filter: &str,
        arg: &str,
        limit: i64,
        full: bool,
    ) -> Result<Vec<Value>, RpcErr> {
        self.db.summons(filter, arg, limit, full)
    }

    pub(super) fn no_ritual_err_in(db: &Connection, name: &str, suffix: &str) -> RpcErr {
        let query = db
            .prepare("SELECT DISTINCT name FROM rituals ORDER BY name")
            .and_then(|mut st| {
                let rows = st.query_map([], |r| r.get::<_, String>(0))?;
                rows.collect::<Result<Vec<_>, _>>()
            });
        // Suggestion lookup is best-effort on an already-failing not-found path;
        // on a query error, suggest nothing rather than masking not_found.
        if let Ok(names) = query {
            if let Some(near) = crate::util::did_you_mean(name, names.iter().map(String::as_str)) {
                return RpcErr::not_found(format!(
                    "no ritual `{name}` in the grimoire (saved rituals); did you mean `{near}`?{suffix}"
                ));
            }
        }
        if suffix.is_empty() {
            RpcErr::not_found(format!(
                "no ritual `{name}` in the grimoire (saved rituals); run `summonr grimoire` to list them"
            ))
        } else {
            RpcErr::not_found(format!(
                "no ritual `{name}` in the grimoire (saved rituals){suffix}"
            ))
        }
    }

    pub(super) fn no_ritual_err(&self, name: &str, suffix: &str) -> RpcErr {
        let db = self.db.lock().unwrap();
        Self::no_ritual_err_in(&db, name, suffix)
    }

    pub(super) fn missing_ritual_or_version(
        &self,
        name: &str,
        version: Option<u32>,
        suggest: bool,
    ) -> RpcErr {
        let db = self.db.lock().unwrap();
        if let Some(v) = version {
            let exists = matches!(
                db.query_row("SELECT 1 FROM rituals WHERE name=?1 LIMIT 1", params![name], |_| Ok(()))
                    .optional(),
                Ok(Some(()))
            );
            if exists {
                return RpcErr::not_found(format!("ritual `{name}` has no version {v}"));
            }
        }
        if suggest {
            Self::no_ritual_err_in(&db, name, "")
        } else {
            RpcErr::not_found(format!(
                "no ritual `{name}` in the grimoire (saved rituals); run `summonr grimoire` to list them"
            ))
        }
    }

    pub(super) fn no_summon_err_for(
        &self,
        raw: &str,
        viewer: Option<(&principal::PrincipalId, bool)>,
    ) -> RpcErr {
        let ids: Vec<String> = match viewer {
            None => {
                let db = self.db.lock().unwrap();
                db.prepare("SELECT id FROM summons ORDER BY started DESC LIMIT 200")
                    .and_then(|mut st| {
                        let rows = st.query_map([], |r| r.get::<_, String>(0))?;
                        rows.collect::<Result<Vec<_>, _>>()
                    })
                    .unwrap_or_default()
            }
            Some((who, petition)) => {
                let vis = self.sql_visibility(who, petition);
                let (vis_clause, vis_params) = vis.summon_sql_clause("", 1);
                let sql_q = format!(
                    "SELECT id FROM summons WHERE ({vis_clause}) ORDER BY started DESC LIMIT 200"
                );
                let bind: Vec<rusqlite::types::Value> = vis_params
                    .into_iter()
                    .map(rusqlite::types::Value::Text)
                    .collect();
                let db = self.db.lock().unwrap();
                db.prepare(&sql_q)
                    .and_then(|mut st| {
                        let rows = st.query_map(rusqlite::params_from_iter(bind), |r| {
                            r.get::<_, String>(0)
                        })?;
                        rows.collect::<Result<Vec<_>, _>>()
                    })
                    .unwrap_or_default()
            }
        };
        if let Some(near) = crate::util::did_you_mean(raw, ids.iter().map(String::as_str)) {
            return RpcErr::not_found(format!("no summon `{raw}`; did you mean `{near}`?"));
        }
        RpcErr::not_found(format!(
            "no summon `{raw}`; run `summonr circle` for active summons or `summonr graveyard` for ended ones"
        ))
    }

    pub(super) fn no_summon_err(&self, raw: &str, owner: Option<&str>) -> RpcErr {
        let who = match owner {
            None => principal::current_principal(),
            Some(c) => match principal::PrincipalId::parse(&Core::normalize_actor_id(c)) {
                Some(p) => Some(p),
                None => {
                    return RpcErr::not_found(format!(
                        "no summon `{raw}`; run `summonr circle` for active summons or `summonr graveyard` for ended ones"
                    ));
                }
            },
        };
        self.no_summon_err_for(raw, who.as_ref().map(|p| (p, false)))
    }

    /// Resolve a full summon ID or unique prefix (at least 8 hex characters, with
    /// or without `s-`). When `viewer` is `Some((who, petition))`, only runs
    /// visible to `who` (via `Core::authorize(who, &Act::See { .. })`) are
    /// considered so hidden runs are indistinguishable from missing runs.
    pub(super) fn resolve_summon_id_for(
        &self,
        raw: &str,
        viewer: Option<(&principal::PrincipalId, bool)>,
    ) -> Result<String, RpcErr> {
        let not_found = || self.no_summon_err_for(raw, viewer);
        let visible = |id: &str| match viewer {
            None => true,
            Some((who, petition)) => self.summon_visible_to(who, id, petition),
        };
        let exact: Option<String> = {
            let db = self.db.lock().unwrap();
            db.query_row("SELECT id FROM summons WHERE id=?1", params![raw], |r| {
                r.get(0)
            })
            .optional()
            .map_err(storage_error)?
        };
        if let Some(id) = exact {
            return if visible(&id) {
                Ok(id)
            } else {
                Err(not_found())
            };
        }
        let hex = raw.strip_prefix("s-").unwrap_or(raw);
        if !(8..=32).contains(&hex.len()) || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(not_found());
        }
        let prefix = format!("s-{}", hex.to_ascii_lowercase());
        let upper = format!("{prefix}\x7f");
        let candidates: Vec<String> = {
            let db = self.db.lock().unwrap();
            let mut st = db
                .prepare("SELECT id FROM summons WHERE id >= ?1 AND id < ?2 ORDER BY id")
                .map_err(storage_error)?;
            let rows = st
                .query_map(params![prefix, upper], |r| r.get::<_, String>(0))
                .map_err(storage_error)?;
            rows.collect::<Result<Vec<_>, _>>().map_err(storage_error)?
        };
        let matches: Vec<String> = candidates.into_iter().filter(|id| visible(id)).collect();
        match matches.len() {
            0 => Err(not_found()),
            1 => Ok(matches.into_iter().next().unwrap()),
            _ => Err(RpcErr::invalid(format!(
                "ambiguous summon prefix `{raw}`; matches: {}",
                matches.join(", ")
            ))
            .with(json!({"candidates": matches}))),
        }
    }

    pub(super) fn resolve_summon_id(
        &self,
        raw: &str,
        owner: Option<&str>,
    ) -> Result<String, RpcErr> {
        let who = match owner {
            None => None,
            Some(c) => Some(
                principal::PrincipalId::parse(&Core::normalize_actor_id(c))
                    .ok_or_else(|| RpcErr::not_found(format!("no summon `{raw}`")))?,
            ),
        };
        self.resolve_summon_id_for(raw, who.as_ref().map(|p| (p, false)))
    }

    pub(super) fn resolve_summon_id_visible(
        &self,
        raw: &str,
        who: &principal::PrincipalId,
    ) -> Result<String, RpcErr> {
        self.resolve_summon_id_for(raw, Some((who, false)))
    }

    /// Resolve a summon filter value: returns the unique visible ID if matched,
    /// refuses if ambiguous among visible runs, and returns an unmatchable
    /// sentinel if no visible summon matches (so list filters return `[]`
    /// without leaking hidden runs).
    pub(super) fn resolve_summon_filter_visible(
        &self,
        raw: &str,
        who: &principal::PrincipalId,
        petition: bool,
    ) -> Result<String, RpcErr> {
        match self.resolve_summon_id_for(raw, Some((who, petition))) {
            Ok(id) => Ok(id),
            Err(e) if e.code == "not_found" => {
                let see_all = if petition {
                    self.can_see_all_petitions(who)
                } else {
                    self.can_see_all(who)
                };
                if see_all {
                    Ok(raw.to_string())
                } else {
                    Ok(format!("{raw}\u{0}missing"))
                }
            }
            Err(e) => Err(e),
        }
    }

    pub(super) fn summon(&self, id: &str) -> Result<Value, RpcErr> {
        let mut value = self
            .summons("id = ?1", id, 1, true)?
            .into_iter()
            .next()
            .ok_or_else(|| self.no_summon_err(id, None))?;
        let root = self.root_of(id)?;
        value["cancellation_requested"] = json!(
            value["status"] != "ended"
                && self
                    .active
                    .lock()
                    .unwrap()
                    .get(&root)
                    .is_some_and(|flag| flag.load(Ordering::SeqCst))
        );
        let db = self.db.lock().unwrap();
        let mut query = db.prepare(TREE_EFFECTS_SQL)?;
        let rows = query.query_map(params![id], |r| {
            let kind: String = r.get(0)?;
            let raw: String = r.get(1)?;
            Ok(json!({"kind":kind,"data":parse_json(Some(raw))?}))
        })?;
        // Pure steps change nothing outside the run; their records stay in
        // the event log (`logs`) but would swamp a big run's record.
        value["effects"] = Value::Array(rows.collect::<Result<Vec<_>, _>>()?);
        let mut query = db.prepare(TREE_PETITIONS_SQL)?;
        let rows = query.query_map(params![id], |r| {
            Ok(json!({"id":r.get::<_,String>(0)?,"status":r.get::<_,String>(1)?,"operation":r.get::<_,String>(2)?}))
        })?;
        let petitions = rows.collect::<Result<Vec<_>, _>>()?;
        // So an outcome of `held` hides nothing: whether the run abstained
        // as well, and which petitions still wait.
        let held: Vec<Value> = petitions.iter().filter(|p| p["status"] == "pending").map(|p| p["id"].clone()).collect();
        value["held"] = Value::Array(held);
        let abstained_under_held: bool = db
            .query_row(
                "SELECT COUNT(*) FROM events WHERE summon=?1 AND kind='outcome.held' AND json_extract(data, '$.under')='abstained'",
                params![id],
                |r| r.get::<_, i64>(0),
            )
            .map(|n| n > 0)
            .unwrap_or(false);
        value["abstained"] = json!(value["outcome"] == "abstained" || abstained_under_held);
        value["petitions"] = Value::Array(petitions);
        let mut warnings = Self::admission_warnings_from(&db, id);
        if let Some(list) = warnings.as_array_mut() {
            list.extend(Self::failed_item_warnings(&db, id)?);
            list.extend(Self::replay_unused_warnings(&db, id)?);
        }
        if warnings.as_array().is_some_and(|a| !a.is_empty()) {
            value["warnings"] = warnings;
        }
        let fences = Self::fences_for_conn(&db, id)?;
        if !fences.is_empty() {
            value["fences"] = Value::Array(fences);
        }
        let mut q = db.prepare(
            "SELECT json_extract(data, '$.status'), COUNT(*) FROM events WHERE summon = ?1 AND kind = 'item' GROUP BY 1",
        )?;
        let item_rows: Vec<(Option<String>, u64)> = q
            .query_map(params![id], |r| Ok((r.get(0)?, r.get(1)?)))?
            .filter_map(Result::ok)
            .collect();
        if !item_rows.is_empty() {
            let mut returned = 0u64;
            let mut abstained = 0u64;
            let mut failed = 0u64;
            for (st, cnt) in item_rows {
                match st.as_deref() {
                    Some("returned") => returned += cnt,
                    Some("abstained") => abstained += cnt,
                    Some(_) => failed += cnt,
                    None => {}
                }
            }
            value["items"] = json!({
                "returned": returned,
                "abstained": abstained,
                "failed": failed,
            });
        }
        Ok(value)
    }

    /// One warning per `each` in the run (children included) that kept
    /// going past failed items, with the first failure. Without it, a loop
    /// with `on_failure: continue` can fail most of its items unseen.
    pub(super) fn failed_item_warnings(db: &rusqlite::Connection, id: &str) -> Result<Vec<Value>, RpcErr> {
        let mut q = db.prepare(TREE_EACH_FAILED_SQL)?;
        let rows = q.query_map(params![id], |r| {
            let (summon, ritual, text): (String, String, String) = (r.get(0)?, r.get(1)?, r.get(2)?);
            Ok(if summon == id {
                json!(format!("each {text}"))
            } else {
                json!(format!("each {text} (in {ritual} {summon})"))
            })
        })?;
        let mut all = rows.collect::<Result<Vec<_>, _>>()?;
        // A lenient loop nested in another can fail once per outer item.
        const SHOWN: usize = 10;
        if all.len() > SHOWN {
            let more = all.len() - SHOWN;
            all.truncate(SHOWN);
            all.push(json!(format!("and {more} more loops with failed items (events of kind each.failed)")));
        }
        Ok(all)
    }

    pub(super) fn replay_unused_warnings(db: &rusqlite::Connection, id: &str) -> Result<Vec<Value>, RpcErr> {
        let mut q = db.prepare("SELECT text FROM events WHERE summon=?1 AND kind='replay.unused' ORDER BY seq")?;
        let rows = q.query_map(params![id], |r| r.get::<_, String>(0))?;
        Ok(rows.map(|r| r.map(|t| json!(t))).collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub(super) fn admission_warnings(&self, id: &str) -> Value {
        let db = self.db.lock().unwrap();
        Self::admission_warnings_from(&db, id)
    }

    pub(super) fn admission_warnings_from(db: &rusqlite::Connection, id: &str) -> Value {
        db.query_row(
            "SELECT data FROM events WHERE summon=?1 AND kind='summon.start' LIMIT 1",
            params![id],
            |r| r.get::<_, String>(0),
        )
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|d| d.get("warnings").cloned())
        .filter(serde_json::Value::is_array)
        .unwrap_or_else(|| json!([]))
    }


    pub(crate) fn save_checkpoint(&self, summon: &str, path: &str, data: &Value) {
        self.save_checkpoint_with(summon, path, data, true);
    }

    /// A non-durable checkpoint covers only recomputable work; losing it
    /// means that work is redone on revive.
    pub(crate) fn save_checkpoint_with(&self, summon: &str, path: &str, data: &Value, durable: bool) {
        let db = self.db.lock().unwrap();
        self.persisted(relaxed(&db, durable, |db| {
            db.execute(
                "INSERT OR REPLACE INTO checkpoints (summon, path, data) VALUES (?1, ?2, ?3)",
                params![summon, path, data.to_string()],
            )
        }));
    }

    pub(crate) fn load_checkpoints(&self, summon: &str) -> Result<BTreeMap<String, Value>, RpcErr> {
        let db = self.db.lock().unwrap();
        let mut q = db
            .prepare("SELECT path, data FROM checkpoints WHERE summon=?1")
            .map_err(storage_error)?;
        let rows = q
            .query_map(params![summon], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })
            .map_err(storage_error)?;
        let mut out = BTreeMap::new();
        for row in rows {
            let (path, raw) = row.map_err(storage_error)?;
            let val: Value = serde_json::from_str(&raw)
                .map_err(|e| RpcErr::storage(format!("corrupt checkpoint `{path}`: {e}")))?;
            out.insert(path, val);
        }
        Ok(out)
    }

    pub(super) fn copy_checkpoints(&self, from: &str, to: &str) -> Result<(), RpcErr> {
        self.db
            .lock()
            .unwrap()
            .execute(
                "INSERT OR REPLACE INTO checkpoints (summon, path, data) SELECT ?2, path, data FROM checkpoints WHERE summon=?1",
                params![from, to],
            )
            .map_err(storage_error)?;
        Ok(())
    }

    pub(crate) fn compute_fence_key(summon: &str, step: &str, op: &str, args_hash: &str) -> String {
        sha256_hex(format!("{summon}:{step}:{op}:{args_hash}").as_bytes())
    }

    pub(crate) fn fence_acquire(
        &self,
        summon: &str,
        step: &str,
        op: &str,
        effect: &str,
        args: &Value,
    ) -> Result<FenceAcquire, RpcErr> {
        let args_hash = crate::util::canonical_sha256(args);
        let fence_key = Self::compute_fence_key(summon, step, op, &args_hash);
        let db = self.db.lock().unwrap();
        struct FenceStateRow {
            state: String,
            output: Option<String>,
            evidence: Option<String>,
            error: Option<String>,
        }
        let existing: Option<FenceStateRow> = db
            .query_row(
                "SELECT state, output, evidence, error FROM effect_fence WHERE fence_key=?1",
                params![fence_key],
                |r| {
                    Ok(FenceStateRow {
                        state: r.get(0)?,
                        output: r.get(1)?,
                        evidence: r.get(2)?,
                        error: r.get(3)?,
                    })
                },
            )
            .optional()
            .map_err(storage_error)?;
        match existing {
            None => {
                db.execute(
                    "INSERT INTO effect_fence (fence_key, summon, step, operation, effect, args_hash, state, updated) VALUES (?1,?2,?3,?4,?5,?6,'dispatched',?7)",
                    params![fence_key, summon, step, op, effect, args_hash, now_ms()],
                )
                .map_err(storage_error)?;
                Ok(FenceAcquire::Proceed { fence_key })
            }
            Some(FenceStateRow { state, output: out_s, evidence: ev_s, error: err }) => match state.as_str() {
                "applied" => {
                    let output: Value = out_s
                        .as_deref()
                        .map(serde_json::from_str)
                        .transpose()
                        .map_err(|e| RpcErr::storage(format!("corrupt fenced output: {e}")))?
                        .unwrap_or(Value::Null);
                    let evidence: crate::records::Evidence = ev_s
                        .as_deref()
                        .map(serde_json::from_str)
                        .transpose()
                        .map_err(|e| RpcErr::storage(format!("corrupt fenced evidence: {e}")))?
                        .ok_or_else(|| RpcErr::storage("missing fenced evidence"))?;
                    Ok(FenceAcquire::Cached { output, evidence })
                }
                "dispatched" | "failed" if effect == "idempotent write" => {
                    db.execute(
                        "UPDATE effect_fence SET state='dispatched', error=NULL, updated=?2 WHERE fence_key=?1",
                        params![fence_key, now_ms()],
                    )
                    .map_err(storage_error)?;
                    Ok(FenceAcquire::Proceed { fence_key })
                }
                "dispatched" => Ok(FenceAcquire::Blocked {
                    reason: format!(
                        "step `{step}` ({op}) is fenced: a previous non-idempotent write was dispatched and its outcome is unknown; reconcile externally or recast"
                    ),
                }),
                "failed" => Ok(FenceAcquire::Blocked {
                    reason: format!(
                        "step `{step}` ({op}) is fenced after a failed non-idempotent write ({}); reconcile externally or recast",
                        err.unwrap_or_else(|| "unknown error".into())
                    ),
                }),
                other => Err(RpcErr::storage(format!("unknown effect_fence state `{other}`"))),
            },
        }
    }

    pub(crate) fn fence_complete(
        &self,
        fence_key: &str,
        output: &Value,
        evidence: &crate::records::Evidence,
    ) {
        let out_s = serde_json::to_string(output).unwrap_or_else(|_| "null".into());
        let ev_s = serde_json::to_string(evidence).unwrap_or_else(|_| "null".into());
        let saved = self.db.lock().unwrap().execute(
            "UPDATE effect_fence SET state='applied', output=?2, evidence=?3, error=NULL, updated=?4 WHERE fence_key=?1",
            params![fence_key, out_s, ev_s, now_ms()],
        );
        self.persisted(saved);
    }

    pub(crate) fn fence_fail(&self, fence_key: &str, err: &str) {
        let saved = self.db.lock().unwrap().execute(
            "UPDATE effect_fence SET state='failed', error=?2, updated=?3 WHERE fence_key=?1",
            params![fence_key, err, now_ms()],
        );
        self.persisted(saved);
    }

    pub(crate) fn fence_clear(&self, fence_key: &str) {
        let saved = self.db.lock().unwrap().execute(
            "DELETE FROM effect_fence WHERE fence_key=?1 AND state='dispatched'",
            params![fence_key],
        );
        self.persisted(saved);
    }

    pub(super) fn copy_fences(
        &self,
        from: &str,
        to: &str,
        keep_steps: Option<&std::collections::HashSet<String>>,
    ) -> Result<(), RpcErr> {
        let db = self.db.lock().unwrap();
        let mut q = db
            .prepare("SELECT step, operation, effect, args_hash, state, output, evidence, error, updated FROM effect_fence WHERE summon=?1")
            .map_err(storage_error)?;
        let rows = q
            .query_map(params![from], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, Option<String>>(5)?,
                    r.get::<_, Option<String>>(6)?,
                    r.get::<_, Option<String>>(7)?,
                    r.get::<_, i64>(8)?,
                ))
            })
            .map_err(storage_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(storage_error)?;
        drop(q);
        for (step, op, effect, args_hash, state, output, evidence, error, updated) in rows {
            if let Some(keep) = keep_steps {
                let top = step.split(['>', '[', '/']).next().unwrap_or(&step);
                if !keep.contains(top) {
                    continue;
                }
            }
            let new_key = Self::compute_fence_key(to, &step, &op, &args_hash);
            db.execute(
                "INSERT OR REPLACE INTO effect_fence (fence_key, summon, step, operation, effect, args_hash, state, output, evidence, error, updated) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",
                params![new_key, to, step, op, effect, args_hash, state, output, evidence, error, updated],
            )
            .map_err(storage_error)?;
        }
        Ok(())
    }

    pub(super) fn fence_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
        Ok(json!({
            "fence_key": r.get::<_, String>(0)?,
            "summon": r.get::<_, String>(1)?,
            "step": r.get::<_, String>(2)?,
            "operation": r.get::<_, String>(3)?,
            "effect": r.get::<_, String>(4)?,
            "state": r.get::<_, String>(5)?,
            "error": r.get::<_, Option<String>>(6)?,
            "updated": r.get::<_, i64>(7)?,
        }))
    }

    pub(super) fn fences_for_conn(db: &rusqlite::Connection, summon: &str) -> Result<Vec<Value>, RpcErr> {
        let mut q = db
            .prepare("SELECT fence_key, summon, step, operation, effect, state, error, updated FROM effect_fence WHERE summon=?1 ORDER BY updated, fence_key")
            .map_err(storage_error)?;
        let rows = q
            .query_map(params![summon], Self::fence_row)
            .map_err(storage_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(storage_error)?;
        Ok(rows)
    }

    pub(super) fn fence_list(&self, p: Value) -> Result<Value, RpcErr> {
        let who = principal::require_principal()?;
        let mut req: requests::FenceList = decode(p)?;
        if let Some(raw) = req.summon.as_deref() {
            req.summon = Some(self.resolve_summon_filter_visible(raw, &who, false)?);
        }
        let sql_vis = self.sql_visibility(&who, false);
        let db = self.db.lock().unwrap();
        let rows = if req.pending {
            let (vis_clause, vis_params) = sql_vis.summon_sql_clause("s.", 2);
            let sql = format!(
                "SELECT f.fence_key, f.summon, f.step, f.operation, f.effect, f.state, f.error, f.updated
                 FROM effect_fence f
                 LEFT JOIN summons s ON s.id = f.summon
                 WHERE (?1 IS NULL OR f.summon=?1)
                 AND f.state IN ('failed', 'dispatched')
                 AND NOT EXISTS (SELECT 1 FROM summons s2 WHERE s2.id=f.summon AND s2.status!='ended')
                 AND {vis_clause}
                 ORDER BY f.updated DESC, f.fence_key"
            );
            let mut query = db.prepare(&sql).map_err(storage_error)?;
            let mut all_params: Vec<&dyn rusqlite::ToSql> = Vec::with_capacity(1 + vis_params.len());
            all_params.push(&req.summon);
            for p in &vis_params {
                all_params.push(p);
            }
            let mapped = query
                .query_map(rusqlite::params_from_iter(all_params), Self::fence_row)
                .map_err(storage_error)?;
            mapped.collect::<Result<Vec<_>, _>>().map_err(storage_error)?
        } else if let Some(summon) = req.summon {
            // `summon` was already visibility-checked by `resolve_summon_filter_visible`.
            Self::fences_for_conn(&db, &summon)?
        } else {
            match &sql_vis {
                principal::SqlVisibility::All => {
                    let mut q = db
                        .prepare("SELECT fence_key, summon, step, operation, effect, state, error, updated FROM effect_fence ORDER BY updated DESC LIMIT 200")
                        .map_err(storage_error)?;
                    let mapped = q.query_map([], Self::fence_row).map_err(storage_error)?;
                    mapped.collect::<Result<Vec<_>, _>>().map_err(storage_error)?
                }
                // Familiar without summon filter: preserve exact old semantics
                // (the familiar's own fences among the newest 200 overall,
                // judging by the summon's root via `summon_sql_clause_with_id`).
                principal::SqlVisibility::Principals {
                    familiar_name: Some(_),
                    ..
                } => {
                    let (vis_clause, vis_params) = sql_vis.summon_sql_clause_with_id("", "s_id", 1);
                    let sql = format!(
                        "SELECT fence_key, summon, step, operation, effect, state, error, updated
                         FROM (
                             SELECT f.fence_key, f.summon, f.step, f.operation, f.effect, f.state, f.error, f.updated,
                                    s.id AS s_id, s.principal_id, s.on_behalf, s.familiar
                             FROM effect_fence f
                             LEFT JOIN summons s ON s.id = f.summon
                             ORDER BY f.updated DESC
                             LIMIT 200
                         )
                         WHERE {vis_clause}"
                    );
                    let mut q = db.prepare(&sql).map_err(storage_error)?;
                    let mapped = q
                        .query_map(rusqlite::params_from_iter(vis_params.iter()), Self::fence_row)
                        .map_err(storage_error)?;
                    mapped.collect::<Result<Vec<_>, _>>().map_err(storage_error)?
                }
                principal::SqlVisibility::Principals {
                    familiar_name: None,
                    ..
                }
                | principal::SqlVisibility::None => {
                    let (vis_clause, vis_params) = sql_vis.summon_sql_clause("s.", 1);
                    let sql = format!(
                        "SELECT f.fence_key, f.summon, f.step, f.operation, f.effect, f.state, f.error, f.updated
                         FROM effect_fence f
                         LEFT JOIN summons s ON s.id = f.summon
                         WHERE {vis_clause}
                         ORDER BY f.updated DESC
                         LIMIT 200"
                    );
                    let mut q = db.prepare(&sql).map_err(storage_error)?;
                    let mapped = q
                        .query_map(rusqlite::params_from_iter(vis_params.iter()), Self::fence_row)
                        .map_err(storage_error)?;
                    mapped.collect::<Result<Vec<_>, _>>().map_err(storage_error)?
                }
            }
        };
        Ok(Value::Array(rows))
    }

    pub(super) fn fence_resolve(&self, p: Value) -> Result<Value, RpcErr> {
        let req: requests::FenceResolve = decode(p)?;
        let db = self.db.lock().unwrap();
        let existing: Option<(String, String, String)> = db
            .query_row(
                "SELECT summon, operation, state FROM effect_fence WHERE fence_key=?1",
                params![req.fence_key],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
            .map_err(storage_error)?;
        let (summon, operation, prev_state) = existing
            .ok_or_else(|| RpcErr::not_found(format!("no effect fence `{}`", req.fence_key)))?;
        if req.action == "clear" {
            db.execute(
                "DELETE FROM effect_fence WHERE fence_key=?1",
                params![req.fence_key],
            )
            .map_err(storage_error)?;
            return Ok(json!({
                "fence_key": req.fence_key,
                "summon": summon,
                "operation": operation,
                "previous_state": prev_state,
                "state": "cleared",
            }));
        }
        let ev = crate::records::Evidence::Reported {
            observed: json!({"reconciled_by": "operator"}),
        };
        let ev_s = serde_json::to_string(&ev).unwrap();
        let out_s = json!({"reconciled": true}).to_string();
        db.execute(
            "UPDATE effect_fence SET state='applied', output=COALESCE(output, ?2), evidence=COALESCE(evidence, ?3), error=NULL, updated=?4 WHERE fence_key=?1",
            params![req.fence_key, out_s, ev_s, now_ms()],
        )
        .map_err(storage_error)?;
        Ok(json!({
            "fence_key": req.fence_key,
            "summon": summon,
            "operation": operation,
            "previous_state": prev_state,
            "state": "applied",
        }))
    }

}
