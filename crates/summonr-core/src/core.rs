//! The persistent core. It owns every summon; the CLI and the observer are
//! thin clients of its socket. Closing a client never stops work.

pub mod agent_socket;
mod actuarial;
mod apert;
mod assays;
mod attune;
pub mod audit;
mod cantrips;
mod chancery;
mod drills;
mod dataset;
mod foqa;
mod immunity;
mod inoculation;
mod sandbox;
mod experiments;
mod job_service;
mod petitions;
pub use petitions::{check_held_dispatch_integrity, petition_approval_digest, HELD_DISPATCH_VERIFIERS};
pub mod petition_brief;
pub mod arbitration;
pub mod finish_gate;
mod possessions;
mod pools;
mod presence;
pub mod principal;
mod proposals;
mod transmutation;
mod epitaphs;
mod familiars;
mod operators;
pub mod org;
mod signed;
pub mod witness;
pub mod pacts;
mod reliquary;
mod rites;
mod sessions;
mod grants;
mod inscribe;
mod resolve;
mod server;
mod storage;

use crate::backend;
use crate::exec::{Finished, Meter, Run};
use crate::jobs;
use crate::outcome::Outcome;
use crate::reagent;
use crate::records::{Petition, PetitionState};
use crate::requests::{self, decode};
use crate::ritual::{self, Effect, Mana, Grant, Requirement, Ritual};
use crate::rpc::{read_frame, write_frame, RpcErr};
use crate::store::Store;
use crate::util::{new_id, now_ms, sha256_hex, Config, Paths};
use rusqlite::{params, Connection, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

struct InlineContract {
    def: Ritual,
    effects: Vec<Effect>,
    return_types: BTreeMap<String, String>,
    warnings: Vec<String>,
}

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


// Queries over a run's tree of summons. The tree is walked first (by
// idx_summons_parent), then each summon's rows by their own index; a
// CROSS JOIN fixes that order, or SQLite may scan every event instead.
pub(crate) const TREE_EFFECTS_SQL: &str = "WITH RECURSIVE tree(id) AS (SELECT id FROM summons WHERE id=?1 UNION ALL SELECT s.id FROM summons s JOIN tree t ON s.parent=t.id) SELECT e.kind,e.data FROM tree t CROSS JOIN events e ON e.summon=t.id WHERE e.kind IN ('op','held','check.failed') AND NOT (e.kind='op' AND json_extract(e.data,'$.effect')='pure') ORDER BY e.ts,e.seq";
pub(crate) const TREE_PETITIONS_SQL: &str = "WITH RECURSIVE tree(id) AS (SELECT id FROM summons WHERE id=?1 UNION ALL SELECT s.id FROM summons s JOIN tree t ON s.parent=t.id) SELECT p.id,p.status,p.operation FROM tree t CROSS JOIN petitions p ON p.summon=t.id ORDER BY p.created";
pub(crate) const TREE_EACH_FAILED_SQL: &str = "WITH RECURSIVE tree(id) AS (SELECT id FROM summons WHERE id=?1 UNION ALL SELECT s.id FROM summons s JOIN tree t ON s.parent=t.id) SELECT s.id, s.ritual, e.text FROM tree t CROSS JOIN events e ON e.summon=t.id JOIN summons s ON s.id=e.summon WHERE e.kind='each.failed' ORDER BY e.ts, e.seq";

/// Watch a client connection while a request it sent is being served. If
/// the client goes away (it was killed, or its terminal closed) before
/// `done` is set, call `on_drop` once. Peeks on a duplicate of the socket
/// without consuming anything, so the reply can still be written.
pub(crate) fn watch_for_drop(
    stream: &std::os::unix::net::UnixStream,
    done: Arc<AtomicBool>,
    on_drop: impl FnOnce() + Send + 'static,
) -> std::io::Result<std::thread::JoinHandle<()>> {
    use std::os::unix::io::AsRawFd;
    let watched = stream.try_clone()?;
    Ok(std::thread::spawn(move || loop {
        if done.load(Ordering::SeqCst) {
            return;
        }
        let mut byte = [0u8; 1];
        // SAFETY: `watched` owns the descriptor for the whole loop.
        let n = unsafe {
            libc::recv(watched.as_raw_fd(), byte.as_mut_ptr().cast(), 1, libc::MSG_PEEK | libc::MSG_DONTWAIT)
        };
        let gone = n == 0
            || (n < 0 && !matches!(std::io::Error::last_os_error().kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted));
        if gone && !done.load(Ordering::SeqCst) {
            on_drop();
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }))
}

/// A run's descendants (each row with `parent`, in start order) arranged
/// depth first under `root`, each with its `depth` (1 for direct children).
fn depth_first(root: &str, rows: Vec<Value>) -> Vec<Value> {
    let mut by_parent: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    for r in rows {
        let parent = r["parent"].as_str().unwrap_or_default().to_string();
        by_parent.entry(parent).or_default().push(r);
    }
    fn place(id: &str, depth: u64, by_parent: &mut BTreeMap<String, Vec<Value>>, out: &mut Vec<Value>) {
        for mut r in by_parent.remove(id).unwrap_or_default() {
            r["depth"] = json!(depth);
            let child = r["id"].as_str().unwrap_or_default().to_string();
            out.push(r);
            place(&child, depth + 1, by_parent, out);
        }
    }
    let mut out = Vec::new();
    place(root, 1, &mut by_parent, &mut out);
    out
}

/// The `summonr allow` command that grants one missing atom.
/// Group grants that share `(reagent, on, into)` into a single `summonr allow ... --select a,b,c`
/// command, preserving first-seen order and deduplicating actions.
fn group_allow_commands(ritual: &str, grants: &[Grant]) -> Vec<String> {
    type Key<'a> = (&'a str, &'a BTreeMap<String, String>, &'a BTreeMap<String, String>);
    let mut order: Vec<Key<'_>> = Vec::new();
    let mut actions: Vec<Vec<&str>> = Vec::new();
    for g in grants {
        let key: Key<'_> = (g.reagent.as_str(), &g.on, &g.into);
        if let Some(idx) = order.iter().position(|k| k == &key) {
            if !actions[idx].contains(&g.action.as_str()) {
                actions[idx].push(g.action.as_str());
            }
        } else {
            order.push(key);
            actions.push(vec![g.action.as_str()]);
        }
    }
    order
        .into_iter()
        .zip(actions)
        .map(|((reagent, on, into), acts)| {
            let mut c = format!("summonr allow {ritual} --from {reagent} --select {}", acts.join(","));
            for (k, v) in on {
                c.push_str(&format!(" --on {k}={v}"));
            }
            for (k, v) in into {
                c.push_str(&format!(" --into {k}={v}"));
            }
            c
        })
        .collect()
}

pub(crate) enum FenceAcquire {
    Proceed { fence_key: String },
    Cached { output: Value, evidence: crate::records::Evidence },
    Blocked { reason: String },
}

struct EventSub {
    fd: std::os::fd::RawFd,
    summon: Option<String>,
    slim: bool,
    tx: std::sync::mpsc::SyncSender<Value>,
}

/// How many events may wait for one subscriber. A subscriber that falls
/// this far behind is dropped; it can subscribe again from where it was.
const EVENT_SUB_QUEUE: usize = 1024;

/// Service supervisor managing this core process (detected at startup).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Supervisor {
    pub kind: String,
    pub unit: String,
    pub user_unit: bool,
}

impl Supervisor {
    pub(crate) fn is_systemd(&self) -> bool {
        self.kind == "systemd"
    }

    pub(crate) fn short_unit(&self) -> &str {
        self.unit.strip_suffix(".service").unwrap_or(&self.unit)
    }

    pub(crate) fn restart_command(&self) -> String {
        if self.user_unit {
            format!("systemctl --user restart {}", self.short_unit())
        } else {
            format!("sudo systemctl restart {}", self.short_unit())
        }
    }

    pub(crate) fn stop_command(&self) -> String {
        if self.user_unit {
            format!("systemctl --user stop {}", self.short_unit())
        } else {
            format!("sudo systemctl stop {}", self.short_unit())
        }
    }

    pub(crate) fn to_json(&self) -> Value {
        if self.is_systemd() {
            json!({
                "kind": self.kind,
                "unit": self.unit,
                "user_unit": self.user_unit,
                "restart_command": self.restart_command(),
                "stop_command": self.stop_command(),
            })
        } else {
            json!({
                "kind": self.kind,
                "unit": self.unit,
            })
        }
    }
}

/// Inspect the leaf cgroup segment of `/proc/self/cgroup`.
/// Returns `(leaf, is_service, user_unit)`:
/// - Only the leaf segment is checked (never ancestor slices or `user@UID.service`).
/// - `user@<uid>.service` manager cgroups are never treated as a supervised service unit.
fn parse_cgroup_leaf(cgroup: &str) -> Option<(String, bool, bool)> {
    for line in cgroup.lines() {
        let Some(path) = line.splitn(3, ':').nth(2) else {
            continue;
        };
        let trimmed = path.trim_end_matches('/');
        let Some(leaf) = trimmed.rsplit('/').next().filter(|s| !s.is_empty()) else {
            continue;
        };
        let is_user_manager = leaf.starts_with("user@") && leaf.ends_with(".service");
        let is_service = leaf.ends_with(".service") && !is_user_manager;
        let user_unit = trimmed.contains("/user@");
        return Some((leaf.to_string(), is_service, user_unit));
    }
    None
}

/// True when `ppid` is the systemd manager that directly started this service
/// unit: PID 1 for system units, or a `systemd --user` manager process for user
/// units.
fn is_unit_main_process(
    ppid: u32,
    user_unit: bool,
    parent_comm: Option<&str>,
    parent_cgroup: Option<&str>,
) -> bool {
    if !user_unit {
        ppid == 1
    } else {
        parent_comm.is_some_and(|c| c.trim() == "systemd")
            && parent_cgroup.is_some_and(|cg| cg.contains("/user@"))
    }
}

fn detect_supervisor_from(
    invocation_id: Option<&str>,
    notify_socket: Option<&str>,
    cgroup: Option<&str>,
    ppid: u32,
    parent_comm: Option<&str>,
    parent_cgroup: Option<&str>,
) -> Option<Supervisor> {
    let has_invocation = invocation_id.is_some_and(|s| !s.trim().is_empty());
    let has_notify = notify_socket.is_some_and(|s| !s.trim().is_empty());
    if !has_invocation && !has_notify {
        return None;
    }
    match cgroup.and_then(parse_cgroup_leaf) {
        Some((leaf, true, user_unit))
            if has_invocation && is_unit_main_process(ppid, user_unit, parent_comm, parent_cgroup) =>
        {
            Some(Supervisor {
                kind: "systemd".into(),
                unit: leaf,
                user_unit,
            })
        }
        Some((leaf, _, user_unit)) => Some(Supervisor {
            kind: "unknown".into(),
            unit: leaf,
            user_unit,
        }),
        None => Some(Supervisor {
            kind: "unknown".into(),
            unit: "unknown".into(),
            user_unit: false,
        }),
    }
}

fn detect_supervisor() -> Option<Supervisor> {
    let invocation_id = std::env::var("INVOCATION_ID").ok();
    let notify_socket = std::env::var("NOTIFY_SOCKET").ok();
    let cgroup = std::fs::read_to_string("/proc/self/cgroup").ok();
    let ppid = std::os::unix::process::parent_id();
    let parent_comm = std::fs::read_to_string(format!("/proc/{ppid}/comm")).ok();
    let parent_cgroup = std::fs::read_to_string(format!("/proc/{ppid}/cgroup")).ok();
    detect_supervisor_from(
        invocation_id.as_deref(),
        notify_socket.as_deref(),
        cgroup.as_deref(),
        ppid,
        parent_comm.as_deref(),
        parent_cgroup.as_deref(),
    )
}

/// Maximum number of open `O_PATH` file descriptors retained in `PinTable` at once.
/// When exceeded, oldest petitions' fds are evicted (persisted inode metadata still guards `permit`).
pub(crate) const MAX_PIN_FDS: usize = 256;

#[derive(Default)]
struct PinTableInner {
    pins: HashMap<String, HashMap<String, std::fs::File>>,
    order: std::collections::VecDeque<String>,
    total_fds: usize,
}

/// Bounded in-memory table of `O_PATH` file descriptors pinning read-evidence files
/// for pending petitions (cleaned up on decide, expire, cancel, or shutdown).
#[derive(Default)]
pub(crate) struct PinTable {
    inner: Mutex<PinTableInner>,
}

impl PinTable {
    pub(crate) fn insert(&self, petition_id: &str, fds: HashMap<String, std::fs::File>) {
        if fds.is_empty() {
            return;
        }
        let mut inner = self.inner.lock().unwrap();
        if let Some(old) = inner.pins.remove(petition_id) {
            inner.total_fds = inner.total_fds.saturating_sub(old.len());
            inner.order.retain(|id| id != petition_id);
        }
        // Cap a single petition's FDs to MAX_PIN_FDS (drop excess cleanly; metadata pin still enforces S3).
        let mut fds = fds;
        if fds.len() > MAX_PIN_FDS {
            let mut bounded = HashMap::with_capacity(MAX_PIN_FDS);
            for (k, v) in fds.into_iter().take(MAX_PIN_FDS) {
                bounded.insert(k, v);
            }
            fds = bounded;
        }
        while inner.total_fds + fds.len() > MAX_PIN_FDS {
            let Some(oldest) = inner.order.pop_front() else {
                break;
            };
            if let Some(evicted) = inner.pins.remove(&oldest) {
                inner.total_fds = inner.total_fds.saturating_sub(evicted.len());
            }
        }
        inner.total_fds += fds.len();
        inner.pins.insert(petition_id.to_string(), fds);
        inner.order.push_back(petition_id.to_string());
    }

