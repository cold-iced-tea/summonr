//! Schema creation and versioned migrations of the state database.

use super::*;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS summons (
  id TEXT PRIMARY KEY, parent TEXT, series TEXT, ritual TEXT NOT NULL, version INTEGER NOT NULL,
  hash TEXT NOT NULL, model TEXT, status TEXT NOT NULL, outcome TEXT, started INTEGER NOT NULL,
  ended INTEGER, done INTEGER NOT NULL DEFAULT 0, total INTEGER NOT NULL DEFAULT 0,
  requests INTEGER NOT NULL DEFAULT 0, tokens INTEGER NOT NULL DEFAULT 0,
  -- Keep the historical budget column name and the bytes used by old epitaphs.
  inputs TEXT, essence TEXT, result TEXT, error TEXT, cleanup TEXT);
CREATE TABLE IF NOT EXISTS pool_draws (
  summon TEXT NOT NULL, pool TEXT NOT NULL, reserved INTEGER NOT NULL, at INTEGER NOT NULL,
  PRIMARY KEY (summon, pool));
CREATE INDEX IF NOT EXISTS pool_draws_by_pool ON pool_draws(pool, at);
CREATE TABLE IF NOT EXISTS events (
  summon TEXT NOT NULL, seq INTEGER NOT NULL, ts INTEGER NOT NULL, kind TEXT NOT NULL,
  text TEXT NOT NULL, data TEXT NOT NULL, PRIMARY KEY (summon, seq));
CREATE TABLE IF NOT EXISTS rituals (
  name TEXT NOT NULL, version INTEGER NOT NULL, hash TEXT NOT NULL, def TEXT NOT NULL,
  created INTEGER NOT NULL, PRIMARY KEY (name, version));
CREATE TABLE IF NOT EXISTS ritual_proposals (
  id TEXT PRIMARY KEY, caller TEXT NOT NULL, submitter TEXT NOT NULL, source_hash TEXT NOT NULL,
  name TEXT NOT NULL, hash TEXT NOT NULL, source TEXT NOT NULL, def TEXT NOT NULL,
  review TEXT NOT NULL, status TEXT NOT NULL CHECK (status IN ('pending', 'accepted', 'rejected')),
  created INTEGER NOT NULL, UNIQUE (caller, source_hash));
CREATE INDEX IF NOT EXISTS ritual_proposals_pending ON ritual_proposals (created DESC, id)
  WHERE status='pending';
CREATE TABLE IF NOT EXISTS grants (
  ritual TEXT NOT NULL, grant_json TEXT NOT NULL, created INTEGER NOT NULL, ritual_hash TEXT,
  PRIMARY KEY (ritual, grant_json, ritual_hash));
CREATE TABLE IF NOT EXISTS epitaphs (
  seq INTEGER PRIMARY KEY, run TEXT NOT NULL UNIQUE, link TEXT NOT NULL, body TEXT NOT NULL,
  sig TEXT NOT NULL, hash TEXT NOT NULL);
CREATE TRIGGER IF NOT EXISTS events_refuse_ended_summon
BEFORE INSERT ON events
WHEN COALESCE(
  (SELECT status = 'ended' FROM summons WHERE id = NEW.summon),
  EXISTS (SELECT 1 FROM epitaphs WHERE run = NEW.summon)
)
BEGIN
  SELECT RAISE(ABORT, 'cannot append an event to an ended summon');
END;
CREATE TABLE IF NOT EXISTS epitaph_salts (
  run TEXT NOT NULL, part TEXT NOT NULL, salt TEXT NOT NULL, fp TEXT NOT NULL, PRIMARY KEY (run, part));
