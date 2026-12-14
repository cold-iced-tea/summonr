//! Core startup: opening the state database, supervisor and storage health, admission and host-file reads.

use super::*;

impl Core {
    pub fn open(paths: Paths) -> Result<Arc<Core>, String> {
        Self::open_inner(paths, false)
    }

    pub fn open_mcp(paths: Paths) -> Result<Arc<Core>, String> {
        Self::open_inner(paths, true)
    }

    pub fn public_key(&self) -> crate::keys::PublicKey {
        self.key.public()
    }

    #[doc(hidden)]
    pub fn clear_supervisor(&self) {
        *self.supervisor.lock().unwrap() = None;
    }

    #[doc(hidden)]
    pub fn set_supervisor(&self, kind: &str, unit: &str, user_unit: bool) {
        *self.supervisor.lock().unwrap() = Some(Supervisor {
            kind: kind.into(),
            unit: unit.into(),
            user_unit,
        });
    }

    pub(crate) fn note_storage_error(&self, msg: String) {
        let mut fault = self.storage_error.lock().unwrap();
        if fault.is_none() {
            *fault = Some(msg);
        }
    }

    pub(super) fn compute_saved_ritual_warning(db: &Connection, cfg: &Config) -> Option<String> {
        match Store::check_saved_rituals(db, cfg) {
            Ok((_, invalid)) if invalid.is_empty() => None,
            Ok((_, invalid)) => Some(format!(
                "{} saved rituals no longer validate; run `summonr inscribe --check-all`",
                invalid.len(),
            )),
            Err(error) => Some(format!("cannot check saved rituals: {}", error.message)),
        }
    }

    pub(crate) fn refresh_saved_ritual_warning_in(&self, db: &Connection) {
        let warning = Self::compute_saved_ritual_warning(db, &self.cfg);
        *self.saved_ritual_warning.lock().unwrap() = warning;
    }

    pub(super) fn persisted(&self, result: rusqlite::Result<usize>) {
        if let Err(e) = result {
            let mut fault = self.storage_error.lock().unwrap();
            if fault.is_none() {
                *fault = Some(format!(
                    "durable storage failed: {e}; restart after repairing storage"
                ));
            }
        }
    }

    pub fn storage_health(&self) -> Result<(), RpcErr> {
        match self.storage_error.lock().unwrap().as_ref() {
            Some(e) => Err(RpcErr::storage(e.clone())),
            None => Ok(()),
        }
    }

    // ------------------------------------------------------------- methods

    /// Refuse new work at the active run limit. Callers hold `admission`.
    pub(super) fn admit(&self) -> Result<(), RpcErr> {
        if self.active.lock().unwrap().len() >= self.cfg.max_active_runs.unwrap_or(16) {
            return Err(RpcErr::new(
                "busy",
                5,
                "active run limit reached; wait for existing work",
            ));
        }
        Ok(())
    }

    /// Resolve the original summon's canonical principal for `revive` / `recast`.
    /// Preserves `on_behalf` when present (so job creators, rite starters, and
    /// multi-hop revives keep the originating principal), then `principal_id`,
    /// falling back to `familiar` only when both are `NULL` and `familiar` is
    /// non-empty. Refuses when missing or unparseable (never defaults to `Owner`).
    pub(super) fn resolve_original_principal(
        old_id: &str,
        old_on_behalf: Option<&str>,
        old_principal_id: Option<&str>,
        familiar: Option<&str>,
    ) -> Result<principal::PrincipalId, RpcErr> {
        if let Some(raw) = old_on_behalf.or(old_principal_id) {
            return principal::PrincipalId::parse(raw).ok_or_else(|| {
                RpcErr::new(
                    "not_authorized",
                    4,
                    format!("summon `{old_id}` has unparseable principal `{raw}`"),
                )
            });
        }
        match familiar.filter(|f| !f.is_empty()) {
            Some(raw) => principal::PrincipalId::parse(&Self::normalize_actor_id(raw)).ok_or_else(
                || {
                    RpcErr::new(
                        "not_authorized",
                        4,
                        format!("summon `{old_id}` has unparseable caller `{raw}`"),
                    )
                },
            ),
            None => Err(RpcErr::new(
                "not_authorized",
                4,
                format!("summon `{old_id}` has no recorded principal"),
            )),
        }
    }

}