    pub(crate) fn verify_opath(
        &self,
        petition_id: &str,
        path: &str,
        expected: &crate::file_reagent::FileIdentity,
    ) -> Option<bool> {
        let guard = self.inner.lock().unwrap();
        let fd = guard.pins.get(petition_id)?.get(path)?;
        Some(crate::file_reagent::verify_opath_pin(fd, expected))
    }

    pub(crate) fn remove(&self, petition_id: &str) {
        let mut inner = self.inner.lock().unwrap();
        if let Some(old) = inner.pins.remove(petition_id) {
            inner.total_fds = inner.total_fds.saturating_sub(old.len());
            inner.order.retain(|id| id != petition_id);
        }
    }

    pub(crate) fn clear(&self) {
        let mut inner = self.inner.lock().unwrap();
        inner.pins.clear();
        inner.order.clear();
        inner.total_fds = 0;
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.inner.lock().unwrap().pins.len()
    }

    #[cfg(test)]
    pub(crate) fn fd_count(&self) -> usize {
        self.inner.lock().unwrap().total_fds
    }
}

pub struct Core {
    /// This core's identity. It signs replies now and, later, receipts.
    pub(crate) key: crate::keys::Keypair,
    /// Why the last signed request was refused (the caller sees a generic error).
    pub(crate) last_refusal: Mutex<Option<String>>,
    /// Rate limiter for unauthenticated signed-request refusal audit/stderr logs.
    pub(crate) refusal_limiter: Mutex<signed::RefusalLimiter>,
    #[cfg(test)]
    pub(super) dispatch_principals: Mutex<Vec<(String, Option<principal::PrincipalId>)>>,
    /// One witness submission at a time from this core, so two never race.
    pub(crate) witnessing: Mutex<()>,
    attuning: Mutex<()>,
    pub db: crate::store::Store,
    pub paths: Paths,
    pub cfg: Config,
    /// Top-level summon id -> cancellation flag shared with its descendants.
    pub active: Mutex<HashMap<String, Arc<AtomicBool>>>,
    session_locks: Mutex<HashMap<String, std::sync::Weak<Mutex<()>>>>,
    pub stop: AtomicBool,
    _ownership: std::fs::File,
    storage_error: Mutex<Option<String>>,
    saved_ritual_warning: Mutex<Option<String>>,
    admission: Mutex<()>,
    event_subs: Mutex<Vec<EventSub>>,
    resolved_agents: Option<Arc<agent_socket::ResolvedAgents>>,
    presence_policy_source: Mutex<crate::presence::PolicySource>,
    presence_challenges: Mutex<HashMap<String, presence::PendingChallenge>>,
    supervisor: Mutex<Option<Supervisor>>,
    principal_cache: Mutex<principal::PrincipalCache>,
    pub(crate) pin_table: PinTable,
}

pub use requests::Invoke as Spec;

pub struct Resolved {
    /// Who asked: empty for the owner, `agent`, or `familiar:NAME`.
    /// Retained for display and cassettes; authority uses `principal`.
    pub caller: String,
    pub(crate) principal: principal::PrincipalId,
    /// Original run's recorded principal for `revive`/`recast`, if any.
    pub(crate) on_behalf: Option<principal::PrincipalId>,
    pub def: Ritual,
    pub version: u32,
    pub hash: String,
    pub inputs: Value,
    pub model: Option<String>,
    pub settings: BTreeMap<String, Value>,
    pub grants: Vec<Grant>,
    pub missing: Vec<Grant>,
    pub paused_grants: Vec<Grant>,
    pub effects: Vec<Effect>,
    pub warnings: Vec<String>,
    pub refuse: Option<String>,
}

#[derive(Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct AssaySet {
    pub assay_set: String,
    #[serde(default)]
    pub min_cases: Option<usize>,
    #[serde(default)]
    pub tolerances: Tolerances,
    /// A saved pure ritual that computes each case's expected result.
    #[serde(default)]
    pub touchstone: Option<String>,
    pub cases: Vec<Case>,
}

#[derive(Deserialize, Clone, Default)]
#[serde(deny_unknown_fields)]
pub struct Tolerances {
    pub accuracy_drop: Option<f64>,
    pub abstention_rise: Option<f64>,
}

#[derive(Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct Case {
    pub id: String,
    pub inputs: Map<String, Value>,
    #[serde(default)]
    pub expect: Map<String, Value>,
    /// What the ritual answered when this case was gleaned from a real run.
    /// Informational only; it is never used for scoring.
    #[serde(default)]
    #[allow(dead_code)]
    pub observed: Option<Value>,
    #[serde(default)]
    #[allow(dead_code)]
    pub source: Option<Value>,
}

fn is_path(target: &str) -> bool {
    target.contains('/')
        || target.ends_with(".yaml")
        || target.ends_with(".yml")
        || target.ends_with(".json")
        || target.ends_with(".py")
}

fn grant_definition_diff(previous: Option<&Ritual>, current: &Ritual) -> Vec<Value> {
    fn review_definition(def: &Ritual) -> Value {
        let mut value = json!(def);
        if let Some(bindings) = value["bindings"].as_object_mut() {
            for binding in bindings.values_mut().filter_map(Value::as_object_mut) {
                // Show fingerprints without copying bound documents into the review.
                if let Some(Value::String(content)) = binding.remove("content") {
                    let fingerprint = json!(sha256_hex(content.as_bytes()));
                    if binding.get("hash") != Some(&fingerprint) {
                        binding.insert("content_sha256".into(), fingerprint);
                    }
                }
            }
        }
        value
    }

    fn changes(path: &str, before: Option<&Value>, after: Option<&Value>, out: &mut Vec<Value>) {
        if before == after {
            return;
        }
        match (before, after) {
            (Some(Value::Object(left)), Some(Value::Object(right))) => {
                for key in left.keys().chain(right.keys()).collect::<BTreeSet<_>>() {
                    let escaped = key.replace('~', "~0").replace('/', "~1");
                    changes(&format!("{path}/{escaped}"), left.get(key), right.get(key), out);
                }
            }
            (Some(Value::Array(left)), Some(Value::Array(right))) => {
                for i in 0..left.len().max(right.len()) {
                    changes(&format!("{path}/{i}"), left.get(i), right.get(i), out);
                }
            }
            _ => out.push(json!({
                "path": path, "before": before, "after": after,
                "kind": match (before, after) {
                    (None, _) => "added",
                    (_, None) => "removed",
                    _ => "changed",
                },
            })),
        }
    }

    let mut diff = Vec::new();
    if let Some(previous) = previous {
        changes("", Some(&review_definition(previous)), Some(&review_definition(current)), &mut diff);
    }
    diff
}

fn pinned_work_warnings(pins: &Value) -> impl Iterator<Item = String> + '_ {
    let jobs = pins["jobs"].as_array().into_iter().flatten().map(|job| format!(
        "Job `{}` remains pinned to ritual version {}.",
        job["job"].as_str().unwrap_or_default(), job["version"],
    ));
    let rites = pins["rite_steps"].as_array().into_iter().flatten().map(|step| format!(
        "Rite `{}` step `{}` remains pinned to ritual version {}.",
        step["rite"].as_str().unwrap_or_default(), step["stage"].as_str().unwrap_or_default(),
        step["version"],
    ));
    jobs.chain(rites)
}

/// A missing or unreadable cassette is not found (3); one that does not
/// parse is invalid (2).
fn cassette_error(e: crate::cassette::LoadError) -> RpcErr {
    match e {
        crate::cassette::LoadError::Unreadable(m) => RpcErr::not_found(m),
        crate::cassette::LoadError::Invalid(m) => RpcErr::invalid(m),
    }
}

pub(crate) fn setting_value(s: &str) -> Value {
    serde_json::from_str(s).unwrap_or_else(|_| Value::String(s.to_string()))
}

use crate::store::{error as storage_error, json_value as parse_json};

/// Wilson score interval for a proportion, as (low, high).
fn wilson(correct: usize, n: usize) -> (f64, f64) {
    if n == 0 {
        return (0.0, 1.0);
    }
    let (p, n, z) = (correct as f64 / n as f64, n as f64, 1.96);
    let denom = 1.0 + z * z / n;
    let center = (p + z * z / (2.0 * n)) / denom;
    let half = z * (p * (1.0 - p) / n + z * z / (4.0 * n * n)).sqrt() / denom;
    ((center - half).max(0.0), (center + half).min(1.0))
}

impl Core {
    pub fn open(paths: Paths) -> Result<Arc<Core>, String> {
        Self::open_inner(paths, false)
    }

    pub fn open_mcp(paths: Paths) -> Result<Arc<Core>, String> {
        Self::open_inner(paths, true)
    }