CREATE TABLE IF NOT EXISTS wards (
  name TEXT PRIMARY KEY, key TEXT NOT NULL, key_id TEXT NOT NULL UNIQUE, created INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS witnessed (
  ward TEXT PRIMARY KEY, seq INTEGER NOT NULL, hash TEXT NOT NULL, time INTEGER NOT NULL, sig TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS forks (
  ward TEXT NOT NULL, ward_key TEXT NOT NULL, held_seq INTEGER, held_hash TEXT, offered_from_seq INTEGER,
  offered_from_hash TEXT, offered TEXT NOT NULL, time INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS witnessings (
  peer TEXT NOT NULL, seq INTEGER NOT NULL, hash TEXT NOT NULL, time INTEGER NOT NULL, sig TEXT NOT NULL, PRIMARY KEY (peer, seq));
CREATE TABLE IF NOT EXISTS timestamps (
  seq INTEGER NOT NULL, hash TEXT NOT NULL, url TEXT NOT NULL, response BLOB NOT NULL, time INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS familiars (
  name TEXT PRIMARY KEY, kind TEXT NOT NULL, key TEXT NOT NULL, key_id TEXT NOT NULL UNIQUE,
  created INTEGER NOT NULL, revoked INTEGER, allowed TEXT NOT NULL DEFAULT '[]',
  expires_at INTEGER);
CREATE TABLE IF NOT EXISTS peers (
  name TEXT PRIMARY KEY, url TEXT NOT NULL, key TEXT NOT NULL, key_id TEXT NOT NULL, created INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS nonces (
  key_id TEXT NOT NULL, nonce TEXT NOT NULL, expires INTEGER NOT NULL, PRIMARY KEY (key_id, nonce));
CREATE TABLE IF NOT EXISTS petitions (
  id TEXT PRIMARY KEY, summon TEXT NOT NULL, ritual TEXT NOT NULL, step TEXT NOT NULL,
  operation TEXT NOT NULL, effect TEXT NOT NULL, arguments TEXT NOT NULL, verify TEXT,
  selection TEXT NOT NULL, because TEXT NOT NULL, status TEXT NOT NULL, created INTEGER NOT NULL,
  authority TEXT,
  decided INTEGER, result TEXT);
CREATE TABLE IF NOT EXISTS pacts (
  id TEXT PRIMARY KEY, name TEXT NOT NULL UNIQUE, peer TEXT NOT NULL, side TEXT NOT NULL,
  terms TEXT NOT NULL, state TEXT NOT NULL, local_limits TEXT, created INTEGER NOT NULL, problem TEXT);
CREATE TABLE IF NOT EXISTS pact_entries (
  pact TEXT NOT NULL, n INTEGER NOT NULL, bytes TEXT NOT NULL, sig TEXT NOT NULL, hash TEXT NOT NULL,
  by TEXT NOT NULL, PRIMARY KEY (pact, n));
CREATE TABLE IF NOT EXISTS pact_forks (
  pact TEXT NOT NULL, a TEXT NOT NULL, b TEXT NOT NULL, seen INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS pact_calls (
  pact TEXT NOT NULL, call INTEGER NOT NULL, state TEXT NOT NULL, run TEXT, asked_by TEXT,
  deadline INTEGER NOT NULL, usage TEXT, idem TEXT, PRIMARY KEY (pact, call));
CREATE TABLE IF NOT EXISTS pact_outbox (
  ord INTEGER PRIMARY KEY AUTOINCREMENT, pact TEXT NOT NULL, kind TEXT NOT NULL, call INTEGER,
  data TEXT NOT NULL, bytes TEXT NOT NULL, sig TEXT NOT NULL, hash TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS counterparties (
  name TEXT PRIMARY KEY, key TEXT NOT NULL, key_id TEXT NOT NULL UNIQUE, created INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS invocations (
  caller TEXT NOT NULL, key TEXT NOT NULL, request_hash TEXT NOT NULL, summon TEXT NOT NULL,
  PRIMARY KEY(caller,key));
CREATE TABLE IF NOT EXISTS baselines (
  ritual TEXT NOT NULL, version INTEGER NOT NULL, model TEXT, set_name TEXT NOT NULL,
  set_hash TEXT NOT NULL, set_json TEXT NOT NULL, fingerprint TEXT NOT NULL, account TEXT NOT NULL,
  created INTEGER NOT NULL, PRIMARY KEY (ritual, version));
CREATE TABLE IF NOT EXISTS checkpoints (
  summon TEXT NOT NULL, path TEXT NOT NULL, data TEXT NOT NULL,
  PRIMARY KEY (summon, path));
CREATE TABLE IF NOT EXISTS effect_fence (
  fence_key TEXT PRIMARY KEY,
  summon TEXT NOT NULL,
  step TEXT NOT NULL,
  operation TEXT NOT NULL,
  effect TEXT NOT NULL,
  args_hash TEXT NOT NULL,
  state TEXT NOT NULL,
  output TEXT,
  evidence TEXT,
  error TEXT,
  updated INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS assay_trials (
  series TEXT PRIMARY KEY, ritual TEXT NOT NULL, trials TEXT NOT NULL,
  created INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS sessions (
  id TEXT PRIMARY KEY,
  name TEXT,
  model TEXT,
  system_prompt TEXT NOT NULL DEFAULT '',
  settings TEXT NOT NULL DEFAULT '{}',
  essence TEXT NOT NULL DEFAULT '{}',
  bindings TEXT NOT NULL DEFAULT '{}',
  turns TEXT NOT NULL DEFAULT '[]',
  used_requests INTEGER NOT NULL DEFAULT 0,
  used_tokens INTEGER NOT NULL DEFAULT 0,
  status TEXT NOT NULL DEFAULT 'open',
  created INTEGER NOT NULL,
  ended INTEGER);
CREATE TABLE IF NOT EXISTS experiments (
  id TEXT PRIMARY KEY,
  ritual TEXT NOT NULL,
  spec TEXT NOT NULL,
  trials TEXT NOT NULL,
  judged TEXT,
  created INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS reliquary_packs (
  name TEXT NOT NULL,
  version INTEGER NOT NULL,
  hash TEXT NOT NULL UNIQUE,
  author_key TEXT NOT NULL,
  pack_json TEXT NOT NULL,
  created INTEGER NOT NULL,
  retracted TEXT,
  PRIMARY KEY (name, version));
CREATE TABLE IF NOT EXISTS reliquary_peers (
  peer TEXT PRIMARY KEY,
  added INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS reliquary_evidence (
  ritual TEXT NOT NULL,
  version INTEGER NOT NULL,
  author_key TEXT NOT NULL,
  pack_hash TEXT NOT NULL,
  evidence_json TEXT NOT NULL,
  imported INTEGER NOT NULL,
  PRIMARY KEY (ritual, version, pack_hash));
CREATE TABLE IF NOT EXISTS rites (
  id TEXT PRIMARY KEY,
  name TEXT NOT NULL,
  hash TEXT NOT NULL,
  def_json TEXT NOT NULL,
  inputs_json TEXT NOT NULL,
  status TEXT NOT NULL,
  created INTEGER NOT NULL,
  updated INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS rite_stages (
  rite TEXT NOT NULL,
  stage TEXT NOT NULL,
  ritual TEXT NOT NULL,
  version INTEGER NOT NULL,
  hash TEXT NOT NULL,
  status TEXT NOT NULL,
  summon_id TEXT,
  output_json TEXT,
  gate_status TEXT NOT NULL,
  petition_id TEXT,
  accepted INTEGER NOT NULL DEFAULT 0,
  reopened_reason TEXT,
  PRIMARY KEY (rite, stage));
CREATE TABLE IF NOT EXISTS rite_assumptions (
  rite TEXT NOT NULL,
  id TEXT NOT NULL,
  statement TEXT NOT NULL,
  status TEXT NOT NULL,
  falsified_reason TEXT,
  updated INTEGER NOT NULL,
  PRIMARY KEY (rite, id));
CREATE TABLE IF NOT EXISTS rite_events (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  rite TEXT NOT NULL,
  ts INTEGER NOT NULL,
  kind TEXT NOT NULL,
  detail_json TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS audit_log (
  seq INTEGER PRIMARY KEY,
  ts INTEGER NOT NULL,
  actor TEXT NOT NULL,
  action TEXT NOT NULL,
  target TEXT NOT NULL,
  outcome TEXT NOT NULL,
  detail TEXT NOT NULL,
  prev_hash TEXT NOT NULL,
  hash TEXT NOT NULL,
  sig TEXT NOT NULL);
CREATE TRIGGER IF NOT EXISTS audit_log_no_update
  BEFORE UPDATE ON audit_log
  BEGIN SELECT RAISE(ABORT, 'audit_log is append-only'); END;
CREATE TRIGGER IF NOT EXISTS audit_log_no_delete
  BEFORE DELETE ON audit_log
  BEGIN SELECT RAISE(ABORT, 'audit_log is append-only'); END;
CREATE TABLE IF NOT EXISTS operators (
  name TEXT PRIMARY KEY,
  role TEXT NOT NULL,
  key TEXT NOT NULL,
  key_id TEXT NOT NULL UNIQUE,
  created INTEGER NOT NULL,
  revoked INTEGER);
CREATE TABLE IF NOT EXISTS rbac_roles (
  name TEXT PRIMARY KEY,
  description TEXT NOT NULL,
  builtin INTEGER NOT NULL DEFAULT 0,
  created INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS rbac_role_permissions (
  role_name TEXT NOT NULL REFERENCES rbac_roles(name) ON DELETE CASCADE,
  resource_type TEXT NOT NULL,
  resource_pattern TEXT NOT NULL,
  action TEXT NOT NULL,
  PRIMARY KEY (role_name, resource_type, resource_pattern, action));
CREATE TABLE IF NOT EXISTS rbac_actor_roles (
  actor_id TEXT NOT NULL,
  role_name TEXT NOT NULL REFERENCES rbac_roles(name) ON DELETE RESTRICT,
  granted_by TEXT NOT NULL,
  granted_at INTEGER NOT NULL,
  revoked_at INTEGER,
  PRIMARY KEY (actor_id, role_name));
CREATE INDEX IF NOT EXISTS idx_rbac_actor_roles_active
  ON rbac_actor_roles(actor_id) WHERE revoked_at IS NULL;
CREATE TABLE IF NOT EXISTS org_state (
  id INTEGER PRIMARY KEY CHECK (id=1),
  root_key TEXT NOT NULL,
  status TEXT NOT NULL,
  created INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS charters (
  name TEXT NOT NULL,
  seq INTEGER NOT NULL,
  kind TEXT NOT NULL,
  payload TEXT NOT NULL,
  sig TEXT NOT NULL,
  hash TEXT NOT NULL UNIQUE,
  admitted INTEGER NOT NULL,
  PRIMARY KEY (name, seq));
-- A run's tree (record, brief, children, warnings) walks parent links.
CREATE INDEX IF NOT EXISTS idx_summons_parent ON summons(parent, started);
CREATE INDEX IF NOT EXISTS idx_petitions_summon ON petitions(summon);
CREATE INDEX IF NOT EXISTS idx_effect_fence_summon ON effect_fence(summon);
";

pub(super) fn migrate_schema(
    db: &mut Connection,
    key: &crate::keys::Keypair,
    cfg: &Config,
) -> Result<(), String> {
    let err = |e: rusqlite::Error| startup_recovery(format!("state migration failed: {e}"));
    type Step = fn(&rusqlite::Transaction<'_>, &crate::keys::Keypair, &Config) -> Result<(), String>;
    let steps: &[(i64, Step)] = &[
        (1, |tx, _, _| initialize_schema(tx)),
        (2, |tx, _, _| record_pact_tool_usage(tx)),
        (3, |tx, _, _| record_assay_dataset_metadata(tx)),
        (4, |tx, _, _| create_possessions_table(tx)),
        (5, |tx, _, _| create_core_meta(tx)),
        (6, |tx, _, _| record_ritual_source_paths(tx)),
        (7, |tx, _, _| create_presence_counters_table(tx)),
        (8, |tx, _, _| create_pool_draws_table(tx)),
        (9, |tx, _, _| extend_pools_and_shadow_costs(tx)),
        (10, |tx, _, _| add_pool_resources_and_watermarks(tx)),
        (11, |tx, _, _| create_ritual_removals_table(tx)),
        (12, |tx, _, _| record_petition_corrections(tx)),
        // Migration 13 needs the core signing key (chained audit entries) and config (MCP/Wasm tool effects).
        (13, |tx, key, cfg| add_grant_floors(tx, key, cfg)),
        // Migrations 14..=15 are reserved for parallel branches; migration 16
        // records canonical principal attribution on summons, jobs, rites, and pacts.
        (16, |tx, _, _| record_run_principals(tx)),
        // Migration 17: unify operators, familiars, RBAC bindings, and live callee
        // pacts into a single `principals` table and drop legacy RBAC/role tables.
        (17, |tx, key, _| unify_principals_store(tx, key)),
        // Migration 18: record revision lineage and accepted version on ritual_proposals.
        (18, |tx, _, _| add_proposal_revision_columns(tx)),
        // Migration 19: bounded standing fixes (cantrips) and rolling-window usage ledger.
        (19, |tx, _, _| create_cantrips_tables(tx)),
        // Some schema-19 stores predate the bootstrap-only evidence column.
        (20, |tx, _, _| {
            add_column(tx, "petitions", "evidence_digests", "TEXT")
        }),
        // Migration 21: sealed fields for IFC-redacted held petitions.
        (21, |tx, _, _| {
            add_column(tx, "petitions", "sealed_arguments", "TEXT")?;
            add_column(tx, "petitions", "sealed_evidence_digests", "TEXT")?;
            add_column(tx, "petitions", "sealed_verify", "TEXT")?;
            add_column(tx, "petitions", "sealed_digest", "TEXT")
        }),
    ];
    for &(version, migrate) in steps {
        let tx = db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(err)?;
        let current: i64 = tx
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .map_err(err)?;
        if current > SCHEMA_VERSION {
            let writer = recorded_writer_version(&tx).map_err(err)?;
            return Err(format!(
                "state database schema version {current} (writer version {}) is newer than schema version {SCHEMA_VERSION} supported by binary {}\nnext: {}",
                writer.as_deref().unwrap_or("unknown"),
                env!("CARGO_PKG_VERSION"),
                crate::rpc::VERSION_FIX,
            ));
        }
        if current < version {
            migrate(&tx, key, cfg)
                .map_err(|e| startup_recovery(format!("state migration {version} failed: {e}")))?;
            tx.pragma_update(None, "user_version", version).map_err(err)?;
        }
        tx.commit().map_err(err)?;
    }
    Ok(())
}

/// Migration 17: create the unified `principals` table, backfill `owner`,
/// `agent`, operators, familiars, and live callee pacts, report any skipped
/// widening or non-operator RBAC rows to `audit_log`, and drop legacy tables.
fn unify_principals_store(
    tx: &rusqlite::Transaction<'_>,
    key: &crate::keys::Keypair,
) -> Result<(), String> {
    tx.execute_batch(principal::PRINCIPALS_SCHEMA)
        .map_err(|e| e.to_string())?;
    let now = now_ms();

    // 1. Seed `owner` (binding org root key if org_state is already initialized).
    let org_root: Option<String> = if table_exists(tx, "org_state")? {
        tx.query_row("SELECT root_key FROM org_state WHERE id=1", [], |r| {
            r.get::<_, String>(0)
        })
        .optional()
        .map_err(|e| e.to_string())?
    } else {
        None
    };
    let owner_key_id = org_root
        .as_deref()
        .and_then(|k| crate::keys::PublicKey::parse(k).ok())
        .map(|pk| pk.id());
    principal::principal_upsert_in(
        tx,
        &principal::PrincipalRow {
            id: "owner".into(),
            kind: "owner".into(),
            parent: None,
            key: org_root,
            key_id: owner_key_id,
            scope: crate::scope::Scope::all(),
            local_scope: crate::scope::LocalScope::all(),
            template: None,
            charter_name: None,
            custody: None,
            created: now,
            expires: None,
            revoked: None,
        },
    )
    .map_err(|e| e.message)?;

    // 2. Seed `agent` under `owner`.
    let (agent_scope, agent_local) = crate::scope::agent_scope();
    principal::principal_upsert_in(
        tx,
        &principal::PrincipalRow {
            id: "agent".into(),
            kind: "agent".into(),
            parent: Some("owner".into()),
            key: None,
            key_id: None,
            scope: agent_scope,
            local_scope: agent_local,
            template: None,
            charter_name: None,
            custody: None,
            created: now,
            expires: None,
            revoked: None,
        },
    )
    .map_err(|e| e.message)?;

    // 3. Load latest admitted charters per name (if any).
    let mut latest_charters: HashMap<String, crate::charter::Charter> = HashMap::new();
    if table_exists(tx, "charters")? {
        let mut st = tx
            .prepare(
                "SELECT c.name, c.payload, c.sig
                 FROM charters c
                 JOIN (SELECT name, MAX(seq) AS max_seq FROM charters GROUP BY name) latest
                   ON c.name = latest.name AND c.seq = latest.max_seq",
            )
            .map_err(|e| e.to_string())?;
        let rows = st
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })
            .map_err(|e| e.to_string())?;
        for row in rows {
            let (name, payload, sig) = row.map_err(|e| e.to_string())?;
            if let Ok(mut val) = serde_json::from_str::<Value>(&payload) {
                if let Some(obj) = val.as_object_mut() {
                    obj.insert("sig".into(), Value::String(sig));
                    if let Ok(charter) = serde_json::from_value::<crate::charter::Charter>(val) {
                        latest_charters.insert(name, charter);
                    }
                }
            }
        }
    }

    // 4. Inspect legacy custom RBAC rows for reporting (never widening any principal).
    let mut skipped_widening_rbac_rows: Vec<Value> = Vec::new();
    let mut dropped_non_operator_rbac_bindings: Vec<Value> = Vec::new();
    if table_exists(tx, "rbac_actor_roles")?
        && table_exists(tx, "rbac_role_permissions")?
        && table_exists(tx, "rbac_roles")?
    {
        let mut st = tx
            .prepare(
                "SELECT a.actor_id, a.role_name, r.builtin
                 FROM rbac_actor_roles a
                 JOIN rbac_roles r ON r.name = a.role_name
                 WHERE a.revoked_at IS NULL
                 ORDER BY a.actor_id, a.role_name",
            )
            .map_err(|e| e.to_string())?;
        let bindings: Vec<(String, String, i64)> = st
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .map_err(|e| e.to_string())?
            .collect::<Result<_, _>>()
            .map_err(|e| e.to_string())?;
        for (actor_id, role_name, builtin) in bindings {
            if !actor_id.starts_with("operator:") {
                dropped_non_operator_rbac_bindings.push(json!({
                    "actor_id": actor_id,
                    "role": role_name,
                }));
                continue;
            }
            if builtin == 0 {
                let mut pst = tx
                    .prepare(
                        "SELECT resource_type, resource_pattern, action
                         FROM rbac_role_permissions WHERE role_name=?1
                         ORDER BY resource_type, resource_pattern, action",
                    )
                    .map_err(|e| e.to_string())?;
                let perms: Vec<(String, String, String)> = pst
                    .query_map(params![role_name], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                    .map_err(|e| e.to_string())?
                    .collect::<Result<_, _>>()
                    .map_err(|e| e.to_string())?;
                for (rtype, pat, act) in perms {
                    skipped_widening_rbac_rows.push(json!({
                        "actor_id": actor_id,
                        "role": role_name,
                        "resource_type": rtype,
                        "resource_pattern": pat,
                        "action": act,
                    }));
                }
            }
        }
    }

    // 5. Migrate operators.
    let mut migrated_operators: usize = 0;
    if table_exists(tx, "operators")? {
        struct LegacyOperator {
            name: String,
            role: String,
            key: String,
            key_id: String,
            created: i64,
            revoked: Option<i64>,
            parent: Option<String>,
        }
        let mut st = tx
            .prepare("SELECT name, role, key, key_id, created, revoked, parent FROM operators ORDER BY name")
            .map_err(|e| e.to_string())?;
        let rows: Vec<LegacyOperator> = st
            .query_map([], |r| {
                Ok(LegacyOperator {
                    name: r.get(0)?,
                    role: r.get(1)?,
                    key: r.get(2)?,
                    key_id: r.get(3)?,
                    created: r.get(4)?,
                    revoked: r.get(5)?,
                    parent: r.get(6)?,
                })
            })
            .map_err(|e| e.to_string())?
            .collect::<Result<_, _>>()
            .map_err(|e| e.to_string())?;
        for LegacyOperator {
            name,
            role,
            key: key_text,
            key_id,
            created,
            revoked,
            parent: parent_col,
        } in rows
        {
            let (parent, scope, local_scope, template, charter_name, expires) =
                if let Some(c) = latest_charters
                    .get(&name)
                    .filter(|c| c.kind == crate::charter::Kind::Summoner)
                {
                    let p = if c.parent == "root" {
                        "owner".to_string()
                    } else {
                        format!("operator:{}", c.parent)
                    };
                    let local = crate::scope::LocalScope {
                        pacts: if c.scope.allows_rpc("pact_call") {
                            vec!["*".into()]
                        } else {
                            Vec::new()
                        },
                        providers: if c.scope.allows_rpc("attune.probe") {
                            vec!["*".into()]
                        } else {
                            Vec::new()
                        },
                        paths: Vec::new(),
                        op_effect: None,
                    };
                    let tpl = (role != "summoner").then_some(role);
                    (p, c.scope.clone(), local, tpl, Some(c.name.clone()), c.expires)
                } else {
                    let p = match parent_col.as_deref() {
                        Some(s) if !s.is_empty() && s != "root" && s != "owner" => {
                            if s.starts_with("operator:") {
                                s.to_string()
                            } else {
                                format!("operator:{s}")
                            }
                        }
                        _ => "owner".to_string(),
                    };
                    let (s, l) = crate::scope::template_bundle(&role).unwrap_or_default();
                    (p, s, l, Some(role), None, None)
                };
            principal::principal_upsert_in(
                tx,
                &principal::PrincipalRow {
                    id: format!("operator:{name}"),
                    kind: "operator".into(),
                    parent: Some(parent),
                    key: Some(key_text),
                    key_id: Some(key_id),
                    scope,
                    local_scope,
                    template,
                    charter_name,
                    custody: None,
                    created,
                    expires,
                    revoked,
                },
            )
            .map_err(|e| e.message)?;
            migrated_operators += 1;
        }
    }

    // 6. Migrate familiars.
    let mut migrated_familiars: usize = 0;
    if table_exists(tx, "familiars")? {
        struct LegacyFamiliar {
            name: String,
            kind: String,
            key: String,
            key_id: String,
            created: i64,
            revoked: Option<i64>,
            allowed: String,
            expires_at: Option<i64>,
            owner: Option<String>,
        }
        let mut st = tx
            .prepare(
                "SELECT name, kind, key, key_id, created, revoked, allowed, expires_at, owner
                 FROM familiars ORDER BY name",
            )
            .map_err(|e| e.to_string())?;
        let rows: Vec<LegacyFamiliar> = st
            .query_map([], |r| {
                Ok(LegacyFamiliar {
                    name: r.get(0)?,
                    kind: r.get(1)?,
                    key: r.get(2)?,
                    key_id: r.get(3)?,
                    created: r.get(4)?,
                    revoked: r.get(5)?,
                    allowed: r.get(6)?,
                    expires_at: r.get(7)?,
                    owner: r.get(8)?,
                })
            })
            .map_err(|e| e.to_string())?
            .collect::<Result<_, _>>()
            .map_err(|e| e.to_string())?;
        for LegacyFamiliar {
            name,
            kind: fam_kind,
            key: key_text,
            key_id,
            created,
            revoked,
            allowed: allowed_json,
            expires_at,
            owner: owner_col,
        } in rows
        {
            let allowed: Vec<String> = serde_json::from_str(&allowed_json).unwrap_or_default();
            let mut rituals = Vec::new();
            let mut pacts = Vec::new();
            let mut providers = Vec::new();
            for entry in allowed {
                if let Some(p) = entry.strip_prefix("pact:") {
                    if !pacts.iter().any(|x| x == p) {
                        pacts.push(p.to_string());
                    }
                } else if let Some(pr) = entry.strip_prefix("attune:") {
                    if !providers.iter().any(|x| x == pr) {
                        providers.push(pr.to_string());
                    }
                } else if !rituals.iter().any(|x| x == &entry) {
                    rituals.push(entry);
                }
            }
            let (parent, scope, local_scope, charter_name, expires) =
                if let Some(c) = latest_charters
                    .get(&name)
                    .filter(|c| c.kind == crate::charter::Kind::Familiar)
                {
                    (
                        format!("operator:{}", c.parent),
                        c.scope.clone(),
                        crate::scope::LocalScope {
                            pacts,
                            providers,
                            paths: Vec::new(),
                            op_effect: None,
                        },
                        Some(c.name.clone()),
                        c.expires.or(expires_at),
                    )
                } else {
                    let p = match owner_col.as_deref() {
                        Some(s) if !s.is_empty() && s != "root" && s != "owner" => {
                            if s.starts_with("operator:") {
                                s.to_string()
                            } else {
                                format!("operator:{s}")
                            }
                        }
                        _ => "owner".to_string(),
                    };
                    let (s, l) = crate::scope::familiar_scope(rituals, pacts, providers);
                    (p, s, l, None, expires_at)
                };
            principal::principal_upsert_in(
                tx,
                &principal::PrincipalRow {
                    id: format!("familiar:{name}"),
                    kind: "familiar".into(),
                    parent: Some(parent),
                    key: Some(key_text),
                    key_id: Some(key_id),
                    scope,
                    local_scope,
                    template: None,
                    charter_name,
                    custody: Some(fam_kind),
                    created,
                    expires,
                    revoked,
                },
            )
            .map_err(|e| e.message)?;
            migrated_familiars += 1;
        }
    }

    // 7. Migrate live callee pacts.
    let mut migrated_pacts: usize = 0;
    if table_exists(tx, "pacts")? {
        let mut st = tx
            .prepare(
                "SELECT id, name, terms, created, agreed_by
                 FROM pacts WHERE side='callee' AND state='agreed' ORDER BY name",
            )
            .map_err(|e| e.to_string())?;
        let rows: Vec<(String, String, String, i64, Option<String>)> = st
            .query_map([], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })
            .map_err(|e| e.to_string())?
            .collect::<Result<_, _>>()
            .map_err(|e| e.to_string())?;
        for (_id, pname, terms_raw, created, agreed_by) in rows {
            if let Ok(t) = serde_json::from_str::<crate::pact::Terms>(&terms_raw) {
                let parent = agreed_by.unwrap_or_else(|| "owner".to_string());
                principal::principal_upsert_in(
                    tx,
                    &principal::PrincipalRow {
                        id: format!("pact:{pname}"),
                        kind: "pact".into(),
                        parent: Some(parent),
                        key: None,
                        key_id: None,
                        scope: crate::scope::Scope {
                            rituals: vec![t.ritual.name],
                            grants: Vec::new(),
                            rpc: vec![
                                "pact_offer".into(),
                                "pact_offers".into(),
                                "pact_post".into(),
                                "pact_sync".into(),
                                "pact_rehearse".into(),
                            ],
                        },
                        local_scope: crate::scope::LocalScope::default(),
                        template: None,
                        charter_name: None,
                        custody: None,
                        created,
                        expires: crate::pact::expires_ms(&t.expires).ok(),
                        revoked: None,
                    },
                )
                .map_err(|e| e.message)?;
                migrated_pacts += 1;
            }
        }
    }

    // 8. Drop legacy authority tables.
    tx.execute_batch(
        "DROP TABLE IF EXISTS rbac_actor_roles;
         DROP TABLE IF EXISTS rbac_role_permissions;
         DROP TABLE IF EXISTS rbac_roles;
         DROP TABLE IF EXISTS operators;
         DROP TABLE IF EXISTS familiars;",
    )
    .map_err(|e| e.to_string())?;

    // 9. Record a migration.report audit entry when upgrading non-empty authority state.
    if migrated_operators > 0
        || migrated_familiars > 0
        || migrated_pacts > 0
        || !skipped_widening_rbac_rows.is_empty()
        || !dropped_non_operator_rbac_bindings.is_empty()
    {
        audit::append_audit_tx(
            tx,
            key,
            "system:migration",
            "migration.report",
            "schema:17",
            "ok",
            &json!({
                "migration": 17,
                "migrated_operators": migrated_operators,
                "migrated_familiars": migrated_familiars,
                "migrated_pacts": migrated_pacts,
                "skipped_widening_rbac_rows": skipped_widening_rbac_rows,
                "dropped_non_operator_rbac_bindings": dropped_non_operator_rbac_bindings,
            }),
        )
        .map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn create_core_meta(tx: &rusqlite::Transaction<'_>) -> Result<(), String> {
    tx.execute_batch("CREATE TABLE IF NOT EXISTS core_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL)")
        .map_err(|e| e.to_string())
}

fn record_ritual_source_paths(tx: &rusqlite::Transaction<'_>) -> Result<(), String> {
    add_column(tx, "rituals", "source_path", "TEXT")
}

fn create_presence_counters_table(tx: &rusqlite::Transaction<'_>) -> Result<(), String> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS presence_counters (
            key_id TEXT PRIMARY KEY,
            last_counter INTEGER NOT NULL
        );",
    )
    .map_err(|e| e.to_string())
}

fn create_pool_draws_table(tx: &rusqlite::Transaction<'_>) -> Result<(), String> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS pool_draws (summon TEXT NOT NULL, pool TEXT NOT NULL, reserved INTEGER NOT NULL, at INTEGER NOT NULL, PRIMARY KEY (summon, pool));
         CREATE INDEX IF NOT EXISTS pool_draws_by_pool ON pool_draws(pool, at);",
    )
    .map_err(|e| e.to_string())
}

fn extend_pools_and_shadow_costs(tx: &rusqlite::Transaction<'_>) -> Result<(), String> {
    for (column, decl) in [
        ("cost_center", "TEXT"),
        ("owner", "TEXT"),
        ("ritual", "TEXT"),
        ("ritual_hash", "TEXT"),
        ("caller", "TEXT"),
        ("epitaph_hash", "TEXT"),
        ("shadow_cost_microusd", "INTEGER NOT NULL DEFAULT 0"),
    ] {
        add_column(tx, "pool_draws", column, decl)?;
    }
    add_column(tx, "summons", "shadow_cost_microusd", "INTEGER NOT NULL DEFAULT 0")?;
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS pool_kills (
            pool TEXT PRIMARY KEY,
            killed_at INTEGER NOT NULL,
            killed_by TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS pool_draws_by_cost_center ON pool_draws(cost_center, at);",
    )
    .map_err(|e| e.to_string())
}

fn add_pool_resources_and_watermarks(tx: &rusqlite::Transaction<'_>) -> Result<(), String> {
    for (column, decl) in [
        ("reserved_tokens", "INTEGER NOT NULL DEFAULT 0"),
        ("reserved_requests", "INTEGER NOT NULL DEFAULT 0"),
        ("reserved_time_ms", "INTEGER NOT NULL DEFAULT 0"),
    ] {
        add_column(tx, "pool_draws", column, decl)?;
    }
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS pool_watermarks (
            pool TEXT NOT NULL,
            dimension TEXT NOT NULL,
            threshold INTEGER NOT NULL,
            at INTEGER NOT NULL,
            summon TEXT NOT NULL,
            used INTEGER NOT NULL,
            budget INTEGER NOT NULL,
            PRIMARY KEY (pool, dimension, threshold, at)
        );
        CREATE INDEX IF NOT EXISTS pool_watermarks_lookup
            ON pool_watermarks(pool, dimension, threshold, at);",
    )
    .map_err(|e| e.to_string())
}

/// One row per effaced ritual version, so its number is never reused.
fn create_ritual_removals_table(tx: &rusqlite::Transaction<'_>) -> Result<(), String> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS ritual_removals (
            name TEXT NOT NULL, version INTEGER NOT NULL, hash TEXT NOT NULL,
            removed INTEGER NOT NULL, PRIMARY KEY (name, version));",
    )
    .map_err(|e| e.to_string())
}

/// An owner's correction of a denied petition: `{step, fields, by, at}`.
fn record_petition_corrections(tx: &rusqlite::Transaction<'_>) -> Result<(), String> {
    add_column(tx, "petitions", "correction", "TEXT")
}

fn initialize_schema(tx: &rusqlite::Transaction<'_>) -> Result<(), String> {
    tx.execute_batch(SCHEMA).map_err(|e| e.to_string())?;
    Store::bind_legacy_grants(tx).map_err(|e| e.to_string())?;
    tx.execute_batch(jobs::SCHEMA).map_err(|e| e.to_string())?;
    add_column(tx, "petitions", "authority", "TEXT")?;
    add_column(tx, "petitions", "digest", "TEXT")?;
    add_column(tx, "petitions", "unbound", "INTEGER NOT NULL DEFAULT 0")?;
    add_column(tx, "summons", "familiar", "TEXT")?;
    // Petitions filed by a run under a pact; the caller may also decide them.
    for (column, decl) in [
        ("pact", "TEXT"),
        ("pact_call", "INTEGER"),
        ("needs_caller", "INTEGER NOT NULL DEFAULT 0"),
        ("needs_callee", "INTEGER NOT NULL DEFAULT 1"),
        ("caller_decision", "TEXT"),
        ("callee_decision", "TEXT"),
        ("expires", "INTEGER"),
    ] {
        add_column(tx, "petitions", column, decl)?;
    }
    migrate_principals(tx)?;
    add_column(tx, "familiars", "expires_at", "INTEGER")?;
    // Baselines recorded before assays were isolated ran live.
    add_column(tx, "baselines", "mode", "TEXT NOT NULL DEFAULT 'live'")?;
    // The touchstone {name, version, hash} a baseline's expectations came from.
    add_column(tx, "baselines", "touchstone", "TEXT")?;
    add_column(tx, "summons", "cost_microusd", "INTEGER")?;
    add_column(tx, "sessions", "used_cost_microusd", "INTEGER NOT NULL DEFAULT 0")?;
    add_column(tx, "sessions", "owner", "TEXT NOT NULL DEFAULT 'local:owner'")?;
    add_column(tx, "sessions", "usage_unknown", "INTEGER NOT NULL DEFAULT 0")?;
    add_column(tx, "sessions", "cost_unknown", "INTEGER NOT NULL DEFAULT 0")?;
    add_column(tx, "pact_outbox", "actor", "TEXT")?;
    add_column(tx, "petitions", "decided_by", "TEXT")?;
    add_column(tx, "petitions", "evidence_digests", "TEXT")?;
    add_column(tx, "petitions", "sealed_arguments", "TEXT")?;
    add_column(tx, "petitions", "sealed_evidence_digests", "TEXT")?;
    add_column(tx, "petitions", "sealed_verify", "TEXT")?;
    add_column(tx, "petitions", "sealed_digest", "TEXT")?;
    add_column(tx, "operators", "parent", "TEXT")?;
    add_column(tx, "familiars", "owner", "TEXT")?;
    Ok(())
}

fn create_cantrips_tables(tx: &rusqlite::Transaction<'_>) -> Result<(), String> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS cantrips (
           owner TEXT NOT NULL,
           name TEXT NOT NULL,
           hash TEXT NOT NULL,
           source TEXT NOT NULL,
           def TEXT NOT NULL,
           description TEXT NOT NULL DEFAULT '',
           created INTEGER NOT NULL,
           PRIMARY KEY (owner, name)
         );",
    )
    .map_err(|e| e.to_string())
}

fn add_proposal_revision_columns(tx: &rusqlite::Transaction<'_>) -> Result<(), String> {
    add_column(tx, "ritual_proposals", "revises_version", "INTEGER")?;
    add_column(tx, "ritual_proposals", "revises_hash", "TEXT")?;
    add_column(tx, "ritual_proposals", "accepted_version", "INTEGER")?;
    Ok(())
}

fn record_assay_dataset_metadata(tx: &rusqlite::Transaction<'_>) -> Result<(), String> {
    add_column(tx, "assay_trials", "fingerprint", "TEXT")?;
    add_column(tx, "assay_trials", "drift", "TEXT")
}

fn create_possessions_table(tx: &rusqlite::Transaction<'_>) -> Result<(), String> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS possessions (
            id TEXT PRIMARY KEY,
            familiar TEXT NOT NULL,
            os_user TEXT NOT NULL,
            argv_json TEXT NOT NULL,
            unisolated INTEGER NOT NULL DEFAULT 0,
            pid INTEGER NOT NULL,
            started_ms INTEGER NOT NULL,
            ended_ms INTEGER,
            exit_code INTEGER,
            signal INTEGER
        );",
    )
    .map_err(|e| e.to_string())
}

fn record_pact_tool_usage(tx: &rusqlite::Transaction<'_>) -> Result<(), String> {
    add_column(tx, "summons", "tool_calls", "INTEGER")
}

/// Earlier builds called familiars "principals", then "patrons": carry their
/// tables, run attribution and key folders forward. Idempotent.
fn migrate_principals(db: &rusqlite::Transaction<'_>) -> Result<(), String> {
    let err = |e: rusqlite::Error| e.to_string();
    for old in ["principals", "patrons"] {
        let has_table: bool = db
            .query_row("SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name=?1", params![old], |r| r.get::<_, i64>(0))
            .map_err(err)?
            > 0;
        if has_table {
            // Skip the Phase 2 unified `principals` table (which has `scope_json`),
            // while still migrating or failing cleanly on ancient pre-familiar tables.
            if old == "principals" {
                let has_scope_json: bool = {
                    let mut q = db.prepare("PRAGMA table_info(principals)").map_err(err)?;
                    let names = q.query_map([], |r| r.get::<_, String>(1)).map_err(err)?;
                    names.collect::<Result<Vec<_>, _>>().map_err(err)?.iter().any(|c| c == "scope_json")
                };
                if has_scope_json {
                    continue;
                }
            }
            db.execute_batch(&format!(
                "INSERT OR IGNORE INTO familiars (name, kind, key, key_id, created, revoked, allowed)
                   SELECT name, kind, key, key_id, created, revoked, allowed FROM {old};
                 DROP TABLE {old};"
            ))
            .map_err(err)?;
        }
    }
    let columns: Vec<String> = {
        let mut q = db.prepare("PRAGMA table_info(summons)").map_err(err)?;
        let names = q.query_map([], |r| r.get::<_, String>(1)).map_err(err)?;
        names.collect::<Result<Vec<_>, _>>().map_err(err)?
    };
    for old in ["principal", "patron"] {
        if columns.iter().any(|c| c == old) {
            db.execute_batch(&format!(
                "UPDATE summons SET familiar = REPLACE({old}, '{old}:', 'familiar:')
                   WHERE familiar IS NULL AND {old} IS NOT NULL;
                 ALTER TABLE summons DROP COLUMN {old};"
            ))
            .map_err(err)?;
        }
    }
    Ok(())
}

pub(super) fn migrate_principal_key_folders(paths: &Paths) -> Result<(), String> {
    let new = paths.config.join("familiars");
    for old in ["principals", "patrons"] {
        let old = paths.config.join(old);
        if old.is_dir() && !new.exists() {
            std::fs::rename(&old, &new).map_err(|e| format!("cannot move {} to {}: {e}", old.display(), new.display()))?;
        }
    }
    Ok(())
}

#[derive(Default)]
pub(super) struct MigrationStepUsage {
    pub(super) unconditional_holds: usize,
    pub(super) conditional_holds: usize,
    pub(super) unheld: usize,
    pub(super) open_targets: usize,
}

pub(super) fn collect_migration_usage(
    tx: &rusqlite::Transaction<'_>,
    steps: &[ritual::Step],
    depth: u32,
    visiting: &mut HashSet<(String, Option<u32>)>,
    out: &mut std::collections::BTreeMap<(String, String), MigrationStepUsage>,
    unresolved_child: &mut bool,
) -> Result<(), String> {
    const MAX_MIGRATION_DEPTH: u32 = 32;
    for s in steps {
        if let Some(op) = &s.operation {
            if let Some((r, a)) = op.split_once('.') {
                let entry = out.entry((r.to_string(), a.to_string())).or_default();
                match &s.hold {
                    Some(Value::Bool(true)) => entry.unconditional_holds += 1,
                    None | Some(Value::Bool(false)) => entry.unheld += 1,
                    Some(_) => entry.conditional_holds += 1,
                }
                if s.open_target {
                    entry.open_targets += 1;
                }
            }
        }
        if let Some(v) = &s.verify {
            if let Some((r, a)) = v.observe.split_once('.') {
                out.entry((r.to_string(), a.to_string())).or_default().unheld += 1;
            }
        }
        if let Some(child_name) = &s.ritual {
            let key = (child_name.clone(), s.version);
            if depth >= MAX_MIGRATION_DEPTH || visiting.contains(&key) {
                *unresolved_child = true;
            } else {
                match Store::ritual_in(tx, child_name, s.version) {
                    Ok(Some((_, _, child_def))) => {
                        visiting.insert(key.clone());
                        collect_migration_usage(
                            tx,
                            &child_def.steps,
                            depth + 1,
                            visiting,
                            out,
                            unresolved_child,
                        )?;
                        collect_migration_usage(
                            tx,
                            &child_def.finally,
                            depth + 1,
                            visiting,
                            out,
                            unresolved_child,
                        )?;
                        visiting.remove(&key);
                    }
                    Ok(None) | Err(_) => {
                        *unresolved_child = true;
                    }
                }
            }
        }
        for sub in s.child_blocks() {
            collect_migration_usage(tx, sub, depth, visiting, out, unresolved_child)?;
        }
    }
    Ok(())
}
