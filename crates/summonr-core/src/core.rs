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
mod startup;
mod runs;
mod tools;
mod host;
mod schema;
pub mod upgrade;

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

pub struct Core {
    /// This core's identity. It signs replies now and, later, receipts.
    pub(crate) key: crate::keys::Keypair,
    /// Why the last signed request was refused (the caller sees a generic error).
    pub(crate) last_refusal: Mutex<Option<String>>,
    /// Rate limiter for unauthenticated signed-request refusal audit/stderr logs.
    pub(crate) refusal_limiter: Mutex<signed::RefusalLimiter>,
    /// Live signed-request nonces per key (see `signed::NonceCounts`).
    pub(crate) nonce_counts: Mutex<signed::NonceCounts>,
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
    /// R8H1: union of all writable roots across the unnarrowed grants of the
    /// root ritual and every ritual it can transitively call.
    pub(crate) writable_roots: Vec<PathBuf>,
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

impl Core {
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
            .open(paths.lock_path())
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
        upgrade::check_schema_not_newer(&db)?;
        db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL;")
            .map_err(|e| startup_recovery(format!("cannot initialize state database: {e}")))?;
        let key = load_or_create_core_key(&paths)?;
        // Never migrate without a verified copy of the database as it was.
        if let Some(backup) = upgrade::backup_before_migration(&db, &paths)? {
            eprintln!(
                "summonr core: backed up the state database to {} before migrating it",
                backup.display()
            );
        }
        schema::migrate_schema(&mut db, &key, &cfg)?;
        upgrade::record_writer(&db)?;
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
        schema::migrate_principal_key_folders(&paths).map_err(startup_recovery)?;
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
        let nonce_counts = signed::NonceCounts::load(&db, crate::util::now_ms())
            .map_err(|e| format!("cannot count signed-request nonces: {e}"))?;
        let core = Arc::new(Core {
            key,
            last_refusal: Mutex::new(None),
            refusal_limiter: Mutex::new(signed::RefusalLimiter::new()),
            nonce_counts: Mutex::new(nonce_counts),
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
            supervisor: Mutex::new(host::detect_supervisor()),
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

    /// Test seam: runs once, on this thread, right after a host path has been
    /// checked and before the file is opened, so a test can swap a parent
    /// directory for a symlink in exactly the window a race would use.
    #[cfg(test)]
    pub(crate) fn set_after_host_path_check(f: impl FnOnce() + 'static) {
        AFTER_HOST_PATH_CHECK.with(|h| *h.borrow_mut() = Some(Box::new(f)));
    }

    #[cfg(test)]
    pub(crate) fn after_host_path_check() {
        if let Some(f) = AFTER_HOST_PATH_CHECK.with(|h| h.borrow_mut().take()) {
            f();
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

        // Resolve the parent once and open the file relative to that handle,
        // so swapping a parent directory for a symlink after the check cannot
        // redirect the read; `O_NOFOLLOW` covers the last component.
        let (dir, name) = crate::pinned_dir::PinnedDir::parent_of(path)
            .map_err(|e| RpcErr::not_found(format!("cannot read {}: {e}", path.display())))?;
        let canon = dir.display_path(&name);
        self.authorize(who, &principal::Act::ReadPath { path: &canon })?;
        #[cfg(test)]
        Self::after_host_path_check();

        let file = dir
            .open_read(&name)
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
}

/// Refuse `method` unless the current principal is the owner.
fn require_owner_for(method: &str) -> Result<(), RpcErr> {
    let who = principal::require_principal()?;
    if !matches!(who, principal::PrincipalId::Owner) {
        return Err(RpcErr::new(
            "not_authorized",
            4,
            format!("`{method}` requires the owner principal; non-owner `{who}` is denied"),
        ));
    }
    Ok(())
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
    let db = upgrade::open_state_db_with_flags(&paths.db(), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(RpcErr::storage)?;
    if let Some(last) = recorded_writer_version(&db).map_err(storage_error)?.filter(|last| last != version) {
        let writer = upgrade::recorded_writer(&db).map_err(storage_error)?.unwrap_or(last);
        return Err(RpcErr::new("core_version_mismatch", 8, format!(
            "MCP binary version {version} (build {}) differs from database writer version {writer}\nnext: {}",
            crate::build_info::label(),
            crate::rpc::VERSION_FIX,
        )));
    }
    // Same crate version, different builds: the case version numbers alone
    // could not tell apart. Builds without a recorded commit are not compared.
    let mine = crate::build_info::label();
    if let Some(writer) = upgrade::recorded_writer(&db).map_err(storage_error)? {
        let known = |b: &str| !b.ends_with("+unknown") && !b.contains("(build not recorded)");
        if known(&writer) && known(&mine) && writer != mine {
            return Err(RpcErr::new("core_version_mismatch", 8, format!(
                "MCP binary build {mine} differs from database writer build {writer}\nnext: {}",
                crate::rpc::VERSION_FIX,
            )));
        }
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

/// The state database schema this binary reads and writes. Changing it
/// requires a crate version bump (see `schema_release_tests`).
pub const SCHEMA_VERSION: i64 = 21;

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

#[cfg(test)]
thread_local! {
    static LAST_MIGRATION_16_LOG: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
pub(crate) fn last_migration_16_log() -> Option<String> {
    LAST_MIGRATION_16_LOG.with(|c| c.borrow().clone())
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
        let mut usage: std::collections::BTreeMap<(String, String), schema::MigrationStepUsage> =
            std::collections::BTreeMap::new();
        let mut visiting = HashSet::new();
        let mut unresolved_child = false;
        schema::collect_migration_usage(tx, &def.steps, 0, &mut visiting, &mut usage, &mut unresolved_child)?;
        schema::collect_migration_usage(tx, &def.finally, 0, &mut visiting, &mut usage, &mut unresolved_child)?;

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

#[cfg(test)]
thread_local! {
    static AFTER_HOST_PATH_CHECK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}