    fn open_inner(paths: Paths, mcp: bool) -> Result<Arc<Core>, String> {
        let mut tightened = Vec::new();
        for d in [&paths.runtime, &paths.state, &paths.config] {
            if crate::util::ensure_private_dir(d)? {
                tightened.push(d.display().to_string());
            }
        }
        // Ownership precedes database recovery. A second core must never mutate live work.
        let ownership = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .mode(0o600)
            .open(paths.state.join("core.lock"))
            .map_err(|e| e.to_string())?;
        // A child process started by another thread holds a copy of a closed
        // core's lock until it execs, so a reopen may briefly find it taken.
        // A live core holds it for good; wait a moment before deciding.
        let mut locked = false;
        for _ in 0..25 {
            if unsafe { libc::flock(ownership.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
                locked = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        if !locked {
            return Err("another core owns this state directory".into());
        }
        if mcp {
            check_mcp_start_version(&paths, env!("CARGO_PKG_VERSION")).map_err(|e| e.message)?;
        }
        let cfg = crate::util::load_config(&paths)?;
        let db_path = paths.db();
        if !db_path.exists() {
            let _ = std::fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(&db_path);
        }
        let mut db = Connection::open(&db_path)
            .map_err(|e| format!("cannot open the state database: {e}"))?;
        db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL;")
            .map_err(|e| startup_recovery(format!("cannot initialize state database: {e}")))?;
        let key = load_or_create_core_key(&paths)?;
        migrate_schema(&mut db, &key, &cfg)?;
        db.execute(
            "INSERT INTO core_meta (key, value) VALUES ('last_written_version', ?1)
             ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            [env!("CARGO_PKG_VERSION")],
        ).map_err(|e| format!("cannot record the database writer version: {e}"))?;
        for suffix in ["", "-wal", "-shm"] {
            let f = PathBuf::from(format!("{}{suffix}", db_path.display()));
            if crate::util::tighten_private_file(&f)? {
                tightened.push(f.display().to_string());
            }
        }
        if !tightened.is_empty() {
            eprintln!(
                "summonr core: tightened permissions to owner-only on {}",
                tightened.join(", ")
            );
        }
        migrate_principal_key_folders(&paths).map_err(startup_recovery)?;
        jobs::recover(&mut db).map_err(|e| e.message)?;
        // Work that was running when a previous core died cannot be shown as
        // done; its completion is unknown.
        let lost: Vec<String> = {
            // Deepest first, so a child is sealed before the parent that lists it.
            let mut st = db
                .prepare(
                    "WITH RECURSIVE up(id, anc, depth) AS (
                       SELECT id, parent, 0 FROM summons WHERE status != 'ended'
                       UNION ALL SELECT up.id, s.parent, up.depth + 1 FROM up JOIN summons s ON s.id = up.anc
                         WHERE up.anc IS NOT NULL AND up.depth < 64)
                     SELECT id FROM up GROUP BY id ORDER BY MAX(depth) DESC, id",
                )
                .map_err(|e| e.to_string())?;
            let rows = st
                .query_map([], |r| r.get::<_, String>(0))
                .map_err(|e| e.to_string())?;
            rows.collect::<Result<Vec<_>, _>>()
                .map_err(|e| e.to_string())?
        };
        let resolved_agents = match &cfg.agents {
            Some(agents_cfg) => Some(Arc::new(agent_socket::ResolvedAgents::resolve(
                agents_cfg,
                &paths,
                &db,
                &agent_socket::RealOs,
            )?)),
            None => None,
        };
        let saved_ritual_warning = Self::compute_saved_ritual_warning(&db, &cfg);
        if let Some(warning) = &saved_ritual_warning {
            use std::io::Write;
            if crate::rpc::open_core_log(&paths)
                .and_then(|mut log| writeln!(log, "summonr core: {warning}"))
                .is_err()
            {
                eprintln!("summonr core: {warning}");
            }
        }
        let core = Arc::new(Core {
            key,
            last_refusal: Mutex::new(None),
            refusal_limiter: Mutex::new(signed::RefusalLimiter::new()),
            #[cfg(test)]
            dispatch_principals: Mutex::new(Vec::new()),
            witnessing: Mutex::new(()),
            attuning: Mutex::new(()),
            session_locks: Mutex::new(HashMap::new()),
            db: crate::store::Store::new(db),
            paths,
            cfg,
            active: Mutex::new(HashMap::new()),
            stop: AtomicBool::new(false),
            _ownership: ownership,
            storage_error: Mutex::new(None),
            saved_ritual_warning: Mutex::new(saved_ritual_warning),
            admission: Mutex::new(()),
            event_subs: Mutex::new(Vec::new()),
            resolved_agents,
            presence_policy_source: Mutex::new(crate::presence::PolicySource::system()),
            presence_challenges: Mutex::new(HashMap::new()),
            supervisor: Mutex::new(detect_supervisor()),
            principal_cache: Mutex::new(principal::PrincipalCache::default()),
            pin_table: PinTable::default(),
        });
        for id in lost {
            // The end event, the ended row and the epitaph commit together, so
            // a second crash cannot leave an ended run without its epitaph.
            core.db
                .tx(|tx| {
                    core.seal_summon_end_tx(
                        tx,
                        &id,
                        "interrupted",
                        "interrupted: the core stopped while this summon was running",
                        &json!({"outcome": "interrupted"}),
                        Some("the core stopped while this summon was running; completion cannot be established"),
                        None,
                        || "local:core".to_string(),
                    )?;
                    Ok(())
                })
                .map_err(|e| e.message)?;
            // An interrupted run started for a pact call is delivered as failed.
            core.on_run_end(&id);
        }
        let unk_pets: Vec<String> = {
            let db = core.db.lock().unwrap();
            let mut q = db.prepare("SELECT id FROM petitions WHERE status='executing' AND pact IS NOT NULL").map_err(|e| e.to_string())?;
            let rows = q.query_map([], |r| r.get::<_, String>(0)).map_err(|e| e.to_string())?;
            rows.filter_map(Result::ok).collect()
        };
        core.db.lock().unwrap().execute(
            "UPDATE petitions SET status='unknown', result=?1 WHERE status='executing'",
            params![json!({"error":"core interrupted after claim; effect outcome unknown; reconcile before retry"}).to_string()],
        ).map_err(|e| e.to_string())?;
        core.recover_pact_admissions().map_err(|e| e.message)?;
        for id in unk_pets {
            let _ = core.settle_if_pact(&id);
        }
        core.storage_health().map_err(|e| e.message)?;
        core.verify_integrity_on_startup();
        if core.storage_health().is_ok() {
            core.anchor_config_on_boot();
        }
        Ok(core)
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

    pub(super) fn note_storage_error(&self, msg: String) {
        let mut fault = self.storage_error.lock().unwrap();
        if fault.is_none() {
            *fault = Some(msg);
        }
    }

    fn compute_saved_ritual_warning(db: &Connection, cfg: &Config) -> Option<String> {
        match Store::check_saved_rituals(db, cfg) {
            Ok((_, invalid)) if invalid.is_empty() => None,
            Ok((_, invalid)) => Some(format!(
                "{} saved rituals no longer validate; run `summonr inscribe --check-all`",
                invalid.len(),
            )),
            Err(error) => Some(format!("cannot check saved rituals: {}", error.message)),
        }
    }

    pub(super) fn refresh_saved_ritual_warning_in(&self, db: &Connection) {
        let warning = Self::compute_saved_ritual_warning(db, &self.cfg);
        *self.saved_ritual_warning.lock().unwrap() = warning;
    }

    fn persisted(&self, result: rusqlite::Result<usize>) {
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
    fn admit(&self) -> Result<(), RpcErr> {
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
    fn resolve_original_principal(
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

    /// Authorize `Act::ReadPath` (both lexically and after canonicalization),
    /// reject symlinks and non-regular files (such as FIFOs), and read a host
    /// file up to a bounded byte cap.
    pub(super) fn read_host_file(
        &self,
        who: &principal::PrincipalId,
        path: &Path,
    ) -> Result<String, RpcErr> {
        use std::io::Read;
        #[cfg(unix)]
        use std::os::unix::fs::OpenOptionsExt;

        const MAX_HOST_FILE_BYTES: u64 = 16 * 1024 * 1024;

        // Authorize the raw lexical path first so unauthorized callers cannot
        // probe filesystem existence or metadata.
        self.authorize(who, &principal::Act::ReadPath { path })?;

        let meta = std::fs::symlink_metadata(path)
            .map_err(|e| RpcErr::not_found(format!("cannot read {}: {e}", path.display())))?;
        if meta.file_type().is_symlink() {
            if let Ok(canon) = std::fs::canonicalize(path) {
                self.authorize(who, &principal::Act::ReadPath { path: &canon })?;
            }
            return Err(RpcErr::invalid(format!(
                "refusing to read symlink: {}",
                path.display()
            )));
        }
        if !meta.file_type().is_file() {
            return Err(RpcErr::invalid(format!(
                "refusing to read non-regular file: {}",
                path.display()
            )));
        }

        let canon = std::fs::canonicalize(path)
            .map_err(|e| RpcErr::not_found(format!("cannot read {}: {e}", path.display())))?;
        self.authorize(who, &principal::Act::ReadPath { path: &canon })?;

        let mut opts = std::fs::OpenOptions::new();
        opts.read(true);
        #[cfg(unix)]
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        let file = opts
            .open(&canon)
            .map_err(|e| RpcErr::not_found(format!("cannot read {}: {e}", path.display())))?;
        let fd_meta = file
            .metadata()
            .map_err(|e| RpcErr::not_found(format!("cannot read {}: {e}", path.display())))?;
        if !fd_meta.is_file() {
            return Err(RpcErr::invalid(format!(
                "refusing to read non-regular file: {}",
                path.display()
            )));
        }

        let mut buf = Vec::new();
        file.take(MAX_HOST_FILE_BYTES + 1)
            .read_to_end(&mut buf)
            .map_err(|e| RpcErr::not_found(format!("cannot read {}: {e}", path.display())))?;
        if buf.len() as u64 > MAX_HOST_FILE_BYTES {
            return Err(RpcErr::invalid(format!(
                "{} exceeds maximum host file size ({MAX_HOST_FILE_BYTES} bytes)",
                path.display()
            )));
        }
        String::from_utf8(buf)
            .map_err(|e| RpcErr::invalid(format!("{} is not valid UTF-8: {e}", path.display())))
    }

    /// Read a bounded regular host file without following symlinks or blocking on
    /// FIFOs/devices (used by offline verification paths without a `Core` instance).
    pub(crate) fn read_bounded_regular_file(
        path: &Path,
        max_bytes: u64,
    ) -> Result<String, RpcErr> {
        use std::io::Read;
        #[cfg(unix)]
        use std::os::unix::fs::OpenOptionsExt;

        let meta = std::fs::symlink_metadata(path)
            .map_err(|e| RpcErr::not_found(format!("cannot read {}: {e}", path.display())))?;
        if meta.file_type().is_symlink() {
            return Err(RpcErr::invalid(format!(
                "refusing to read symlink: {}",
                path.display()
            )));
        }
        if !meta.file_type().is_file() {
            return Err(RpcErr::invalid(format!(
                "refusing to read non-regular file: {}",
                path.display()
            )));
        }
        let mut opts = std::fs::OpenOptions::new();
        opts.read(true);
        #[cfg(unix)]
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        let file = opts
            .open(path)
            .map_err(|e| RpcErr::not_found(format!("cannot read {}: {e}", path.display())))?;
        let fd_meta = file
            .metadata()
            .map_err(|e| RpcErr::not_found(format!("cannot read {}: {e}", path.display())))?;
        if !fd_meta.is_file() {
            return Err(RpcErr::invalid(format!(
                "refusing to read non-regular file: {}",
                path.display()
            )));
        }
        let mut buf = Vec::new();
        file.take(max_bytes + 1)
            .read_to_end(&mut buf)
            .map_err(|e| RpcErr::not_found(format!("cannot read {}: {e}", path.display())))?;
        if buf.len() as u64 > max_bytes {
            return Err(RpcErr::invalid(format!(
                "{} exceeds maximum file size ({max_bytes} bytes)",
                path.display()
            )));
        }
        String::from_utf8(buf)
            .map_err(|e| RpcErr::invalid(format!("{} is not valid UTF-8: {e}", path.display())))
    }

    /// Shared setup for `revive` and `recast`: load and validate the prior root
    /// summon, resolve its original principal, re-resolve the ritual against its
    /// pinned hash, and authorize the run tree under the original principal.
    fn prepare_replay_run(
        &self,
        old_id: &str,
        verb: &str,
        require_recoverable_outcome: bool,
        model_override: Option<String>,
    ) -> Result<(Resolved, Option<String>), RpcErr> {
        self.storage_health()?;
        #[allow(clippy::type_complexity)]
        let row: Option<(
            Option<String>,
            String,
            i64,
            String,
            String,
            String,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
        )> = self
            .db
            .lock()
            .unwrap()
            .query_row(
                "SELECT parent, ritual, version, hash, inputs, status, outcome, essence, familiar, principal_id, on_behalf FROM summons WHERE id=?1",
                params![old_id],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                        r.get(7)?,
                        r.get(8)?,
                        r.get(9)?,
                        r.get(10)?,
                    ))
                },
            )
            .optional()?;
        let (parent, ritual, version, hash, inputs_raw, status, outcome, mana_raw, familiar, old_principal_id, old_on_behalf) =
            row.ok_or_else(|| RpcErr::not_found(format!("no summon `{old_id}`")))?;
        if parent.is_some() {
            return Err(RpcErr::invalid(format!("only a root summon can be {verb}")));
        }
        if status != "ended" {
            return Err(RpcErr::conflict(format!(
                "summon `{old_id}` is still running"
            )));
        }
        if require_recoverable_outcome
            && !matches!(
                outcome.as_deref(),
                Some("exhausted" | "cancelled" | "interrupted")
            )
        {
            return Err(RpcErr::conflict(format!(
                "summon `{old_id}` ended as {}; only exhausted, cancelled, or interrupted runs can be revived",
                outcome.as_deref().unwrap_or("ended")
            )));
        }
        let args: Map<String, Value> = serde_json::from_str(&inputs_raw)
            .map_err(|e| RpcErr::storage(format!("corrupt inputs for `{old_id}`: {e}")))?;
        let stored_limits: Mana = mana_raw
            .as_deref()
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or_default();
        let (orig_model_override, orig_settings) = self.load_start_overrides(old_id);
        let chosen_model = model_override.or(orig_model_override);
        let original = Self::resolve_original_principal(
            old_id,
            old_on_behalf.as_deref(),
            old_principal_id.as_deref(),
            familiar.as_deref(),
        )?;
        let spec = Spec {
            target: ritual,
            version: Some(version as u32),
            model: chosen_model.clone(),
            settings: orig_settings,
            limits: stored_limits,
            args,
            expected_hash: Some(hash),
            caller: familiar.unwrap_or_default(),
            ..Default::default()
        };
        let mut r = self.resolve(&spec)?;
        self.authorize_run_tree(&original, &r.def)?;
        r.on_behalf = Some(original);
        Ok((r, chosen_model))
    }

    /// Spawn a background run thread propagating the caller's `ActorGuard` and
    /// `PrincipalGuard`.
    fn spawn_run(
        self: &Arc<Self>,
        run: Run,
        replay: Option<Arc<crate::io::Replay>>,
        strict: bool,
    ) {
        let core = self.clone();
        let spawn_actor = audit::current_actor();
        let spawn_principal = principal::current_principal();
        let spawn_counterparty_key = principal::current_counterparty_key();
        std::thread::spawn(move || {
            let _actor = audit::ActorGuard::enter(spawn_actor);
            let _principal = spawn_principal.map(principal::PrincipalGuard::enter);
            let _counterparty_key =
                spawn_counterparty_key.map(principal::CounterpartyKeyGuard::enter);
            core.complete_with_replay(run, false, replay, strict);
        });
    }

    fn revive(self: &Arc<Self>, p: Value) -> Result<Value, RpcErr> {
        let who = principal::require_principal()?;
        let req: requests::Summon = decode(p)?;
        let old_id = self.resolve_summon_id_visible(&req.summon, &who)?;
        let _admission = self.admission.lock().unwrap();
        let (r, orig_model_override) = self.prepare_replay_run(&old_id, "revived", true, None)?;
        Self::check_authority(&r)?;
        self.admit()?;
        let (id, run, _cancel) = self.make_run(r, orig_model_override, None, None);
        if let Err(e) = self
            .copy_checkpoints(&old_id, &id)
            .and_then(|_| self.copy_fences(&old_id, &id, None))
            .and_then(|_| self.storage_health())
        {
            self.fail_unstarted(&id, &e);
            return Err(e);
        }
        self.emit(
            &id,
            "revive",
            &format!("revived from {old_id}"),
            json!({"revived_from": old_id}),
        );
        self.spawn_run(run, None, false);
        Ok(json!({"summon": id, "revived_from": old_id}))
    }

    fn recast(self: &Arc<Self>, p: Value) -> Result<Value, RpcErr> {
        let who = principal::require_principal()?;
        let req: requests::Recast = decode(p)?;
        let old_id = self.resolve_summon_id_visible(&req.summon, &who)?;
        let _admission = self.admission.lock().unwrap();
        let (r, chosen_model) = self.prepare_replay_run(&old_id, "recast", false, req.model)?;
        let step_idx = r
            .def
            .steps
            .iter()
            .position(|s| s.id.as_deref() == Some(req.from_step.as_str()))
            .ok_or_else(|| {
                RpcErr::invalid(format!(
                    "ritual `{}` has no top-level step `{}`",
                    r.def.ritual, req.from_step
                ))
            })?;
        let keep: std::collections::HashSet<String> = r.def.steps[..step_idx]
            .iter()
            .filter_map(|s| s.id.clone())
            .collect();
        let old_checkpoints = self.load_checkpoints(&old_id)?;
        Self::check_authority(&r)?;
        self.admit()?;
        let (id, run, _cancel) = self.make_run(r, chosen_model, None, None);
        if let Some(top) = old_checkpoints.get("top") {
            let mut kept_steps = Map::new();
            if let Some(steps) = top["steps"].as_object() {
                for (k, v) in steps {
                    if keep.contains(k) {
                        kept_steps.insert(k.clone(), v.clone());
                    }
                }
            }
            let kept_abstained = kept_steps
                .values()
                .any(|s| s["status"].as_str() == Some("abstained"));
            self.save_checkpoint(
                &id,
                "top",
                &json!({"steps": kept_steps, "abstained": kept_abstained}),
            );
        }
        for (path, data) in &old_checkpoints {
            if let Some(step_id) = path.strip_prefix("top#") {
                if keep.contains(step_id) {
                    self.save_checkpoint(&id, path, data);
                }
            } else if let Some(rest) = path.strip_prefix("each:") {
                // `each:ID` (older cores) or `each:ID#N`, one row per item.
                let step_id = rest.split_once('#').map_or(rest, |(id, _)| id);
                if keep.contains(step_id) {
                    self.save_checkpoint(&id, path, data);
                }
            }
        }
        if let Err(e) = self
            .copy_fences(&old_id, &id, Some(&keep))
            .and_then(|_| self.storage_health())
        {
            self.fail_unstarted(&id, &e);
            return Err(e);
        }
        self.emit(
            &id,
            "recast",
            &format!("recast from {old_id} at step {}", req.from_step),
            json!({"recast_from": old_id, "from_step": req.from_step, "kept_steps": keep.len()}),
        );
        self.spawn_run(run, None, false);
        Ok(json!({"summon": id, "recast_from": old_id, "from_step": req.from_step}))
    }

    fn invoke(self: &Arc<Self>, p: Value) -> Result<Value, RpcErr> {
        let spec: Spec = decode(p)?;
        Self::check_path_target(&spec.target, &spec.caller)?;
        self.invoke_spec(spec, None, None)
    }

    /// Authorize `Act::WritePath` (both lexically and after canonicalizing the
    /// parent directory) and reject symlinks or non-regular target files before
    /// recording a cassette to a host path.
    fn authorize_cassette_write_path(
        &self,
        who: &principal::PrincipalId,
        path: &Path,
    ) -> Result<PathBuf, RpcErr> {
        self.authorize(
            who,
            &principal::Act::WritePath {
                method: "invoke",
                path,
            },
        )?;
        let file_name = path.file_name().ok_or_else(|| {
            RpcErr::invalid(format!(
                "cannot record to {}: missing file name",
                path.display()
            ))
        })?;
        let raw_parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let canon_parent = std::fs::canonicalize(raw_parent)
            .map_err(|e| RpcErr::invalid(format!("cannot record to {}: {e}", path.display())))?;
        let canon_target = canon_parent.join(file_name);
        self.authorize(
            who,
            &principal::Act::WritePath {
                method: "invoke",
                path: &canon_target,
            },
        )?;
        if let Ok(meta) = std::fs::symlink_metadata(&canon_target) {
            if meta.file_type().is_symlink() || !meta.file_type().is_file() {
                return Err(RpcErr::invalid(format!(
                    "refusing to record over symlink or non-regular file: {}",
                    path.display()
                )));
            }
        }
        Ok(canon_target)
    }

    /// An embedded definition is passed only by the core's pact acceptance
    /// path. RPC callers resolve a target and can never supply this value.
    fn invoke_spec(
        self: &Arc<Self>,
        spec: Spec,
        embedded: Option<Ritual>,
        on_behalf: Option<principal::PrincipalId>,
    ) -> Result<Value, RpcErr> {
        let who = principal::require_principal()?;
        if signed::is_agent(&spec.caller) && (spec.record.is_some() || spec.replay.is_some())
        {
            return Err(RpcErr::new(
                "not_authorized",
                4,
                "arbitrary host cassette paths belong to the user; use named cassettes or simulate",
            ));
        }
        if let Some(path) = spec.record.as_deref() {
            self.authorize(
                &who,
                &principal::Act::WritePath {
                    method: "invoke",
                    path: Path::new(path),
                },
            )?;
        }
        if let Some(path) = spec.replay.as_deref() {
            self.authorize(
                &who,
                &principal::Act::ReadPath {
                    path: Path::new(path),
                },
            )?;
        }
        let _admission = self.admission.lock().unwrap();
        self.storage_health()?;
        let mut hashed = json!({"target":spec.target,"version":spec.version,"model":spec.model,
            "settings":spec.settings,"args":spec.args,"caller":spec.caller,"hash":spec.expected_hash,"limits":spec.limits});
        // The run mode is part of the request; plain live requests keep the
        // hash they always had.
        if spec.record.is_some()
            || spec.replay.is_some()
            || spec.simulate
            || spec.strict
            || spec.cassette_record.is_some()
            || spec.cassette_replay.is_some()
        {
            hashed["record"] = json!(spec.record);
            hashed["replay"] = json!(spec.replay);
            hashed["simulate"] = json!(spec.simulate);
            if spec.strict {
                hashed["strict"] = json!(true);
            }
            hashed["cassette_record"] = json!(spec.cassette_record);
            hashed["cassette_replay"] = json!(spec.cassette_replay);
        }
        let request_hash = sha256_hex(hashed.to_string().as_bytes());
        if let Some(key) = &spec.idempotency_key {
            if key.is_empty() || key.len() > 200 {
                return Err(RpcErr::invalid("idempotency_key must have 1..200 bytes"));
            }
            let prior: Option<(String, String)> = self
                .db
                .lock()
                .unwrap()
                .query_row(
                    "SELECT request_hash,summon FROM invocations WHERE caller=?1 AND key=?2",
                    params![spec.caller, key],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            if let Some((hash, id)) = prior {
                if hash != request_hash {
                    return Err(RpcErr::conflict(
                        "idempotency key already used with different arguments",
                    ));
                }
                let prior = self.summon(&id)?;
                let warnings = self.admission_warnings(&id);
                return Ok(
                    json!({"summon":id,"ritual":prior["ritual"],"version":prior["version"],"hash":prior["hash"],"warnings":warnings,"reused":true}),
                );
            }
        }
        self.admit()?;
        let mut r = if let Some(def) = embedded {
            let hash = ritual::content_hash(&def);
            self.resolve_definition(&spec, def, 0, hash, false)?
        } else {
            self.resolve(&spec)?
        };
        if let Some(behalf) = on_behalf {
            self.authorize_run_tree(&behalf, &r.def)?;
            r.on_behalf = Some(behalf);
        }
        if let Err(mut e) = Self::check_authority(&r) {
            if spec.petition_missing && !r.missing.is_empty() {
                let pids = self.propose_missing_authority(&r)?;
                e.data["petitions"] = json!(pids);
            }
            return Err(e);
        }
        self.check_pools_admissible(&r.def.ritual, &r.caller, crate::util::PoolKind::Production)?;
        self.storage_health()?;
        let rec_path = if let Some(path) = &spec.record {
            Some(self.authorize_cassette_write_path(&who, Path::new(path))?)
        } else if let Some(name) = &spec.cassette_record {
            let dir = self.cassette_dir(&spec.caller);
            std::fs::create_dir_all(&dir)
                .map_err(|e| RpcErr::storage(e.to_string()))?;
            Some(dir.join(format!("{name}.json")))
        } else {
            None
        };
        enum ReplaySource {
            Host(PathBuf),
            Named(PathBuf),
        }
        let rep_source = if let Some(path) = spec.replay.as_deref() {
            Some(ReplaySource::Host(PathBuf::from(path)))
        } else {
            spec.cassette_replay.as_deref().map(|name| {
                ReplaySource::Named(self.cassette_dir(&spec.caller).join(format!("{name}.json")))
            })
        };
        if spec.strict && rep_source.is_none() {
            return Err(RpcErr::invalid("strict is valid only with replay"));
        }
        let mut replay_handle: Option<Arc<crate::io::Replay>> = None;
        let base: Option<Arc<dyn crate::io::Io>> = match (rec_path, rep_source.as_ref()) {
            (Some(_), Some(_)) => {
                return Err(RpcErr::invalid(
                    "replaying cannot be combined with recording",
                ))
            }
            (Some(path), None) => Some(Arc::new(
                crate::io::Recording::new(Arc::new(crate::io::Live), path)
                    .map_err(RpcErr::invalid)?,
            )),
            (None, Some(ReplaySource::Host(path))) => {
                let text = self.read_host_file(&who, path)?;
                let rep = Arc::new(
                    crate::io::Replay::parse(path, &text).map_err(cassette_error)?,
                );
                replay_handle = Some(rep.clone());
                Some(rep)
            }
            (None, Some(ReplaySource::Named(path))) => {
                let rep = Arc::new(crate::io::Replay::load(path).map_err(cassette_error)?);
                replay_handle = Some(rep.clone());
                Some(rep)
            }
            (None, None) => None,
        };
        // A replay always simulates writes: a recorded write is never looked
        // up, performed, observed or held as a petition.
        let io: Option<Arc<dyn crate::io::Io>> = if spec.simulate || rep_source.is_some() {
            Some(Arc::new(crate::io::Gated::simulate(
                base.unwrap_or_else(|| Arc::new(crate::io::Live)),
            )))
        } else {
            base
        };
        let out = json!({"summon": "", "ritual": r.def.ritual, "version": r.version, "hash": r.hash, "warnings": r.warnings});
        let (id, run, _) = self.make_run(r, spec.model.clone(), None, io);
        if let Err(e) = self.storage_health() {
            self.fail_unstarted(&id, &e);
            return Err(e);
        }
        if let Some(key) = &spec.idempotency_key {
            let saved = self.db.lock().unwrap().execute(
                "INSERT INTO invocations(caller,key,request_hash,summon) VALUES (?1,?2,?3,?4)",
                params![spec.caller, key, request_hash, id],
            );
            self.persisted(saved);
            self.storage_health()?;
        }
        self.spawn_run(run, replay_handle, spec.strict);
        let mut out = out;
        out["summon"] = json!(id);
        Ok(out)
    }

    fn rehearse(&self, p: Value) -> Result<Value, RpcErr> {
        let spec: Spec = decode(p)?;
        if spec.record.is_some() || spec.replay.is_some() || spec.simulate {
            return Err(RpcErr::invalid(
                "recording, replaying and simulating cannot be combined with rehearse",
            ));
        }
        let r = self.resolve(&spec)?;
        let generation_caps = crate::plan::preview_generation_caps(
            &r.def,
            &self.resolver(),
            &self.cfg,
            spec.model.as_deref(),
            &r.settings,
        )
        .map_err(RpcErr::invalid)?;
        let context_windows = crate::plan::preview_context_windows(
            &r.def,
            &self.resolver(),
            &self.cfg,
            spec.model.as_deref(),
            &r.settings,
        )
        .map_err(RpcErr::invalid)?;
        let attunement = crate::plan::preview_attunement(
            &r.def,
            &self.resolver(),
            &self.cfg,
            spec.model.as_deref(),
            &r.settings,
        )
        .map_err(RpcErr::invalid)?;
        let bindings: Vec<Value> = r
            .def
            .bindings
            .iter()
            .map(|(n, b)| json!({"name": n, "source": b.document, "hash": b.hash, "chars": b.content.as_deref().map(|c| c.chars().count())}))
            .collect();
        let mut warnings = r.warnings;
        for effect in &r.effects {
            if effect.open_target {
                warnings.push(format!(
                    "step {} ({}): unwarded write target (`open_target: true` / `unwarded_target: true`); write target may depend on model output",
                    effect.step, effect.what
                ));
            }
        }
        for site in &attunement {
            for problem in site["problems"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                warnings.push(format!(
                    "step {}, model `{}`: {problem}",
                    site["step"].as_str().unwrap_or_default(),
                    site["model"].as_str().unwrap_or_default(),
                ));
            }
        }
        let mut pricing_info = serde_json::Map::new();
        for m in r
            .effects
            .iter()
            .filter(|e| e.kind == "model")
            .map(|e| e.what.as_str())
        {
            if !pricing_info.contains_key(m) {
                match self.cfg.price_for(m) {
                    Some(rate) => {
                        pricing_info.insert(m.to_string(), json!(rate));
                    }
                    None => {
                        pricing_info.insert(m.to_string(), json!("unpriced"));
                        if r.def.mana.cost.is_some() {
                            warnings.push(format!(
                                "model `{m}` has no `pricing:` entry in config.yaml and this ritual sets `mana.cost`; execution will refuse before dispatch"
                            ));
                        }
                    }
                }
            }
        }
        let pinned_work = self.latest_pinned_work(&r.def.ritual, r.version)?;
        warnings.extend(pinned_work_warnings(&pinned_work));
        let step_scopes = grants::step_scopes_for(&r.def, &self.resolver(), r.inputs.as_object(), self.cfg.max_depth());
        let effects_json: Vec<Value> = r
            .effects
            .iter()
            .map(|e| {
                let mut obj = json!(e);
                if let Some(floor) = grants::effect_floor(&r.grants, &e.step, &e.what, &e.effect, &step_scopes) {
                    obj["floor"] = json!(floor);
                }
                obj
            })
            .collect();
        Ok(json!({
            "ritual": r.def.ritual, "version": r.version, "hash": r.hash,
            "inputs": r.inputs, "model": r.model, "settings": r.settings,
            "bindings": bindings, "mana": r.def.mana, "effects": effects_json,
            "generation_caps": generation_caps,
            "context_windows": context_windows,
            "attunement": attunement,
            "pricing": pricing_info,
            "authority": {"granted": r.grants, "missing": r.missing},
            "warnings": warnings, "refused": r.refuse, "pinned_work": pinned_work,
            "note": "No inference, tool call, or external action was performed. Model decisions and live tool results stay unresolved.",
        }))
    }

    /// A summon without its bulk (effects, fences, cleanup detail): what an
    /// agent needs to act, and small enough to always fit in one frame.
    /// Child runs are listed by id so their own records can be read.
    fn brief(&self, s: Value) -> Result<Value, RpcErr> {
        const KEEP: &[&str] = &[
            "id", "parent", "ritual", "version", "hash", "model", "status", "outcome", "started",
            "ended", "done", "total", "requests", "tokens", "inputs", "mana", "items", "result", "held", "abstained",
            "error", "warnings", "petitions", "familiar", "cost_microusd", "shadow_cost_microusd",
        ];
        const MAX_BRIEF_INPUT_BYTES: usize = 200;
        fn compact_brief_inputs(v: &Value) -> Value {
            let Some(map) = v.as_object() else {
                return v.clone();
            };
            let mut out = serde_json::Map::with_capacity(map.len());
            for (k, val) in map {
                let raw = match val.as_str() {
                    Some(s) => s.as_bytes().to_vec(),
                    None => val.to_string().into_bytes(),
                };
                if raw.len() > MAX_BRIEF_INPUT_BYTES {
                    out.insert(
                        k.clone(),
                        json!({"bytes": raw.len(), "sha256": sha256_hex(&raw)}),
                    );
                } else {
                    out.insert(k.clone(), val.clone());
                }
            }
            Value::Object(out)
        }
        let mut out = serde_json::Map::new();
        for k in KEEP {
            if let Some(v) = s.get(*k) {
                let val = if *k == "inputs" {
                    compact_brief_inputs(v)
                } else {
                    v.clone()
                };
                out.insert((*k).to_string(), val);
            }
        }
        let id = s["id"].as_str().unwrap_or_default();
        let children = self.summons("parent = ?1 ORDER BY started", id, 10_000, false)?;
        out.insert(
            "children".into(),
            Value::Array(
                children
                    .iter()
                    .map(|c| json!({"id": c["id"], "ritual": c["ritual"], "outcome": c["outcome"], "requests": c["requests"], "error": c["error"]}))
                    .collect(),
            ),
        );
        Ok(Value::Object(out))
    }

    fn wait(&self, p: Value) -> Result<Value, RpcErr> {
        let who = principal::require_principal()?;
        let p: requests::Wait = decode(p)?;
        let id = self.resolve_summon_id_visible(&p.summon, &who)?;
        let deadline = p
            .timeout_ms
            .map(|ms| Instant::now() + Duration::from_millis(ms));
        loop {
            let s = self.summon(&id)?;
            if s["status"] == "ended" {
                return if p.brief { self.brief(s) } else { Ok(s) };
            }
            if deadline.is_some_and(|d| Instant::now() >= d) {
                return Err(RpcErr::new(
                    "timeout",
                    7,
                    format!("stopped waiting for `{id}`; the summon is still running"),
                )
                .with(json!({"summon": id})));
            }
            std::thread::sleep(Duration::from_millis(80));
        }
    }

    fn events(&self, p: Value) -> Result<Value, RpcErr> {
        let who = principal::require_principal()?;
        let p: requests::Events = decode(p)?;
        let resolved = self.resolve_summon_filter_visible(&p.summon, &who, false)?;
        let id = resolved.as_str();
        let after = p.after as i64;
        let limit = p.limit;
        let slim = p.slim;
        let db = self.db.lock().unwrap();
        // Abstained output stays in the record for the owner. Any other
        // caller gets the abstaining step's events without what it said.
        let withhold = if who == principal::PrincipalId::Owner {
            None
        } else {
            let mut st = db
                .prepare("SELECT json_extract(data, '$.site') FROM events WHERE summon=?1 AND kind='abstain'")
                .map_err(storage_error)?;
            let sites = st
                .query_map(params![id], |r| r.get::<_, Option<String>>(0))
                .map_err(storage_error)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(storage_error)?;
            Some(sites)
        };
        let mut st = db
            .prepare("SELECT seq, ts, kind, text, CASE WHEN ?4 THEN json_extract(data, '$.step') ELSE data END FROM events WHERE summon=?1 AND seq>?2 ORDER BY seq LIMIT ?3")
            .map_err(|e| RpcErr::new("error", 1, e.to_string()))?;
        let rows = st
            .query_map(params![id, after, limit, slim], |r| {
                let mut v = json!({"seq": r.get::<_, i64>(0)?, "ts": r.get::<_, i64>(1)?, "kind": r.get::<_, String>(2)?, "text": r.get::<_, String>(3)?});
                if slim {
                    if let Some(step) = r.get::<_, Option<String>>(4)? { v["step"] = json!(step); }
                } else {
                    v["data"] = parse_json(Some(r.get::<_, String>(4)?))?;
                }
                if let Some(sites) = &withhold {
                    withhold_abstained_event(&mut v, sites);
                }
                Ok(v)
            })
            .map_err(|e| RpcErr::new("error", 1, e.to_string()))?;
        Ok(Value::Array(
            rows.collect::<Result<Vec<_>, _>>().map_err(storage_error)?,
        ))
    }

    fn root_of(&self, id: &str) -> Result<String, RpcErr> {
        let mut cur = id.to_string();
        for _ in 0..16 {
            let parent: Option<String> = self
                .db
                .lock()
                .unwrap()
                .query_row(
                    "SELECT parent FROM summons WHERE id=?1",
                    params![cur],
                    |r| r.get::<_, Option<String>>(0),
                )
                .optional()
                .map_err(storage_error)?
                .flatten();
            match parent {
                Some(p) => cur = p,
                None => break,
            }
        }
        Ok(cur)
    }

    fn check_cancel_status(db: &Connection, id: &str) -> Result<(), RpcErr> {
        let (status, outcome): (String, Option<String>) = db.query_row(
            "SELECT status, outcome FROM summons WHERE id=?1",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        ).optional().map_err(storage_error)?.ok_or_else(|| RpcErr::not_found(format!(
            "no summon `{id}`. `summonr graveyard` lists ended summons."
        )))?;
        if status == "ended" {
            return Err(RpcErr::conflict(format!(
                "summon `{id}` has already ended ({})",
                outcome.as_deref().unwrap_or("?")
            )));
        }
        Ok(())
    }

    fn cancel(&self, p: Value) -> Result<Value, RpcErr> {
        let who = principal::require_principal()?;
        let p: requests::Summon = decode(p)?;
        let resolved = self.resolve_summon_id_visible(&p.summon, &who)?;
        let id = resolved.as_str();
        let root = self.root_of(id)?;
        let flag = self.active.lock().unwrap().get(&root).cloned();
        let text = "termination requested; running commands and servers are stopped, a plain-HTTP model request's connection is closed, and an HTTPS one is abandoned (that backend may keep generating until it answers)";
        let data = json!({});
        let position = {
            // Completion uses the same database lock to seal the root.
            let db = self.db.lock().unwrap();
            Self::check_cancel_status(&db, id)?;
            if root != id {
                Self::check_cancel_status(&db, &root)?;
            }
            let flag = flag.ok_or_else(|| RpcErr::conflict(format!(
                "summon `{id}` is not active in this core"
            )))?;
            let position = self.record_event(&db, &root, "banish", text, &data, true);
            self.storage_health()?;
            let position = position.ok_or_else(|| RpcErr::conflict(format!(
                "summon `{root}` has already ended"
            )))?;
            flag.store(true, Ordering::SeqCst);
            position
        };
        self.publish_event(&root, "banish", text, &data, position);
        Ok(json!({"summon": root, "requested": true}))
    }

    pub fn dispatch(self: &Arc<Self>, method: &str, mut p: Value) -> Result<Value, RpcErr> {
        let who = principal::require_principal()?;
        #[cfg(test)]
        self.dispatch_principals
            .lock()
            .unwrap()
            .push((method.to_string(), Some(who.clone())));
        self.authorize_rpc(&who, method)?;
        let diagnostic_method = matches!(
            method,
            "shutdown" | "chain_verify" | "audit_verify" | "audit_list" | "presence_status"
        );
        if !diagnostic_method {
            self.storage_health().map_err(|e| {
                if method == "ping" { e.with(crate::rpc::core_version_info()) } else { e }
            })?;
        }
        let presence_proof = p.as_object_mut().and_then(|obj| obj.remove("_presence"));
        let presence_skipped = self.require_presence(method, &p, presence_proof)?;
        let result = match method {
            "job_create" => self.job_create(p),
            "job_work" => self.job_work(&who, p),
            "job_status" => self.job_status(&who, p),
            "job_item" => self.job_item(&who, p),
            "job_retry" => self.job_retry(&who, p),
            "ping" => {
                let _: requests::Empty = decode(p)?;
                let ended: i64 = self
                    .db
                    .lock()
                    .unwrap()
                    .query_row(
                        "SELECT COUNT(*) FROM summons WHERE status='ended' AND parent IS NULL",
                        [],
                        |r| r.get(0),
                    )
                    .map_err(storage_error)?;
                let petitions: i64 = self
                    .db
                    .lock()
                    .unwrap()
                    .query_row(
                        "SELECT COUNT(*) FROM petitions WHERE status='pending'",
                        [],
                        |r| r.get(0),
                    )
                    .map_err(storage_error)?;
                // Which home, config file and backend this core loaded, so a
                // caller can check it is talking to the core it meant to.
                let config_path = self.paths.config.join("config.yaml");
                Ok(json!({
                    "version": env!("CARGO_PKG_VERSION"), "binary_path": crate::rpc::binary_path(),
                    "pid": std::process::id(),
                    "active": self.active.lock().unwrap().len(), "ended": ended, "petitions": petitions,
                    "socket": self.paths.socket(),
                    "home": self.paths.home(),
                    "config_path": config_path,
                    "config_loaded": config_path.is_file(),
                    "ollama_url": self.cfg.ollama_url(),
                    "resident": self.cfg.resident,
                    "saved_ritual_warning": self.saved_ritual_warning.lock().unwrap().clone(),
                    "supervisor": self.supervisor.lock().unwrap().as_ref().map(Supervisor::to_json),
                }))
            }
            "identity" => {
                let _: requests::Empty = decode(p)?;
                let public = self.key.public();
                // `certified_by` is reserved for a future offline root key.
                Ok(json!({"key": public.text(), "id": public.id(), "certified_by": null}))
            }
            "epitaph_get" => self.epitaph_get(p),
            "epitaph_reveal" => self.epitaph_reveal(p),
            "epitaph_export" => self.epitaph_export(p),
            "epitaph_prove" => self.epitaph_prove(p),
            "chain_head" => self.chain_head(),
            "chain_verify" => self.chain_verify(p),
            "audit_list" => self.audit_list(p),
            "audit_verify" => self.audit_verify(),
            "audit_export" => self.audit_export(p),
            "dataset_export" => self.dataset_export(p),
            "audit_prune" => self.audit_prune(p),
            "witness_accept" => self.witness_accept(p),
            "witness_list" => self.witness_list(),
            "witness_drop" => self.witness_drop(p),
            "witness_to" => self.witness_to(p),
            "witness_tsa" => self.witness_tsa(p),
            "witness_compare" => self.witness_compare(p),
            "familiar_new" => self.familiar_new(p),
            "familiar_add" => self.familiar_add(p),
            "familiar_register_grant" => self.familiar_register_grant(p),
            "familiar_list" => self.familiar_list(),
            "familiar_allow" => self.familiar_allow(p, true),
            "familiar_disallow" => self.familiar_allow(p, false),
            "familiar_revoke" => self.familiar_revoke(p),
            "operator_new" => self.operator_new(p),
            "operator_add" => self.operator_add(p),
            "operator_list" => self.operator_list(),
            "operator_revoke" => self.operator_revoke(p),
            "org_init" => self.org_init(p),
            "org_admit" => self.org_admit(p),
            "org_activate" => self.org_activate(p),
            "org_tree" => self.org_tree(),
            "scope_show" => self.scope_show(p),
            "scope_set" => self.scope_set(p),
            "owner_key_init" => self.owner_key_init(p),
            "peer_add" => self.peer_add(p),
            "pact_admit" => self.pact_admit(p),
            "pact_offer" => self.pact_offer(p),
            "pact_fetch" => self.pact_fetch(p),
            "pact_agree" => self.pact_agree(p, true),
            "pact_decline" => self.pact_agree(p, false),
            "pact_list" | "pact_show" | "pact_call" | "pact_call_status" if p["caller"] == "agent" => Err(RpcErr::new(
                "not_authorized",
                4,
                "pacts are used by a familiar: run `summonr mcp as NAME` after `summonr familiar allow NAME pact P`",
            )),
            "pact_list" => self.pact_list(),
            "pact_show" => self.pact_show(p),
            "pact_poll" => self.pact_poll(),
            "pact_call" => self.pact_call_as("", p),
            "pact_call_status" => self.pact_call_status(p),
            "pact_limit" => self.pact_limit(p),
            "pact_accept" => self.pact_decide_delivery(p, true),
            "pact_end" => self.pact_end(p),
            "pact_history" => self.pact_history(p),
            "pact_export" => self.pact_export(p),
            "pact_verify" => self.pact_verify(p),
            "pact_reject" => self.pact_decide_delivery(p, false),
            "pact_unadmit" => self.pact_unadmit(p),
            "reliquary_publish" => self.reliquary_publish(p),
            "reliquary_retract" => self.reliquary_retract(p),
            "reliquary_add_peer" => self.reliquary_add_peer(p),
            "reliquary_remove_peer" => self.reliquary_remove_peer(p),
            "reliquary_list" => self.reliquary_list(p),
            "reliquary_show" => self.reliquary_show(p),
            "reliquary_inscribe" => self.reliquary_inscribe(p),
            "reliquary_export" => self.reliquary_export(p),
            "reliquary_import" => self.reliquary_import(p),
            "rite_rehearse" => self.rite_rehearse(p),
            "rite_start" => self.rite_start(p),
            "rite_advance" => self.rite_advance(p),
            "rite_list" => self.rite_list(),
            "rite_show" => self.rite_show(p),
            "rite_events" => self.rite_events(p),
            "rite_falsify" => self.rite_falsify(p),
            "rite_assert" => self.rite_assert(p),
            "peer_list" => self.peer_list(),
            "pool_list" => self.pool_list(),
            "pool_kill" => self.pool_kill(p),
            "pool_draws" => self.pool_draws(p),
            "peer_remove" => self.peer_remove(p),
            "invoke" => self.invoke(p),
            "attune.probe" => self.attune_probe(p),
            "rehearse" => self.rehearse(p),
            "wait" => self.wait(p),
            "get" => {
                let who = principal::require_principal()?;
                let p: requests::Summon = decode(p)?;
                let id = self.resolve_summon_id_visible(&p.summon, &who)?;
                let s = self.summon(&id)?;
                if p.brief {
                    self.brief(s)
                } else {
                    Ok(s)
                }
            }
            "events" => self.events(p),
            "cancel" => self.cancel(p),
            "list" => {
                let who = principal::require_principal()?;
                let p: requests::List = decode(p)?;
                let limit = i64::from(p.limit);
                let sql_vis = self.sql_visibility(&who, false);
                let rows = match p.scope {
                    requests::ListScope::Ended => {
                        if let Some(raw_before) = p.before.as_deref() {
                            let before = self.resolve_summon_id_visible(raw_before, &who)?;
                            let before = before.as_str();
                            let cursor: Option<(String, Option<i64>)> = self
                                .db
                                .lock()
                                .unwrap()
                                .query_row(
                                    "SELECT status, ended FROM summons WHERE id = ?1",
                                    params![before],
                                    |r| Ok((r.get(0)?, r.get(1)?)),
                                )
                                .optional()
                                .map_err(storage_error)?;
                            let (status, ended) = cursor.ok_or_else(|| {
                                RpcErr::not_found(format!(
                                    "no summon `{before}`; `summonr graveyard` lists ended summons"
                                ))
                            })?;
                            let Some(before_ended) = ended.filter(|_| status == "ended") else {
                                return Err(RpcErr::invalid(format!(
                                    "summon `{before}` has not ended yet"
                                )));
                            };
                            let (vis_clause, vis_params) = sql_vis.summon_sql_clause("", 4);
                            self.db.summons_ended_before_visible(
                                before_ended,
                                before,
                                limit,
                                &vis_clause,
                                &vis_params,
                            )
                        } else {
                            let (vis_clause, vis_params) = sql_vis.summon_sql_clause("", 3);
                            self.db.summons_visible(
                                "status = 'ended' AND parent IS NULL AND ?1 = ''",
                                &vis_clause,
                                "ended DESC, id DESC",
                                "",
                                limit,
                                &vis_params,
                            )
                        }
                    }
                    requests::ListScope::Children if p.recursive => {
                        let root = self.resolve_summon_filter_visible(
                            p.summon.as_deref().expect("validated child scope"),
                            &who,
                            false,
                        )?;
                        let (vis_clause, vis_params) = sql_vis.summon_sql_clause("", 3);
                        self.db
                            .summons_visible(
                                "id IN (WITH RECURSIVE tree(id) AS (SELECT id FROM summons WHERE parent = ?1 UNION ALL SELECT s.id FROM summons s JOIN tree t ON s.parent = t.id) SELECT id FROM tree)",
                                &vis_clause,
                                "started",
                                &root,
                                limit,
                                &vis_params,
                            )
                            .map(|rows| depth_first(&root, rows))
                    }
                    requests::ListScope::Children => {
                        let parent = self.resolve_summon_filter_visible(
                            p.summon.as_deref().expect("validated child scope"),
                            &who,
                            false,
                        )?;
                        let (vis_clause, vis_params) = sql_vis.summon_sql_clause("", 3);
                        self.db.summons_visible(
                            "parent = ?1",
                            &vis_clause,
                            "started",
                            &parent,
                            limit,
                            &vis_params,
                        )
                    }
                    requests::ListScope::Active => {
                        let (vis_clause, vis_params) = sql_vis.summon_sql_clause("", 3);
                        self.db.summons_visible(
                            "status != 'ended' AND ?1 = ''",
                            &vis_clause,
                            "started",
                            "",
                            limit,
                            &vis_params,
                        )
                    }
                }?;
                Ok(Value::Array(rows))
            }

            "inscribe" => self.inscribe(p),
            "rituals" => {
                let _: requests::Empty = decode(p)?;
                self.rituals()
            }
            "ritual_read" => self.ritual_read(p),
            "ritual_remove" => self.ritual_remove_checked(p, presence_skipped),
            "grant" => self.grant_for_hash_checked(p, None, presence_skipped),
            "grant_confirm" => self.grant_confirm(p),
            "grant_check" => self.grant_check(p),
            "grant_list" => self.grant_list(p),
            "revoke" => self.revoke_checked(p, presence_skipped),
            "assay" => self.assay(p),
            "assay_compare" => self.assay_compare(p),
            "compile" => self.compile(p),
            "propose_ritual" => self.propose_ritual_as(p, None),
            "proposal_list" => self.proposal_list(p),
            "proposal_show" => self.proposal_show(p),
            "proposal_accept" => self.proposal_decide(p, true),
            "proposal_reject" => self.proposal_decide(p, false),
            "transmutation_candidates" => self.transmutation_candidates_as(p, None),
            "transmutation_propose_tightening" => self.transmutation_propose_tightening(p),
            "transmutation_propose_step_down" => self.transmutation_propose_step_down(p),
            "cantrip_learn" => self.cantrip_learn_as(p, None),
            "cantrip_list" => self.cantrip_list_as(p, None),
            "cantrip_cast" => self.cantrip_cast_as(p, None),
            "cantrip_forget" => self.cantrip_forget_as(p, None),
            "cantrip_stage_cutover" => self.cantrip_stage_cutover(p, None),
            "familiar_arbitrate" => self.familiar_arbitrate(p),
            "bane_record" => self.bane_record(p),
            "bane_list" => self.bane_list(p),
            "temper_candidate" => self.temper_candidate(p),
            "cantrip_activate" => self.cantrip_activate(p),
            "cantrip_emend" => self.cantrip_emend(p),
            "cantrip_match" => self.cantrip_match(p),
            "cantrip_guard_list" => self.cantrip_guard_list(p),
            "writ_record" => self.writ_record(p),
            "writ_match" => self.writ_match(p),
            "writ_list" => self.writ_list(p),
            "inquest_petition" => self.inquest_petition(p),
            "hearsay_check" => self.hearsay_check(p),
            "tremor_detect" => self.tremor_detect(p),
            "tremor_list" => self.tremor_list(p),
            "brace_fault" => self.brace_fault(p),
            "actuarial_observe" => self.actuarial_observe(p),
            "actuarial_snapshot" => self.actuarial_snapshot(p),
            "actuarial_review_reset" => self.actuarial_review_reset(p),
            "apert_open" => self.apert_open(p),
            "apert_close" => self.apert_close(p),
            "apert_status" => self.apert_status(p),
            "feint_run" => self.feint_run(p),
            "lapse_list" => self.lapse_list(p),
            "whet_lapse" => self.whet_lapse(p),
            "drill" => self.drill(p),
            "drill_inline" => self.drill_inline(p),
            "drill_draft" => self.drill_draft(p),
            "revive" => self.revive(p),
            "recast" => self.recast(p),
            "session_open" => self.session_open(p),
            "session_list" => self.session_list(p),
            "session_get" => self.session_get(p),
            "session_close" => self.session_close(p),
            "session_soul" => self.session_soul(p),
            "session_bind" => self.session_bind(p),
            "session_imbue" => self.session_imbue(p),
            "session_bid" => self.session_bid(p),
            "session_lethe" => self.session_lethe(p),
            "session_inscribe" => self.session_inscribe(p),
            "experiment_sweep" => self.experiment_sweep(p),
            "experiment_judge" => self.experiment_judge(p),
            "experiment_weigh" => self.experiment_weigh(p),
            "fence_list" => self.fence_list(p),
            "fence_resolve" => self.fence_resolve(p),
            "petitions" => Ok(json!(self.petitions(&decode(p)?)?)),
            "petition_explain" => self.petition_explain(p),
            "petition_decide" => self.petition_decide(p),
            "petition_request" => self.petition_request(p),
            "possession_start" => self.possession_start(p),
            "possession_end" => self.possession_end(p),
            "possession_list" => self.possession_list(p),
            "presence_status" => self.presence_status(p),
            "presence_challenge" => self.presence_challenge(p),
            "presence_remove" => self.presence_remove(p),
            "glean" => self.glean(p),
            "contract" => self.contract(p),
            "tools" => self.tools_list(p),
            "shutdown" => {
                let p: requests::Shutdown = decode(p)?;
                let mut warning = None;
                if let Some(sup) = self.supervisor.lock().unwrap().as_ref() {
                    if sup.is_systemd() {
                        return Err(RpcErr::conflict(format!(
                            "this core is supervised by {} ({}); run `{}` to stop it or `{}` to restart it",
                            sup.kind,
                            sup.unit,
                            sup.stop_command(),
                            sup.restart_command(),
                        ))
                        .with(json!({"supervisor": sup.to_json()})));
                    }
                    warning = Some(format!(
                        "supervisor is unknown (unit `{}`); proceeding with shutdown",
                        sup.unit
                    ));
                }
                let active = self.active.lock().unwrap().len();
                if active > 0 && !p.force {
                    return Err(RpcErr::conflict(format!(
                        "{active} summon(s) are still active; banish them first"
                    )));
                }
                self.stop.store(true, Ordering::SeqCst);
                self.pin_table.clear();
                let mut out = json!({"stopping": true});
                if let Some(w) = warning {
                    out["warning"] = json!(w);
                }
                Ok(out)
            }
            other => Err(RpcErr::invalid(format!("unknown method `{other}`"))),
        };
        if !diagnostic_method {
            self.storage_health()?;
        }
        result
    }

    fn tools_list(&self, p: Value) -> Result<Value, RpcErr> {
        let p: requests::Tools = decode(p)?;
        let include_schemas = p.schemas || p.filter.is_some();
        let mut out: Vec<Value> = reagent::all_tools()
            .map(|t| {
                let mut entry = json!({
                    "reagent": t.reagent,
                    "tool": t.name,
                    "effect": t.effect,
                    "determinism": t.determinism,
                    "description": t.description,
                    "provenance": "built-in implementation",
                });
                if include_schemas {
                    let op = format!("{}.{}", t.reagent, t.name);
                    entry["input_schema"] = reagent::input_schema(&op).unwrap_or_else(|| json!({}));
                    entry["output_schema"] = reagent::output_schema(&op);
                }
                entry
            })
            .collect();
        for (rname, mcp) in &self.cfg.mcp_reagents {
            for (tname, t) in &mcp.tools {
                let effect = if t.effect == "read" { "read" } else { "write" };
                let mut entry = json!({
                    "reagent": rname,
                    "tool": tname,
                    "effect": effect,
                    "determinism": "external",
                    "description": t.description.as_deref().unwrap_or(""),
                    "provenance": "configured mcp reagent",
                });
                if include_schemas {
                    entry["input_schema"] = json!({});
                    entry["output_schema"] = json!({});
                }
                out.push(entry);
            }
        }
        for (rname, wasm) in &self.cfg.wasm_reagents {
            for (tname, t) in &wasm.tools {
                let (effect, determinism) = match t.effect.as_str() {
                    "pure" => ("pure", "deterministic"),
                    "read" => ("read", "deterministic over live state"),
                    _ => ("write", "external"),
                };
                let mut entry = json!({
                    "reagent": rname,
                    "tool": tname,
                    "effect": effect,
                    "determinism": determinism,
                    "description": t.description,
                    "provenance": "configured wasm reagent",
                });
                if include_schemas {
                    entry["input_schema"] = json!({});
                    entry["output_schema"] = json!({});
                }
                out.push(entry);
            }
        }
        if let Some(filter) = p.filter.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            let filtered: Vec<Value> = if let Some((r, t)) = filter.split_once('.') {
                out.iter()
                    .filter(|v| v["reagent"] == r && v["tool"] == t)
                    .cloned()
                    .collect()
            } else {
                out.iter()
                    .filter(|v| v["reagent"] == filter)
                    .cloned()
                    .collect()
            };
            if filtered.is_empty() {
                let mut reagents: Vec<String> = out
                    .iter()
                    .filter_map(|v| v["reagent"].as_str().map(String::from))
                    .collect();
                reagents.sort();
                reagents.dedup();
                let msg = if let Some((r, t)) = filter.split_once('.') {
                    let tools: Vec<&str> = out
                        .iter()
                        .filter(|v| v["reagent"] == r)
                        .filter_map(|v| v["tool"].as_str())
                        .collect();
                    if tools.is_empty() {
                        format!("unknown reagent `{r}`; available reagents: {}", reagents.join(", "))
                    } else {
                        format!("reagent `{r}` has no tool `{t}`; available: {}", tools.join(", "))
                    }
                } else {
                    format!("unknown reagent `{filter}`; available reagents: {}", reagents.join(", "))
                };
                return Err(RpcErr::not_found(msg));
            }
            return Ok(Value::Array(filtered));
        }
        Ok(Value::Array(out))
    }

}

fn job_effects(effects: &[Effect]) -> Result<(), RpcErr> {
    if effects
        .iter()
        .any(|e| !matches!(e.effect.as_str(), "pure" | "read" | "model" | "ritual"))
    {
        Err(RpcErr::invalid("shared job workers may compute results and read. External writes and exec effects require a separate authorized workflow."))
    } else {
        Ok(())
    }
}

/// Load `config/core.key`, creating it (and `config/core.pub`) on first start.
fn load_or_create_core_key(paths: &Paths) -> Result<crate::keys::Keypair, String> {
    let path = paths.config.join("core.key");
    if !path.exists() {
        crate::keys::save_new(&path, &crate::keys::generate())?;
    }
    let key = crate::keys::load(&path)?;
    let public = paths.config.join("core.pub");
    let text = format!("{}\n", key.public().text());
    if std::fs::read_to_string(&public).ok().as_deref() != Some(text.as_str()) {
        std::fs::write(&public, text).map_err(|e| format!("cannot write {}: {e}", public.display()))?;
    }
    Ok(key)
}

pub fn check_mcp_start_version(paths: &Paths, version: &str) -> Result<(), RpcErr> {
    if !paths.db().try_exists().map_err(|e| {
        RpcErr::storage(format!("cannot locate the state database: {e}"))
    })? {
        return Ok(());
    }
    let db = Connection::open_with_flags(paths.db(), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(storage_error)?;
    if let Some(last) = recorded_writer_version(&db).map_err(storage_error)?.filter(|last| last != version) {
        return Err(RpcErr::new("core_version_mismatch", 8, format!(
            "MCP binary version {version} differs from database writer version {last}\nnext: {}",
            crate::rpc::VERSION_FIX,
        )));
    }
    Ok(())
}

fn recorded_writer_version(db: &Connection) -> rusqlite::Result<Option<String>> {
    let has_meta: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='core_meta')",
        [], |row| row.get(0),
    )?;
    if !has_meta {
        return Ok(None);
    }
    db.query_row(
        "SELECT value FROM core_meta WHERE key='last_written_version'",
        [], |row| row.get(0),
    ).optional()
}

fn startup_recovery(message: String) -> String {
    format!("{message}\nnext: run `summonr audit verify --json` for details and see \
             the book's Upgrading and recovering page (runtime/upgrading.md#recovery)")
}

const SCHEMA_VERSION: i64 = 21;

fn migrate_schema(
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

fn table_exists(tx: &rusqlite::Transaction<'_>, name: &str) -> Result<bool, String> {
    let count: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name=?1",
            params![name],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())?;
    Ok(count > 0)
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

/// Migration 16: record canonical principals on runs, jobs, rites, and pacts.
///
/// Adds `summons.principal_id`, `summons.on_behalf`, `jobs.creator`,
/// `rites.starter`, and `pacts.agreed_by`.
///
/// Backfill:
/// - Root `summons.principal_id` is populated from legacy `summons.familiar`:
///   `NULL` or `""` becomes `"owner"`, legacy `operator:NAME(role)` values are
///   normalized via `Core::normalize_actor_id` to `operator:NAME`, values that
///   parse as a `PrincipalId` keep their canonical form, other values that are
///   valid familiar names become `"familiar:<value>"`, and any remaining
///   unparseable values stay `NULL` (counted in a startup log line).
///   `summons.on_behalf` stays `NULL`.
/// - Child `summons` and `petitions` walk `parent` to the root summon (like
///   `Core::owner_of`) and inherit the root's `principal_id` and `on_behalf`
///   (never `"owner"` for a child of a non-owner or orphaned run).
/// - `pacts.agreed_by` is backfilled to `"owner"` for existing rows.
/// - `jobs.creator` and `rites.starter` stay `NULL` for existing rows, where
///   `NULL` means "recorded before principals".
fn record_run_principals(tx: &rusqlite::Transaction<'_>) -> Result<(), String> {
    add_column(tx, "summons", "principal_id", "TEXT")?;
    add_column(tx, "summons", "on_behalf", "TEXT")?;
    add_column(tx, "petitions", "principal_id", "TEXT")?;
    add_column(tx, "petitions", "on_behalf", "TEXT")?;
    add_column(tx, "jobs", "creator", "TEXT")?;
    add_column(tx, "rites", "starter", "TEXT")?;
    add_column(tx, "pacts", "agreed_by", "TEXT")?;
    tx.execute(
        "UPDATE pacts SET agreed_by=?1 WHERE agreed_by IS NULL",
        params![principal::PrincipalId::Owner.to_string()],
    )
    .map_err(|e| e.to_string())?;

    struct SummonRow {
        parent: Option<String>,
        familiar: Option<String>,
        principal_id: Option<String>,
        on_behalf: Option<String>,
    }

    let mut summons: HashMap<String, SummonRow> = {
        let mut stmt = tx
            .prepare("SELECT id, parent, familiar, principal_id, on_behalf FROM summons")
            .map_err(|e| e.to_string())?;
        let mapped = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    SummonRow {
                        parent: r.get::<_, Option<String>>(1)?,
                        familiar: r.get::<_, Option<String>>(2)?,
                        principal_id: r.get::<_, Option<String>>(3)?,
                        on_behalf: r.get::<_, Option<String>>(4)?,
                    },
                ))
            })
            .map_err(|e| e.to_string())?;
        mapped.collect::<Result<HashMap<_, _>, _>>().map_err(|e| e.to_string())?
    };

    let mut unparsed: usize = 0;

    // Pass 1: backfill root summons from their own `familiar` column,
    // normalizing legacy `operator:NAME(role)` values via `normalize_actor_id`.
    let root_ids: Vec<String> = summons
        .iter()
        .filter(|(_, row)| {
            row.parent.as_deref().is_none_or(str::is_empty) && row.principal_id.is_none()
        })
        .map(|(id, _)| id.clone())
        .collect();
    for id in root_ids {
        let familiar = summons.get(&id).and_then(|r| r.familiar.clone());
        let backfilled = match familiar.as_deref() {
            None | Some("") => Some(principal::PrincipalId::Owner.to_string()),
            Some(raw) => {
                let normalized = Core::normalize_actor_id(raw);
                if let Some(p) = principal::PrincipalId::parse(&normalized) {
                    Some(p.to_string())
                } else if familiars::valid_name(raw).is_ok() {
                    Some(principal::PrincipalId::Familiar(raw.to_string()).to_string())
                } else {
                    unparsed += 1;
                    None
                }
            }
        };
        if let Some(pid) = backfilled {
            tx.execute(
                "UPDATE summons SET principal_id=?2 WHERE id=?1",
                params![id, pid],
            )
            .map_err(|e| e.to_string())?;
            if let Some(row) = summons.get_mut(&id) {
                row.principal_id = Some(pid);
            }
        }
    }

    // Helper: walk `parent` links to the root summon (bounded at 64 hops, like `owner_of`).
    let root_principals = |start: &str, map: &HashMap<String, SummonRow>| -> Option<(Option<String>, Option<String>)> {
        let mut cur = start;
        for _ in 0..64 {
            let row = map.get(cur)?;
            match row.parent.as_deref().filter(|p| !p.is_empty()) {
                Some(p) => cur = p,
                None => return Some((row.principal_id.clone(), row.on_behalf.clone())),
            }
        }
        None
    };

    // Pass 2: backfill child summons from their root summon (never defaulting
    // to `"owner"` for a child of a non-owner or orphaned run).
    let child_ids: Vec<String> = summons
        .iter()
        .filter(|(_, row)| {
            row.parent.as_deref().is_some_and(|p| !p.is_empty()) && row.principal_id.is_none()
        })
        .map(|(id, _)| id.clone())
        .collect();
    for id in child_ids {
        let Some((pid, ob)) = root_principals(&id, &summons) else {
            unparsed += 1;
            continue;
        };
        if pid.is_none() {
            unparsed += 1;
        }
        if pid.is_some() || ob.is_some() {
            tx.execute(
                "UPDATE summons SET principal_id=?2, on_behalf=?3 WHERE id=?1",
                params![id, pid, ob],
            )
            .map_err(|e| e.to_string())?;
            if let Some(row) = summons.get_mut(&id) {
                row.principal_id = pid;
                row.on_behalf = ob;
            }
        }
    }

    // Pass 3: backfill petitions from the root summon of `petitions.summon`.
    let pet_rows: Vec<(String, String)> = {
        let mut stmt = tx
            .prepare("SELECT id, summon FROM petitions WHERE principal_id IS NULL AND summon != ''")
            .map_err(|e| e.to_string())?;
        let mapped = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .map_err(|e| e.to_string())?;
        mapped.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())?
    };
    for (pet_id, summon_id) in pet_rows {
        if let Some((pid, ob)) = root_principals(&summon_id, &summons) {
            if pid.is_some() || ob.is_some() {
                tx.execute(
                    "UPDATE petitions SET principal_id=?2, on_behalf=?3 WHERE id=?1",
                    params![pet_id, pid, ob],
                )
                .map_err(|e| e.to_string())?;
            }
        }
    }

    // Pass 4 (Settled #7): single-owner familiars get the pinned children of
    // their allowed rituals added to `familiars.allowed` so existing familiars
    // keep running once run start checks the whole call tree.
    let mut migrated_familiars: Vec<String> = Vec::new();
    let mut org_read_err: Option<String> = None;
    let is_single_owner = match Core::org_mode_in(tx) {
        Ok(org::OrgMode::Off | org::OrgMode::Initialized) => true,
        Ok(org::OrgMode::Active) => false,
        Err(e) => {
            org_read_err = Some(e);
            false
        }
    };
    if is_single_owner && table_exists(tx, "familiars")? {
        let fam_rows: Vec<(String, String)> = {
            let mut stmt = tx
                .prepare("SELECT name, allowed FROM familiars ORDER BY name")
                .map_err(|e| e.to_string())?;
            let mapped = stmt
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
                .map_err(|e| e.to_string())?;
            mapped.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())?
        };
        if !fam_rows.is_empty() {
            let saved_rituals: Vec<(String, String, Ritual)> = {
                let mut stmt = tx
                    .prepare("SELECT name, hash, def FROM rituals ORDER BY name, version")
                    .map_err(|e| e.to_string())?;
                let mut rows = stmt.query([]).map_err(|e| e.to_string())?;
                let mut out = Vec::new();
                while let Some(row) = rows.next().map_err(|e| e.to_string())? {
                    let name: String = row.get(0).map_err(|e| e.to_string())?;
                    let hash: String = row.get(1).map_err(|e| e.to_string())?;
                    let raw: String = row.get(2).map_err(|e| e.to_string())?;
                    if let Ok(def) = ritual::decode_stored(&raw) {
                        out.push((name, hash, def));
                    }
                }
                out
            };

            fn collect_pinned_children_tx(
                tx: &rusqlite::Transaction<'_>,
                def: &Ritual,
                depth: u32,
                visited: &mut HashSet<(String, String)>,
                out: &mut Vec<String>,
            ) {
                for (child_name, version) in def.direct_child_refs() {
                    if !out.iter().any(|n| n == &child_name) {
                        out.push(child_name.clone());
                    }
                    if depth < 64 {
                        if let Ok(Some((_, child_hash, child_def))) =
                            Store::ritual_in(tx, &child_name, version)
                        {
                            if visited.insert((child_name, child_hash)) {
                                collect_pinned_children_tx(tx, &child_def, depth + 1, visited, out);
                            }
                        }
                    }
                }
            }

            for (fam_name, allowed_json) in fam_rows {
                let mut allowed: Vec<String> =
                    serde_json::from_str(&allowed_json).unwrap_or_default();
                let ritual_pats: Vec<String> = allowed
                    .iter()
                    .filter(|a| !a.starts_with("pact:") && !a.starts_with("attune:"))
                    .cloned()
                    .collect();
                if ritual_pats.is_empty() {
                    continue;
                }
                let mut children = Vec::new();
                let mut visited = HashSet::new();
                for (r_name, r_hash, r_def) in &saved_rituals {
                    if ritual_pats
                        .iter()
                        .any(|pat| crate::scope::pattern_covers(pat, r_name))
                    {
                        visited.insert((r_name.clone(), r_hash.clone()));
                        collect_pinned_children_tx(tx, r_def, 0, &mut visited, &mut children);
                    }
                }
                let mut added: Vec<String> = children
                    .into_iter()
                    .filter(|c| {
                        !ritual_pats
                            .iter()
                            .any(|pat| crate::scope::pattern_covers(pat, c))
                    })
                    .collect();
                added.sort();
                added.dedup();
                if !added.is_empty() {
                    allowed.extend(added.iter().cloned());
                    allowed.sort();
                    allowed.dedup();
                    let updated =
                        serde_json::to_string(&allowed).map_err(|e| e.to_string())?;
                    tx.execute(
                        "UPDATE familiars SET allowed=?2 WHERE name=?1",
                        params![fam_name, updated],
                    )
                    .map_err(|e| e.to_string())?;
                    migrated_familiars.push(format!("{fam_name}: +{}", added.join(", ")));
                }
            }
        }
    }

    #[cfg(test)]
    LAST_MIGRATION_16_LOG.with(|c| *c.borrow_mut() = None);

    let mut log_lines: Vec<String> = Vec::new();
    if unparsed > 0 {
        log_lines.push(format!(
            "summonr core: migration 16 left {unparsed} summon(s) with unparseable legacy familiar values as principal_id=NULL"
        ));
    }
    if let Some(e) = org_read_err {
        log_lines.push(format!(
            "summonr core: migration 16 skipped familiar child backfill because org state could not be read: {e}"
        ));
    }
    if !migrated_familiars.is_empty() {
        log_lines.push(format!(
            "summonr core: migration 16 added pinned child rituals to familiars: {}",
            migrated_familiars.join("; ")
        ));
    }
    if !log_lines.is_empty() {
        for line in &log_lines {
            eprintln!("{line}");
        }
        #[cfg(test)]
        LAST_MIGRATION_16_LOG.with(|c| *c.borrow_mut() = Some(log_lines.join("\n")));
    }
    Ok(())
}

