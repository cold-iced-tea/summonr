//! SQLite ownership and checked read boundaries. Transactions stay explicit.

#[cfg(test)]
pub(crate) mod test_support {
    pub(crate) use summonr_test_support::TempDir;
}

use crate::{
    ritual::{self, Grant},
    rpc::RpcErr,
};
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde::{de::DeserializeOwned, Serialize};
use serde_json::{json, Value};
use std::ops::{Deref, DerefMut};
use std::sync::{LockResult, Mutex, MutexGuard, PoisonError};

pub struct Store {
    connection: Mutex<Connection>,
}

/// The core cannot safely keep serving after a panic interrupts a critical
/// section. Stop before handing the connection to another request. SQLite
/// recovers committed transactions on the next start; Core::open reconciles
/// in-flight work.
pub(crate) struct DbGuard<'a>(MutexGuard<'a, Connection>);

impl Deref for DbGuard<'_> {
    type Target = Connection;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl DerefMut for DbGuard<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl Drop for DbGuard<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!("core stopped after a panic while holding the database lock");
            std::process::exit(70);
        }
    }
}

pub(crate) struct Proposal {
    pub id: String,
    pub name: String,
    pub hash: String,
    pub status: String,
    pub revises_version: Option<u32>,
    pub revises_hash: Option<String>,
    pub kind: Option<String>,
    pub proof_summary: Option<Value>,
}

impl Proposal {
    fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            name: row.get(1)?,
            hash: row.get(2)?,
            status: row.get(3)?,
            revises_version: None,
            revises_hash: None,
            kind: None,
            proof_summary: None,
        })
    }

    fn from_replay_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        let mut p = Self::from_row(row)?;
        p.revises_version = row.get(4)?;
        p.revises_hash = row.get(5)?;
        let review = json_value(row.get::<_, Option<String>>(6)?)?;
        p.kind = review["revision_diff"]["kind"]
            .as_str()
            .map(str::to_string);
        // The submitter is answered again with what it was first told,
        // not with what the owner's review has since added.
        // A proposal stored before that was recorded is answered
        // without a proof: its stored one may cover runs the submitter
        // could not see.
        if let Some(summary) = review.get("proposer_proof_summary").filter(|v| !v.is_null()) {
            p.proof_summary = Some(summary.clone());
        }
        Ok(p)
    }

    pub fn summary(&self) -> Value {
        let mut out = json!({"id": self.id, "name": self.name, "hash": self.hash, "status": self.status});
        if let (Some(v), Some(h)) = (self.revises_version, self.revises_hash.as_deref()) {
            out["revises"] = json!({"version": v, "hash": h});
        }
        if let Some(kind) = &self.kind {
            out["kind"] = json!(kind);
        }
        if let Some(ps) = &self.proof_summary {
            out["proof_summary"] = ps.clone();
        }
        out
    }

    fn owner_summary(row: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
        let mut p = Self::from_row(row)?;
        let submitter: String = row.get(4)?;
        let created: i64 = row.get(5)?;
        p.revises_version = row.get(6)?;
        p.revises_hash = row.get(7)?;
        let mut proposal = p.summary();
        proposal["submitter"] = json!(submitter);
        proposal["created"] = json!(created);
        Ok(proposal)
    }
}
pub fn error(e: rusqlite::Error) -> RpcErr {
    RpcErr::storage(e.to_string())
}

pub fn check_saved_rituals(paths: &crate::util::Paths) -> Result<Value, RpcErr> {
    let db_path = paths.db();
    if !db_path
        .try_exists()
        .map_err(|e| RpcErr::invalid(format!("cannot locate saved rituals: {e}")))?
    {
        return Ok(json!({"checked": 0, "invalid": []}));
    }
    let cfg = crate::util::load_config(paths).map_err(|e| RpcErr::new("invalid_config", 2, e))?;
    let mut db = crate::core::upgrade::open_state_db_with_flags(
        &db_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .map_err(RpcErr::storage)?;
    let tx = db.transaction().map_err(error)?;
    let (checked, invalid) = Store::check_saved_rituals(&tx, &cfg)?;
    Ok(json!({"checked": checked, "invalid": invalid}))
}
pub fn json_value(raw: Option<String>) -> rusqlite::Result<Value> {
    match raw {
        None => Ok(Value::Null),
        Some(s) => serde_json::from_str(&s).map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
        }),
    }
}
fn decode<T: DeserializeOwned>(raw: &str) -> Result<T, RpcErr> {
    serde_json::from_str(raw)
        .map_err(|e| RpcErr::storage(format!("invalid stored record: {e}")))
}
#[derive(Serialize)]
pub(crate) struct StandingGrant {
    pub ritual: String,
    #[serde(flatten)]
    pub grant: Grant,
    hash: Option<String>,
    suspended: bool,
    familiars: Vec<String>,
}