#[cfg(test)]
thread_local! {
    static LAST_MIGRATION_16_LOG: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
pub(crate) fn last_migration_16_log() -> Option<String> {
    LAST_MIGRATION_16_LOG.with(|c| c.borrow().clone())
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

#[derive(Default)]
struct MigrationStepUsage {
    unconditional_holds: usize,
    conditional_holds: usize,
    unheld: usize,
    open_targets: usize,
}

fn collect_migration_usage(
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

/// Migration 13: record why petitions were held (`held_by`) and learn approval
/// floors and `open_targets` on existing current-hash standing grants without
/// changing behaviour.
pub(crate) fn add_grant_floors(
    tx: &rusqlite::Transaction<'_>,
    key: &crate::keys::Keypair,
    cfg: &Config,
) -> Result<(), String> {
    add_column(tx, "petitions", "held_by", "TEXT")?;

    let latest_rituals: Vec<(String, String, String)> = {
        let mut st = tx
            .prepare(
                "SELECT r.name, r.hash, r.def FROM rituals r
                 WHERE r.version = (SELECT MAX(version) FROM rituals WHERE name = r.name)
                 ORDER BY r.name",
            )
            .map_err(|e| e.to_string())?;
        let rows = st
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())?
    };

    let mut report_items: Vec<Value> = Vec::new();

    for (ritual_name, current_hash, def_json) in latest_rituals {
        let current_rows: Vec<(String, i64)> = {
            let mut st = tx
                .prepare(
                    "SELECT grant_json, created FROM grants
                     WHERE ritual = ?1 AND ritual_hash = ?2
                     ORDER BY rowid",
                )
                .map_err(|e| e.to_string())?;
            let rows = st
                .query_map(params![ritual_name, current_hash], |row| {
                    Ok((row.get(0)?, row.get(1)?))
                })
                .map_err(|e| e.to_string())?;
            rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())?
        };
        if current_rows.is_empty() {
            continue;
        }
        let Ok(def) = serde_json::from_str::<Ritual>(&def_json) else {
            continue;
        };
        let mut usage: std::collections::BTreeMap<(String, String), MigrationStepUsage> =
            std::collections::BTreeMap::new();
        let mut visiting = HashSet::new();
        let mut unresolved_child = false;
        collect_migration_usage(tx, &def.steps, 0, &mut visiting, &mut usage, &mut unresolved_child)?;
        collect_migration_usage(tx, &def.finally, 0, &mut visiting, &mut usage, &mut unresolved_child)?;

        if unresolved_child {
            for (raw_json, _) in &current_rows {
                if let Ok(grant) = serde_json::from_str::<Grant>(raw_json) {
                    if reagent::is_write_effect(Some(cfg), &grant.reagent, &grant.action) {
                        report_items.push(json!({
                            "ritual": ritual_name,
                            "hash": current_hash,
                            "grant": grant.describe(),
                            "reason": "unresolved_child",
                        }));
                    }
                }
            }
            continue;
        }

        for (raw_json, created) in current_rows {
            let Ok(grant) = serde_json::from_str::<Grant>(&raw_json) else {
                continue;
            };
            if !reagent::is_write_effect(Some(cfg), &grant.reagent, &grant.action) {
                continue;
            }
            let Some(u) = usage.get(&(grant.reagent.clone(), grant.action.clone())) else {
                continue;
            };
            let mut updated = grant.clone();
            if u.unconditional_holds > 0 && u.conditional_holds == 0 && u.unheld == 0 {
                updated.hold = ritual::Floor::Always;
            } else if u.unconditional_holds > 0 || u.conditional_holds > 0 {
                let reason = if u.conditional_holds > 0 {
                    "conditional_hold"
                } else {
                    "mixed_held_and_unheld"
                };
                report_items.push(json!({
                    "ritual": ritual_name,
                    "hash": current_hash,
                    "grant": grant.describe(),
                    "reason": reason,
                }));
            }
            if u.open_targets > 0 {
                updated.open_targets = true;
                // Propagate `open_targets: true` to same-scope rows at every
                // hash of this ritual so the cross-hash read-side AND does not
                // cancel the confirmed open_target permission after upgrade.
                let other_rows: Vec<(String, Option<String>, i64)> = {
                    let mut st = tx
                        .prepare(
                            "SELECT grant_json, ritual_hash, created FROM grants
                             WHERE ritual = ?1 AND ritual_hash IS NOT ?2",
                        )
                        .map_err(|e| e.to_string())?;
                    let rows = st
                        .query_map(params![ritual_name, current_hash], |row| {
                            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
                        })
                        .map_err(|e| e.to_string())?;
                    rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())?
                };
                for (other_raw, other_hash, other_created) in other_rows {
                    let Ok(mut other_grant) = serde_json::from_str::<Grant>(&other_raw) else {
                        continue;
                    };
                    if other_grant.same_scope(&grant) && !other_grant.open_targets {
                        other_grant.open_targets = true;
                        let other_new =
                            serde_json::to_string(&other_grant).map_err(|e| e.to_string())?;
                        tx.execute(
                            "DELETE FROM grants WHERE ritual = ?1 AND ritual_hash IS ?2 AND grant_json = ?3",
                            params![ritual_name, other_hash, other_raw],
                        )
                        .map_err(|e| e.to_string())?;
                        tx.execute(
                            "INSERT OR IGNORE INTO grants (ritual, grant_json, created, ritual_hash) VALUES (?1, ?2, ?3, ?4)",
                            params![ritual_name, other_new, other_created, other_hash],
                        )
                        .map_err(|e| e.to_string())?;
                    }
                }
            }
            if updated != grant {
                let new_json = serde_json::to_string(&updated).map_err(|e| e.to_string())?;
                tx.execute(
                    "DELETE FROM grants WHERE ritual = ?1 AND ritual_hash = ?2 AND grant_json = ?3",
                    params![ritual_name, current_hash, raw_json],
                )
                .map_err(|e| e.to_string())?;
                tx.execute(
                    "INSERT OR IGNORE INTO grants (ritual, grant_json, created, ritual_hash) VALUES (?1, ?2, ?3, ?4)",
                    params![ritual_name, new_json, created, current_hash],
                )
                .map_err(|e| e.to_string())?;
                audit::append_audit_tx(
                    tx,
                    key,
                    "system:migration",
                    "grant.floor_migrated",
                    &ritual_name,
                    "ok",
                    &json!({
                        "hash": current_hash,
                        "from": grant,
                        "to": updated,
                    }),
                )
                .map_err(|e| e.to_string())?;
            }
        }
    }

    if !report_items.is_empty() {
        let already_reported: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM audit_log WHERE action = 'migration.report' AND target = 'migration:13')",
                [],
                |row| row.get(0),
            )
            .map_err(|e| e.to_string())?;
        if !already_reported {
            audit::append_audit_tx(
                tx,
                key,
                "system:migration",
                "migration.report",
                "migration:13",
                "ok",
                &json!({
                    "migration": 13,
                    "left_never": report_items,
                }),
            )
            .map_err(|e| e.to_string())?;
        }
    }
    Ok(())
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

fn migrate_principal_key_folders(paths: &Paths) -> Result<(), String> {
    let new = paths.config.join("familiars");
    for old in ["principals", "patrons"] {
        let old = paths.config.join(old);
        if old.is_dir() && !new.exists() {
            std::fs::rename(&old, &new).map_err(|e| format!("cannot move {} to {}: {e}", old.display(), new.display()))?;
        }
    }
    Ok(())
}

/// Add a column to an existing table unless it is already there.
fn add_column(db: &rusqlite::Connection, table: &str, column: &str, decl: &str) -> Result<(), String> {
    let present = {
        let mut q = db
            .prepare(&format!("PRAGMA table_info({table})"))
            .map_err(|e| e.to_string())?;
        let names = q
            .query_map([], |r| r.get::<_, String>(1))
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        names.iter().any(|n| n == column)
    };
    if !present {
        db.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {column} {decl}"))
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[cfg(test)]
thread_local! {
    /// Writes this thread committed without their own sync (tests only).
    pub(crate) static RELAXED_WRITES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Run one write with `synchronous=NORMAL` when it need not be durable on its
/// own (the connection is otherwise FULL). Callers hold the database lock.
fn relaxed<T>(
    db: &rusqlite::Connection,
    durable: bool,
    write: impl FnOnce(&rusqlite::Connection) -> rusqlite::Result<T>,
) -> rusqlite::Result<T> {
    if durable {
        return write(db);
    }
    #[cfg(test)]
    RELAXED_WRITES.with(|n| n.set(n.get() + 1));
    db.execute_batch("PRAGMA synchronous=NORMAL")?;
    let out = write(db);
    db.execute_batch("PRAGMA synchronous=FULL")?;
    out
}

#[cfg(test)]
mod pool_tests;
#[cfg(test)]
mod priced_op_tests;
#[cfg(test)]
mod pure_mana_tests;
#[cfg(test)]
mod petition_ttl_tests;
#[cfg(test)]
mod robustness_tests;
#[cfg(test)]
mod grants_tests;
#[cfg(test)]
mod efface_tests;
#[cfg(test)]
mod safe_build_tests;
#[cfg(test)]
mod command_model_tests;
#[cfg(test)]
mod test_home;
#[cfg(test)]
mod perf_bench;
#[cfg(test)]
mod assay_tests;
#[cfg(test)]
mod attune_tests;
#[cfg(test)]
mod petition_tests;
#[cfg(test)]
mod wave2c_tests;
#[cfg(test)]
mod emend_tests;
#[cfg(test)]
mod familiar_tests;
#[cfg(test)]
mod signed_tests;
#[cfg(test)]
mod draft_drill_tests;
#[cfg(test)]
mod epitaph_tests;
#[cfg(test)]
mod sight_tests;
#[cfg(test)]
mod witness_tests;
#[cfg(test)]
mod wave3_tests;
#[cfg(test)]
mod wave4_biba_tests;
#[cfg(test)]
mod pact_tests;
#[cfg(test)]
mod org_tests;
#[cfg(test)]
mod principal_tests;
#[cfg(test)]
mod authority_regression_tests;
#[cfg(test)]
pub(crate) mod repo_tests;

/// Removes what an abstaining step said from one event, for a caller who is
/// not the owner. `sites` are the model sites that abstained in the run; one
/// without a site (an event written before sites were recorded) withholds
/// every model reply in the run.
fn withhold_abstained_event(event: &mut Value, sites: &[Option<String>]) {
    let withheld = || json!({"withheld": true});
    let kind = event["kind"].as_str().unwrap_or("").to_string();
    match kind.as_str() {
        "abstain" => {
            event["text"] = json!("a step abstained");
            if event.get("data").is_some() {
                event["data"] = withheld();
            }
        }
        "item" if event["text"].as_str().is_some_and(|t| t.contains(": abstained")) => {
            event["text"] = json!("an item abstained");
        }
        "model" | "invalid" if !sites.is_empty() => {
            let Some(data) = event.get_mut("data").filter(|d| d.is_object()) else { return };
            let abstained = sites.iter().any(|site| match site {
                Some(site) => data["site"].as_str() == Some(site),
                None => true,
            });
            // An `invalid` event carries a rejected reply and no site.
            if abstained || kind == "invalid" {
                for field in ["response", "payload"] {
                    if data.get(field).is_some() {
                        data[field] = withheld();
                    }
                }
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod supervisor_tests {
    use super::*;

    #[test]
    fn detects_systemd_supervisor_and_unit_from_env_and_cgroup() {
        let user_mgr_cg = Some("0::/user.slice/user-1000.slice/user@1000.service/init.scope\n");

        // Without INVOCATION_ID or NOTIFY_SOCKET, never claims systemd even with a .service cgroup.
        assert_eq!(
            detect_supervisor_from(
                None,
                None,
                Some("0::/system.slice/summonr-core.service\n"),
                1,
                Some("systemd\n"),
                None,
            ),
            None
        );
        // Any Type=simple system service unit (regardless of name) with INVOCATION_ID and ppid == 1.
        let sys = detect_supervisor_from(
            Some("abc123"),
            None,
            Some("0::/system.slice/my-core.service\n"),
            1,
            Some("systemd\n"),
            None,
        )
        .unwrap();
        assert_eq!(sys.kind, "systemd");
        assert_eq!(sys.unit, "my-core.service");
        assert!(!sys.user_unit);
        assert_eq!(sys.restart_command(), "sudo systemctl restart my-core");
        assert_eq!(sys.stop_command(), "sudo systemctl stop my-core");

        // User service unit whose parent is the systemd --user manager.
        let usr = detect_supervisor_from(
            Some("abc123"),
            None,
            Some("0::/user.slice/user-1000.slice/user@1000.service/app.slice/summonr-core.service\n"),
            1001,
            Some("systemd\n"),
            user_mgr_cg,
        )
        .unwrap();
        assert_eq!(usr.kind, "systemd");
        assert!(usr.user_unit);
        assert_eq!(usr.unit, "summonr-core.service");
        assert_eq!(usr.restart_command(), "systemctl --user restart summonr-core");
        assert_eq!(usr.stop_command(), "systemctl --user stop summonr-core");

        // A desktop scope under user@1000.service must never match user@1000.service
        // and reports `unknown`, not `systemd`.
        let desktop = detect_supervisor_from(
            Some("leaked-id"),
            None,
            Some("0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-kitty-1234.scope\n"),
            4242,
            Some("bash\n"),
            Some("0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-kitty-1234.scope\n"),
        )
        .unwrap();
        assert_eq!(desktop.kind, "unknown");
        assert_eq!(desktop.unit, "app-kitty-1234.scope");

        // The user@1000.service manager cgroup itself is never treated as a supervised service unit.
        let mgr = detect_supervisor_from(
            Some("leaked-id"),
            None,
            Some("0::/user.slice/user-1000.slice/user@1000.service\n"),
            1001,
            Some("systemd\n"),
            user_mgr_cg,
        )
        .unwrap();
        assert_eq!(mgr.kind, "unknown");
        assert_eq!(mgr.unit, "user@1000.service");

        // A child process spawned inside another service (e.g. a shell under sshd.service,
        // where ppid is not PID 1) is not the unit's main process and reports `unknown`.
        let ssh = detect_supervisor_from(
            Some("leaked-id"),
            None,
            Some("0::/system.slice/sshd.service\n"),
            4242,
            Some("sshd\n"),
            Some("0::/system.slice/sshd.service\n"),
        )
        .unwrap();
        assert_eq!(ssh.kind, "unknown");
        assert_eq!(ssh.unit, "sshd.service");
    }
}