impl Store {
    pub fn new(connection: Connection) -> Self {
        Self {
            connection: Mutex::new(connection),
        }
    }

    pub fn open_readonly(db_path: &std::path::Path) -> Result<Self, String> {
        crate::core::upgrade::open_state_db_with_flags(
            db_path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .map(Self::new)
    }

    pub fn resolve_saved_ritual(
        &self,
        name: &str,
        version: Option<u32>,
    ) -> Result<Option<ritual::Resolved>, RpcErr> {
        let db = self
            .lock()
            .map_err(|_| RpcErr::storage("database lock poisoned"))?;
        Self::ritual_in(&db, name, version)
    }
    /// Explicit transactions and migrations may borrow the connection; ordinary reads use named methods.
    pub(crate) fn lock(&self) -> LockResult<DbGuard<'_>> {
        self.connection.lock().map(DbGuard).map_err(|e| PoisonError::new(DbGuard(e.into_inner())))
    }

    /// Run `f` inside a SQLite transaction, committing on `Ok`.
    /// Locks via `self.lock()` so `DbGuard`'s panic-exit-70 invariant is preserved.
    pub(crate) fn tx<T>(
        &self,
        f: impl FnOnce(&Transaction<'_>) -> Result<T, RpcErr>,
    ) -> Result<T, RpcErr> {
        let mut db = self.lock().unwrap();
        let tx = db.transaction()?;
        let out = f(&tx)?;
        tx.commit()?;
        Ok(out)
    }

    /// Run `f` inside an IMMEDIATE SQLite transaction, committing on `Ok`.
    /// Locks via `self.lock()` so `DbGuard`'s panic-exit-70 invariant is preserved.
    pub(crate) fn tx_immediate<T>(
        &self,
        f: impl FnOnce(&Transaction<'_>) -> Result<T, RpcErr>,
    ) -> Result<T, RpcErr> {
        let mut db = self.lock().unwrap();
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let out = f(&tx)?;
        tx.commit()?;
        Ok(out)
    }
    pub fn ritual(
        &self,
        name: &str,
        version: Option<u32>,
    ) -> Result<Option<ritual::Resolved>, RpcErr> {
        Self::ritual_in(&self.lock().unwrap(), name, version)
    }

    pub(crate) fn ritual_in(
        db: &Connection,
        name: &str,
        version: Option<u32>,
    ) -> Result<Option<ritual::Resolved>, RpcErr> {
        let row: Option<(u32, String, String)> = match version {
            Some(v) => db.query_row(
                "SELECT version,hash,def FROM rituals WHERE name=?1 AND version=?2",
                params![name, v],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            ),
            None => db.query_row(
                "SELECT version,hash,def FROM rituals WHERE name=?1 ORDER BY version DESC LIMIT 1",
                [name],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            ),
        }
        .optional()
        .map_err(error)?;
        row.map(|(v, h, raw)| {
            let def = ritual::decode_stored(&raw).map_err(|e| {
                RpcErr::storage(format!("invalid stored ritual: {e}"))
            })?;
            Ok((v, h, def))
        }).transpose()
    }

    /// The next version number for `name`: one past every version it has
    /// ever had, saved or effaced, so a number never names two contents.
    pub(crate) fn next_ritual_version(db: &Connection, name: &str) -> Result<u32, RpcErr> {
        db.query_row(
            "SELECT COALESCE(MAX(v), 0) + 1 FROM (
               SELECT MAX(version) AS v FROM rituals WHERE name=?1
               UNION ALL SELECT MAX(version) FROM ritual_removals WHERE name=?1)",
            [name],
            |r| r.get(0),
        )
        .map_err(error)
    }

    pub(crate) fn check_saved_rituals(
        db: &Connection,
        cfg: &crate::util::Config,
    ) -> Result<(usize, Vec<Value>), RpcErr> {
        // The read-only CLI also supports databases that predate source tracking.
        let has_source: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('rituals') WHERE name='source_path')",
            [], |row| row.get(0),
        ).map_err(error)?;
        let source = if has_source { "source_path" } else { "NULL" };
        let mut query = db.prepare(&format!(
            "SELECT name, version, def, {source} FROM rituals ORDER BY name, version"
        )).map_err(error)?;
        let mut rows = query.query([]).map_err(error)?;
        let resolve_err: std::cell::RefCell<Option<RpcErr>> = std::cell::RefCell::new(None);
        let resolve = |name: &str, version| match Self::ritual_in(db, name, version) {
            Ok(found) => found,
            Err(e) => {
                let mut slot = resolve_err.borrow_mut();
                if slot.is_none() {
                    *slot = Some(e);
                }
                None
            }
        };
        let mut checked = 0;
        let mut invalid = Vec::new();
        while let Some(row) = rows.next().map_err(error)? {
            let name: String = row.get(0).map_err(error)?;
            let version: u32 = row.get(1).map_err(error)?;
            let raw: String = row.get(2).map_err(error)?;
            let source_path: Option<String> = row.get(3).map_err(error)?;
            checked += 1;
            let result = ritual::decode_stored(&raw)
                .map_err(|e| format!("invalid stored ritual: {e}"))
                .and_then(|def| {
                    ritual::validate_ritual(&def, &resolve, Some(cfg), cfg.max_depth())
                        .map_err(|errors| ritual::contract_message(&errors))
                });
            if let Some(err) = resolve_err.borrow_mut().take() {
                return Err(err);
            }
            if let Err(error) = result {
                invalid.push(json!({"ritual": name, "version": version, "source_path": source_path, "error": error}));
            }
        }
        Ok((checked, invalid))
    }

    pub(crate) fn proposal_replay(
        db: &Connection,
        caller: &str,
        source_hash: &str,
    ) -> Result<Option<Proposal>, RpcErr> {
        db.query_row(
            "SELECT id, name, hash, status, revises_version, revises_hash, review
             FROM ritual_proposals WHERE caller=?1 AND source_hash=?2",
            params![caller, source_hash],
            Proposal::from_replay_row,
        )
        .optional()
        .map_err(error)
    }

    pub(crate) fn proposal(&self, id: &str) -> Result<Value, RpcErr> {
        self.lock().unwrap().query_row(
            "SELECT id, name, hash, status, submitter, created, revises_version, revises_hash, source, review
             FROM ritual_proposals WHERE id=?1",
            [id],
            |row| {
                let mut proposal = Proposal::owner_summary(row)?;
                proposal["definition"] = json!(row.get::<_, String>(8)?);
                let review = json_value(Some(row.get(9)?))?;
                if let Some(kind) = review["revision_diff"]["kind"].as_str() {
                    proposal["kind"] = json!(kind);
                }
                proposal["review"] = review;
                Ok(proposal)
            },
        )
        .optional()
        .map_err(error)?
        .ok_or_else(|| RpcErr::not_found(format!("no ritual proposal `{id}`")))
    }

    pub(crate) fn proposal_list(&self, limit: i64) -> Result<Value, RpcErr> {
        let db = self.lock().unwrap();
        let mut query = db
            .prepare("SELECT id, name, hash, status, submitter, created, revises_version, revises_hash, review
                      FROM ritual_proposals WHERE status='pending' ORDER BY created DESC, id LIMIT ?1")
            .map_err(error)?;
        let rows = query
            .query_map([limit], |row| {
                let mut proposal = Proposal::owner_summary(row)?;
                let review = json_value(row.get::<_, Option<String>>(8)?)?;
                if let Some(kind) = review["revision_diff"]["kind"].as_str() {
                    proposal["kind"] = json!(kind);
                }
                Ok(proposal)
            })
            .map_err(error)?;
        rows.map(|row| row.map_err(error))
            .collect::<Result<Vec<_>, _>>()
            .map(Value::Array)
    }
    pub fn grants(&self, ritual: &str, hash: &str) -> Result<Vec<Grant>, RpcErr> {
        let db = self.lock().unwrap();
        let mut q = db
            .prepare("SELECT grant_json, ritual_hash FROM grants WHERE ritual=?1 ORDER BY created, grant_json")
            .map_err(error)?;
        let rows = q
            .query_map(params![ritual], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)))
            .map_err(error)?;
        let mut all: Vec<(Grant, Option<String>)> = Vec::new();
        for row in rows {
            let (raw, rhash) = row.map_err(error)?;
            all.push((decode(&raw)?, rhash));
        }
        // Fail closed across revisions/rollbacks: each scope at `hash` takes
        // the strictest floor it has at ANY hash of this ritual, and
        // `open_targets` is true only if true at every hash that has the scope.
        let mut out: Vec<Grant> = all
            .iter()
            .filter(|(_, rhash)| rhash.as_deref() == Some(hash))
            .map(|(g, _)| g.clone())
            .collect();
        for g in &mut out {
            for (other, _) in &all {
                if other.same_scope(g) {
                    g.hold = g.hold.max(other.hold);
                    g.open_targets = g.open_targets && other.open_targets;
                }
            }
        }
        Ok(out)
    }

    pub(crate) fn standing_grants(
        db: &Connection, ritual: Option<&str>,
    ) -> Result<Vec<StandingGrant>, RpcErr> {
        let now = crate::util::now_ms();
        let active_familiars: Vec<(String, crate::scope::Scope)> = {
            let mut q = db
                .prepare(
                    "SELECT id, scope_json FROM principals
                     WHERE kind='familiar' AND revoked IS NULL
                       AND (expires IS NULL OR expires > ?1)
                     ORDER BY id",
                )
                .map_err(error)?;
            let rows = q
                .query_map(params![now], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
                .map_err(error)?;
            let mut out = Vec::new();
            for row in rows {
                let (id, raw) = row.map_err(error)?;
                let name = id.strip_prefix("familiar:").ok_or_else(|| {
                    RpcErr::storage(format!("invalid familiar principal id `{id}`"))
                })?;
                let scope: crate::scope::Scope = decode(&raw)?;
                out.push((name.to_string(), scope));
            }
            out
        };
        let mut query = db.prepare(
            "SELECT g.ritual, g.grant_json, g.ritual_hash,
                    g.ritual_hash IS NULL OR g.ritual_hash IS NOT (SELECT hash FROM rituals WHERE name=g.ritual ORDER BY version DESC LIMIT 1)
             FROM grants g WHERE ?1 IS NULL OR g.ritual=?1
             ORDER BY g.ritual, g.grant_json, g.ritual_hash",
        ).map_err(error)?;
        let rows = query.query_map(params![ritual], |row| Ok((
            row.get(0)?, row.get::<_, String>(1)?, row.get(2)?, row.get(3)?,
        ))).map_err(error)?;
        rows.map(|row| {
            let (ritual, grant, hash, suspended): (String, String, Option<String>, bool) = row.map_err(error)?;
            let familiars: Vec<String> = active_familiars
                .iter()
                .filter(|(_, scope)| scope.allows_ritual(&ritual))
                .map(|(name, _)| name.clone())
                .collect();
            Ok(StandingGrant { ritual, grant: decode(&grant)?, hash, suspended, familiars })
        }).collect()
    }

    pub(crate) fn grant_bindings(
        db: &Connection,
        ritual: &str,
    ) -> Result<Vec<(Grant, Option<String>)>, RpcErr> {
        let mut q = db.prepare(
            "SELECT g.grant_json, g.ritual_hash FROM grants g WHERE g.ritual=?1
             ORDER BY g.created,
               (SELECT MAX(version) FROM rituals WHERE name=g.ritual AND hash=g.ritual_hash),
               g.grant_json",
        ).map_err(error)?;
        let rows = q.query_map([ritual], |r| Ok((r.get::<_, String>(0)?, r.get(1)?)))
            .map_err(error)?;
        rows.map(|row| {
            let (grant, hash) = row.map_err(error)?;
            Ok((decode(&grant)?, hash))
        }).collect()
    }

    pub(crate) fn ritual_by_hash(
        &self,
        name: &str,
        hash: &str,
    ) -> Result<Option<ritual::Ritual>, RpcErr> {
        let raw: Option<String> = self.lock().unwrap().query_row(
            "SELECT def FROM rituals WHERE name=?1 AND hash=?2 ORDER BY version DESC LIMIT 1",
            params![name, hash], |row| row.get(0),
        ).optional().map_err(error)?;
        raw.map(|raw| {
            ritual::decode_stored(&raw).map_err(|e| {
                RpcErr::storage(format!("invalid stored ritual: {e}"))
            })
        })
        .transpose()
    }

    /// Upgrade only once. A name with no saved definition has no known
    /// contract to bind, so its legacy grants stay inactive.
    #[cfg(test)]
    pub(crate) fn migrate_grant_hashes(db: &Connection) -> rusqlite::Result<()> {
        let tx = Transaction::new_unchecked(db, rusqlite::TransactionBehavior::Immediate)?;
        Self::bind_legacy_grants(&tx)?;
        tx.commit()
    }

    pub(crate) fn bind_legacy_grants(tx: &Transaction<'_>) -> rusqlite::Result<()> {
        let hash_key: Option<u32> = tx.query_row(
            "SELECT pk FROM pragma_table_info('grants') WHERE name='ritual_hash'",
            [], |row| row.get(0),
        ).optional()?;
        if hash_key.is_none() {
            tx.execute_batch(
                "ALTER TABLE grants ADD COLUMN ritual_hash TEXT;
                 UPDATE grants SET ritual_hash=(SELECT hash FROM rituals
                   WHERE name=grants.ritual ORDER BY version DESC LIMIT 1);",
            )?;
        }
        if hash_key.unwrap_or(0) == 0 {
            tx.execute_batch(
                "CREATE TABLE grants_by_hash (
                   ritual TEXT NOT NULL, grant_json TEXT NOT NULL,
                   created INTEGER NOT NULL, ritual_hash TEXT,
                   PRIMARY KEY (ritual, grant_json, ritual_hash));
                 INSERT INTO grants_by_hash (ritual, grant_json, created, ritual_hash)
                   SELECT ritual, grant_json, MIN(created), ritual_hash FROM grants
                   GROUP BY ritual, grant_json, ritual_hash;
                 DROP TABLE grants;
                 ALTER TABLE grants_by_hash RENAME TO grants;",
            )?;
        }
        // SQLite treats NULL != NULL in composite PRIMARY KEYs; deduplicate any
        // duplicate NULL-hash rows and guard with a partial unique index without
        // altering SCHEMA_VERSION.
        tx.execute_batch(
            "DELETE FROM grants
               WHERE ritual_hash IS NULL
                 AND rowid NOT IN (
                   SELECT MIN(rowid) FROM grants
                    WHERE ritual_hash IS NULL
                    GROUP BY ritual, grant_json
                 );
             CREATE UNIQUE INDEX IF NOT EXISTS grants_null_hash_uniq
               ON grants (ritual, grant_json) WHERE ritual_hash IS NULL;",
        )?;
        Ok(())
    }

    pub(crate) fn older_pinned_work(
        db: &Connection,
        ritual: &str,
        version: u32,
    ) -> Result<Value, RpcErr> {
        let mut query = db.prepare(
            "SELECT name, json_extract(spec,'$.version'), json_extract(spec,'$.expected_hash')
             FROM jobs WHERE json_extract(spec,'$.target')=?1 AND json_extract(spec,'$.version')<?2
             ORDER BY name",
        ).map_err(error)?;
        let jobs = query.query_map(params![ritual, version], |row| Ok(json!({
            "job": row.get::<_, String>(0)?, "version": row.get::<_, u32>(1)?,
            "hash": row.get::<_, Option<String>>(2)?,
        }))).map_err(error)?.collect::<Result<Vec<_>, _>>().map_err(error)?;
        let mut query = db.prepare(
            "SELECT rites.id, rites.name, s.stage, s.version, s.hash, s.status
             FROM rite_stages s JOIN rites ON rites.id=s.rite
             WHERE s.ritual=?1 AND s.version<?2 ORDER BY rites.name, rites.id, s.stage",
        ).map_err(error)?;
        let rite_steps = query.query_map(params![ritual, version], |row| Ok(json!({
            "rite_id": row.get::<_, String>(0)?, "rite": row.get::<_, String>(1)?,
            "stage": row.get::<_, String>(2)?, "version": row.get::<_, u32>(3)?,
            "hash": row.get::<_, String>(4)?, "status": row.get::<_, String>(5)?,
        }))).map_err(error)?.collect::<Result<Vec<_>, _>>().map_err(error)?;
        Ok(json!({"jobs": jobs, "rite_steps": rite_steps}))
    }
    pub fn baseline(&self, ritual: &str, version: u32) -> Result<Option<Value>, RpcErr> {
        self.lock().unwrap().query_row("SELECT model,set_name,set_hash,set_json,fingerprint,account,created,mode,touchstone FROM baselines WHERE ritual=?1 AND version=?2",params![ritual,version],|r|Ok(json!({
            "model":r.get::<_,Option<String>>(0)?,"set":r.get::<_,String>(1)?,"set_hash":r.get::<_,String>(2)?,"set_json":r.get::<_,String>(3)?,
            "fingerprint":json_value(Some(r.get(4)?))?,"account":json_value(Some(r.get(5)?))?,"created":r.get::<_,i64>(6)?,"mode":r.get::<_,String>(7)?,
            "touchstone":json_value(r.get::<_,Option<String>>(8)?)?,
        }))).optional().map_err(error)
    }
    fn map_summon_row(r: &rusqlite::Row<'_>, full: bool) -> rusqlite::Result<Value> {
        let outcome: Option<String> = r.get(8)?;
        if let Some(ref outcome) = outcome {
            outcome.parse::<crate::outcome::Outcome>().map_err(|e| {
                rusqlite::Error::FromSqlConversionFailure(
                    8,
                    rusqlite::types::Type::Text,
                    Box::new(std::io::Error::other(e)),
                )
            })?;
        }
        let mut v = json!({
            "id": r.get::<_, String>(0)?,
            "parent": r.get::<_, Option<String>>(1)?,
            "series": r.get::<_, Option<String>>(2)?,
            "ritual": r.get::<_, String>(3)?,
            "version": r.get::<_, u32>(4)?,
            "hash": r.get::<_, String>(5)?,
            "model": r.get::<_, Option<String>>(6)?,
            "status": r.get::<_, String>(7)?,
            "outcome": outcome,
            "started": r.get::<_, i64>(9)?,
            "ended": r.get::<_, Option<i64>>(10)?,
            "done": r.get::<_, i64>(11)?,
            "total": r.get::<_, i64>(12)?,
            "requests": r.get::<_, u64>(13)?,
            "tokens": r.get::<_, u64>(14)?,
            "cost_microusd": r.get::<_, Option<u64>>(21)?,
            "shadow_cost_microusd": r.get::<_, i64>(22)?.max(0) as u64,
            "mana": json_value(r.get(16)?)?,
            "error": r.get::<_, Option<String>>(18)?,
            "familiar": r.get::<_, Option<String>>(20)?
        });
        if full {
            v["inputs"] = json_value(r.get(15)?)?;
            v["result"] = json_value(r.get(17)?)?;
            v["cleanup"] = json_value(r.get(19)?)?;
        }
        Ok(v)
    }

    pub fn summons(
        &self,
        filter: &str,
        arg: &str,
        limit: i64,
        full: bool,
    ) -> Result<Vec<Value>, RpcErr> {
        let db = self.lock().unwrap();
        // The filter is an internal constant, never socket input.
        let sql = format!("SELECT id,parent,series,ritual,version,hash,model,status,outcome,started,ended,done,total,requests,tokens,inputs,essence,result,error,cleanup,familiar,cost_microusd,shadow_cost_microusd FROM summons WHERE {filter} LIMIT ?2");
        let mut q = db.prepare(&sql).map_err(error)?;
        let rows = q
            .query_map(params![arg, limit], |r| Self::map_summon_row(r, full))
            .map_err(error)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(error)
    }

    pub fn summons_visible(
        &self,
        filter_prefix: &str,
        vis_clause: &str,
        order_by: &str,
        arg: &str,
        limit: i64,
        vis_params: &[String],
    ) -> Result<Vec<Value>, RpcErr> {
        let db = self.lock().unwrap();
        let sql = format!(
            "SELECT id,parent,series,ritual,version,hash,model,status,outcome,started,ended,done,total,requests,tokens,inputs,essence,result,error,cleanup,familiar,cost_microusd,shadow_cost_microusd
             FROM summons
             WHERE {filter_prefix} AND {vis_clause}
             ORDER BY {order_by}
             LIMIT ?2"
        );
        let mut q = db.prepare(&sql).map_err(error)?;
        let mut all_params: Vec<&dyn rusqlite::ToSql> = Vec::with_capacity(2 + vis_params.len());
        all_params.push(&arg);
        all_params.push(&limit);
        for p in vis_params {
            all_params.push(p);
        }
        let rows = q
            .query_map(rusqlite::params_from_iter(all_params), |r| {
                Self::map_summon_row(r, false)
            })
            .map_err(error)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(error)
    }

    pub fn summons_ended_before_visible(
        &self,
        before_ended: i64,
        before_id: &str,
        limit: i64,
        vis_clause: &str,
        vis_params: &[String],
    ) -> Result<Vec<Value>, RpcErr> {
        let db = self.lock().unwrap();
        let sql = format!(
            "SELECT id,parent,series,ritual,version,hash,model,status,outcome,started,ended,done,total,requests,tokens,inputs,essence,result,error,cleanup,familiar,cost_microusd,shadow_cost_microusd
             FROM summons
             WHERE status = 'ended' AND parent IS NULL
               AND (ended < ?1 OR (ended = ?1 AND id < ?2))
               AND {vis_clause}
             ORDER BY ended DESC, id DESC
             LIMIT ?3"
        );
        let mut q = db.prepare(&sql).map_err(error)?;
        let mut all_params: Vec<&dyn rusqlite::ToSql> = Vec::with_capacity(3 + vis_params.len());
        all_params.push(&before_ended);
        all_params.push(&before_id);
        all_params.push(&limit);
        for p in vis_params {
            all_params.push(p);
        }
        let rows = q
            .query_map(rusqlite::params_from_iter(all_params), |r| {
                Self::map_summon_row(r, false)
            })
            .map_err(error)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(error)
    }
}

/// Only SQL NULL represents a legacy petition without a pin set.
pub(crate) fn petition_evidence(
    raw: Option<String>,
) -> rusqlite::Result<std::collections::BTreeMap<String, Value>> {
    match raw {
        None => Ok(Default::default()),
        Some(s) => serde_json::from_str(&s).map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(20, rusqlite::types::Type::Text, Box::new(e))
        }),
    }
}

#[cfg(test)]
mod bb_r17_0003_tests {
    use super::*;

    #[test]
    fn standing_grants_fails_closed_on_corrupt_familiar_scope() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE principals (
               id TEXT PRIMARY KEY, kind TEXT NOT NULL, scope_json TEXT NOT NULL,
               revoked INTEGER, expires INTEGER);
             CREATE TABLE rituals (
               name TEXT NOT NULL, version INTEGER NOT NULL, hash TEXT NOT NULL,
               def TEXT NOT NULL, created INTEGER NOT NULL, PRIMARY KEY (name, version));
             CREATE TABLE grants (
               ritual TEXT NOT NULL, grant_json TEXT NOT NULL, created INTEGER NOT NULL,
               ritual_hash TEXT, PRIMARY KEY (ritual, grant_json, ritual_hash));
             INSERT INTO principals (id, kind, scope_json, revoked, expires)
               VALUES ('familiar:bad', 'familiar', '{not-valid-json', NULL, NULL);",
        )
        .unwrap();
        let err = Store::standing_grants(&conn, None)
            .err()
            .expect("corrupt familiar scope_json must fail closed");
        assert_eq!(err.code, "storage_failed");
    }

    #[test]
    fn proposal_list_and_replay_fail_closed_on_corrupt_review_json() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE ritual_proposals (
               id TEXT PRIMARY KEY, caller TEXT NOT NULL, submitter TEXT NOT NULL,
               source_hash TEXT NOT NULL, name TEXT NOT NULL, hash TEXT NOT NULL,
               source TEXT NOT NULL, def TEXT NOT NULL, review TEXT NOT NULL,
               status TEXT NOT NULL, created INTEGER NOT NULL,
               revises_version INTEGER, revises_hash TEXT);
             INSERT INTO ritual_proposals
               (id, caller, submitter, source_hash, name, hash, source, def, review, status, created)
               VALUES ('p1', 'c1', 's1', 'sh1', 'r1', 'h1', 'src', '{}', '{corrupt', 'pending', 1);",
        )
        .unwrap();
        let replay_err = Store::proposal_replay(&conn, "c1", "sh1")
            .err()
            .expect("corrupt proposal review JSON must fail closed");
        assert_eq!(replay_err.code, "storage_failed");
        let store = Store::new(conn);
        let list_err = store.proposal_list(10).unwrap_err();
        assert_eq!(list_err.code, "storage_failed");
    }

    #[test]
    fn resolve_saved_ritual_fails_closed_on_corrupt_def() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE rituals (
               name TEXT NOT NULL, version INTEGER NOT NULL, hash TEXT NOT NULL,
               def TEXT NOT NULL, created INTEGER NOT NULL, PRIMARY KEY (name, version));
             INSERT INTO rituals (name, version, hash, def, created)
               VALUES ('broken', 1, 'h1', '{not-json', 1);",
        )
        .unwrap();
        let store = Store::new(conn);
        assert!(store.resolve_saved_ritual("missing", None).unwrap().is_none());
        let err = store.resolve_saved_ritual("broken", None).unwrap_err();
        assert_eq!(err.code, "storage_failed");
    }

    #[test]
    fn bind_legacy_grants_deduplicates_and_forbids_duplicate_null_hash_rows() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE rituals (
               name TEXT NOT NULL, version INTEGER NOT NULL, hash TEXT NOT NULL,
               def TEXT NOT NULL, created INTEGER NOT NULL, PRIMARY KEY (name, version));
             CREATE TABLE grants (
               ritual TEXT NOT NULL, grant_json TEXT NOT NULL, created INTEGER NOT NULL,
               ritual_hash TEXT, PRIMARY KEY (ritual, grant_json, ritual_hash));
             INSERT INTO grants (ritual, grant_json, created, ritual_hash)
               VALUES ('orphan', '{\"reagent\":\"mail\",\"action\":\"read\"}', 10, NULL);
             INSERT INTO grants (ritual, grant_json, created, ritual_hash)
               VALUES ('orphan', '{\"reagent\":\"mail\",\"action\":\"read\"}', 20, NULL);",
        )
        .unwrap();
        Store::migrate_grant_hashes(&conn).unwrap();
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM grants WHERE ritual='orphan'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 1, "duplicate NULL-hash rows must be deduplicated");
        // Inserting another duplicate NULL-hash row must now fail the partial unique index.
        let dup = conn.execute(
            "INSERT INTO grants (ritual, grant_json, created, ritual_hash)
               VALUES ('orphan', '{\"reagent\":\"mail\",\"action\":\"read\"}', 30, NULL)",
            [],
        );
        assert!(dup.is_err(), "partial unique index must reject duplicate NULL-hash rows");
    }

    #[test]
    fn bundled_sqlite_is_at_least_3_54_0() {
        // RUSTSEC-2026-0459 is fixed in SQLite >= 3.54.0 (libsqlite3-sys >= 0.39.0).
        assert!(
            rusqlite::version_number() >= 3_054_000,
            "bundled SQLite {} ({}) is older than 3.54.0",
            rusqlite::version(),
            rusqlite::version_number()
        );
    }
}
