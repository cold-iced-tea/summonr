//! Core RPC handlers and execution hooks for Pitch #6 — Anathem Concent
//! Clock-Rate Isolation (`apert_open`, `apert_close`, `apert_status`).
//!
//! Security boundaries:
//! - `apert_open` and `apert_close` are strictly owner-only (`PrincipalId::Owner`),
//!   enforced pre-transaction with `RpcErr::new("not_authorized", 4, ...)` before
//!   touching `state/apert.json`.
//! - Expired `apert` windows (`now_ms >= expires_at`) fail closed (treated as `Closed`).
//! - `apert_close` runs deterministic 0-token `vow` checks FIRST (`scry pierce`)
//!   and seals all batched offerings in ONE single multi-item pass; if ANY required
//!   `vow` returns `glamour`, `unfathomed`, or the verifier is unavailable, `apert_close`
//!   fails closed (exit 15) leaving `state/apert.json` unsealed.

use super::*;
use crate::apert::{
    evaluate_apert_close, extract_write_target_paths_checked, load_apert_file,
    load_cloister_policy_checked, load_cloister_policy_union, save_apert_file, validate_cloister_name,
    ApertFile, ApertState, CloisterPolicy,
    BatchedOffering, ScryVowCli, VowVerifier, DEFAULT_APERT_DURATION_MS, MAX_APERT_DURATION_MS,
};
use crate::sidecar::validate_record_id;
use summonr_authority::biba::{IntegrityEnvelope, IntegritySink};
use std::path::PathBuf;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ApertOpenReq {
    #[serde(default)]
    cloister: Option<String>,
    #[serde(default)]
    cloisters: Vec<String>,
    #[serde(default)]
    duration_ms: Option<i64>,
    #[serde(default)]
    required_vows: Vec<String>,
    #[serde(default)]
    repo_root: Option<String>,
}

impl requests::Validate for ApertOpenReq {
    fn validate(&self) -> Result<(), String> {
        if self.cloister.is_none() && self.cloisters.is_empty() {
            return Err("apert_open requires at least one cloister name (`cloister` or `cloisters`)".into());
        }
        if let Some(c) = &self.cloister {
            validate_cloister_name(c).map_err(|e| e.message)?;
        }
        for c in &self.cloisters {
            validate_cloister_name(c).map_err(|e| e.message)?;
        }
        if let Some(d) = self.duration_ms {
            if !(1_000..=MAX_APERT_DURATION_MS).contains(&d) {
                return Err(format!(
                    "duration_ms must be between 1000 ms and {MAX_APERT_DURATION_MS} ms"
                ));
            }
        }
        for v in &self.required_vows {
            validate_record_id(v, "vow").map_err(|e| e.message)?;
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ApertCloseReq {
    #[serde(default)]
    repo_root: Option<String>,
}

impl requests::Validate for ApertCloseReq {
    fn validate(&self) -> Result<(), String> {
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ApertStatusReq {
    #[serde(default)]
    repo_root: Option<String>,
}

impl requests::Validate for ApertStatusReq {
    fn validate(&self) -> Result<(), String> {
        Ok(())
    }
}

impl Core {
    /// Owner-only RPC: open an `apert` change window for one or more named cloisters.
    pub(super) fn apert_open(&self, params: Value) -> Result<Value, RpcErr> {
        self.apert_open_at(params, now_ms())
    }

    pub(crate) fn apert_open_at(&self, params: Value, now: i64) -> Result<Value, RpcErr> {
        // Strict pre-transaction owner check (P6-T2).
        require_owner_for("apert_open")?;
        let req: ApertOpenReq = decode(params)?;

        let mut cloisters = Vec::new();
        if let Some(c) = req.cloister {
            cloisters.push(validate_cloister_name(&c)?);
        }
        for c in req.cloisters {
            let clean = validate_cloister_name(&c)?;
            if !cloisters.iter().any(|x| x.eq_ignore_ascii_case(&clean)) {
                cloisters.push(clean);
            }
        }

        let repo_path = req.repo_root.as_deref().map(PathBuf::from);
        let policy = load_cloister_policy_checked(repo_path.as_deref())?;

        let mut required_vows = policy.required_vows_for(&cloisters);
        for v in req.required_vows {
            if !required_vows.contains(&v) {
                required_vows.push(v);
            }
        }
        required_vows.sort();

        let duration = req.duration_ms.unwrap_or(DEFAULT_APERT_DURATION_MS);
        let expires_at = now.saturating_add(duration);
        let apert_id = format!("apert-{now}-{}", std::process::id());

        let mut file = load_apert_file(&self.paths.state)?;
        if file.is_effectively_open(now) {
            let active_id = match &file.state {
                ApertState::Open { apert_id, .. } => apert_id.as_str(),
                ApertState::Closed => "",
            };
            return Err(RpcErr::conflict(format!(
                "apert window `{active_id}` is already open; close it before opening a new window"
            )));
        }
        let pending = file.batched_offerings.clone();
        file.state = ApertState::Open {
            apert_id: apert_id.clone(),
            cloisters: cloisters.clone(),
            opened_by: "owner".to_string(),
            opened_at: now,
            expires_at,
            batched_offerings: pending,
            required_vows: required_vows.clone(),
        };
        save_apert_file(&self.paths.state, &file)?;

        self.record_audit(
            "apert.open",
            &apert_id,
            "open",
            json!({
                "cloisters": cloisters,
                "expires_at": expires_at,
                "required_vows": required_vows,
            }),
        );

        Ok(json!({
            "format": file.format,
            "apert_id": apert_id,
            "status": "open",
            "opened_by": "owner",
            "cloisters": cloisters,
            "opened_at": now,
            "expires_at": expires_at,
            "required_vows": required_vows,
            "batched_offerings": file.batched_offerings,
            "policy_source": policy.policy_source,
        }))
    }

    /// Owner-only RPC: close the open `apert` window after verifying EVERY required
    /// `vow` returns `scry pierce == clear` (0-token deterministic checks first,
    /// sealing all batched offerings in ONE single pass).
    pub(super) fn apert_close(&self, params: Value) -> Result<Value, RpcErr> {
        let cli = ScryVowCli::default();
        self.apert_close_with_verifier(params, &cli, now_ms())
    }

    pub(crate) fn apert_close_with_verifier(
        &self,
        params: Value,
        verifier: &dyn VowVerifier,
        now: i64,
    ) -> Result<Value, RpcErr> {
        // Strict pre-transaction owner check (P6-T2).
        require_owner_for("apert_close")?;
        let req: ApertCloseReq = decode(params)?;

        let mut file = load_apert_file(&self.paths.state)?;
        let (apert_id, required_vows, batched_count) = match &file.state {
            ApertState::Closed => {
                return Err(RpcErr::invalid("apert is already closed"));
            }
            ApertState::Open {
                apert_id,
                required_vows,
                batched_offerings,
                ..
            } => (
                apert_id.clone(),
                required_vows.clone(),
                batched_offerings.len().max(file.batched_offerings.len()),
            ),
        };

        let repo_path = req.repo_root.as_deref().map(PathBuf::from);
        let policy = load_cloister_policy_checked(repo_path.as_deref())?;

        // Exp 22 refinement: deterministic 0-token vow checks FIRST, single batched pass.
        let report = evaluate_apert_close(
            &apert_id,
            &required_vows,
            batched_count,
            &policy,
            repo_path.as_deref(),
            verifier,
            now,
        );

        if !report.sealed {
            self.record_audit(
                "apert.close_refused",
                &apert_id,
                "verification_failed",
                json!({
                    "failing_vows": report.failing_vows,
                    "vow_results": report.vow_results,
                }),
            );
            return Err(RpcErr::new(
                "verification_failed",
                15,
                format!(
                    "apert `{apert_id}` close refused (fail-closed): required vow(s) not clear: [{}]",
                    report.failing_vows.join(", ")
                ),
            ));
        }

        // All required vows returned `clear`: seal the window and clear batched offerings in one pass.
        file.state = ApertState::Closed;
        file.batched_offerings.clear();
        file.last_closed_at = Some(now);
        file.last_close_report = Some(report.clone());
        save_apert_file(&self.paths.state, &file)?;

        self.record_audit(
            "apert.close",
            &apert_id,
            "closed",
            json!({
                "close_passes": report.close_passes,
                "mana_spent": report.mana_spent,
                "batched_sealed_count": report.batched_sealed_count,
                "vow_results": report.vow_results,
            }),
        );

        Ok(json!({
            "format": file.format,
            "status": "closed",
            "report": report,
        }))
    }

    /// Confine an optional caller-supplied `repo_root` strictly to configured
    /// `self.cfg.repos` entries (refusing symlinks and arbitrary filesystem paths).
    fn resolve_configured_apert_repo_root(
        &self,
        requested: Option<&str>,
    ) -> Result<Option<PathBuf>, RpcErr> {
        let Some(raw) = requested.map(str::trim).filter(|s| !s.is_empty()) else {
            return Ok(None);
        };
        if self.cfg.repos.is_empty() {
            return Err(RpcErr::invalid(format!(
                "apert refuses repo_root `{raw}`: no repos configured in config.repos"
            )));
        }
        let mut configured: Vec<(&str, PathBuf)> = Vec::new();
        for (name, repo) in &self.cfg.repos {
            if let Ok(canon) = std::fs::canonicalize(&repo.path) {
                configured.push((name.as_str(), canon));
            }
        }
        if let Some((_, canon)) = configured.iter().find(|(name, _)| *name == raw) {
            return Ok(Some(canon.clone()));
        }
        let req_path = std::path::Path::new(raw);
        if let Ok(meta) = std::fs::symlink_metadata(req_path) {
            if meta.file_type().is_symlink() {
                return Err(RpcErr::invalid(format!(
                    "apert refuses symlinked repo_root `{raw}`"
                )));
            }
        }
        let canon_req = std::fs::canonicalize(req_path)
            .map_err(|e| RpcErr::invalid(format!("cannot canonicalize apert repo_root `{raw}`: {e}")))?;
        if configured
            .iter()
            .any(|(_, root)| canon_req == *root || canon_req.starts_with(root))
        {
            return Ok(Some(canon_req));
        }
        Err(RpcErr::invalid(format!(
            "apert refuses repo_root `{raw}` outside configured config.repos"
        )))
    }

    /// Read-only RPC: inspect current `apert` state, expiry, batched offerings, and cloister policy.
    pub(super) fn apert_status(&self, params: Value) -> Result<Value, RpcErr> {
        let req: ApertStatusReq = decode(params)?;
        let now = now_ms();
        let file = load_apert_file(&self.paths.state)?;
        let repo_path = self.resolve_configured_apert_repo_root(req.repo_root.as_deref())?;
        let policy = load_cloister_policy_checked(repo_path.as_deref())?;
        let effectively_open = file.is_effectively_open(now);
        let expired = file.is_expired(now);
        Ok(json!({
            "format": file.format,
            "effectively_open": effectively_open,
            "expired": expired,
            "state": file.state,
            "batched_offerings": file.batched_offerings,
            "last_closed_at": file.last_closed_at,
            "last_close_report": file.last_close_report,
            "policy_source": policy.policy_source,
            "cloisters_configured": policy.cloisters,
        }))
    }

    /// Execution chokepoint called by `exec.rs` on every write operation (including
    /// child rituals, fallbacks, and unified patches). Returns `Some((uncovered_cloisters, target_paths))`
    /// when the write targets a protected `cloister` path outside an open, non-expired `apert`.
    pub(crate) fn check_cloister_apert_hold(
        &self,
        op: &str,
        args: &Value,
    ) -> Option<(Vec<String>, Vec<String>)> {
        let target_paths = match extract_write_target_paths_checked(op, args) {
            Ok(paths) => paths,
            Err(sentinel) => {
                return Some((
                    vec!["cloister-arg-depth-exceeded".to_string()],
                    vec![sentinel.to_string()],
                ));
            }
        };

        // Fail closed: if the write names an unknown repo, or a touched repo's
        // `.scry-wards.toml` is symlinked, oversized, or malformed, escalate
        // immediately to a `cloister_apert` hold.
        let Ok(policy) = self.cloister_policy_for(args, &target_paths) else {
            let targets = if target_paths.is_empty() {
                vec![".scry-wards.toml".to_string()]
            } else {
                target_paths
            };
            return Some((vec!["cloister-policy-invalid".to_string()], targets));
        };

        if target_paths.is_empty() {
            return None;
        }

        let crossed = policy.matched_inward_cloisters(&target_paths);
        if crossed.is_empty() {
            return None;
        }

        // Fail closed: if `state/apert.json` cannot be read (e.g. symlink/corrupt),
        // treat `apert` as Closed so the write is held rather than executed!
        let file = load_apert_file(&self.paths.state).unwrap_or_else(|_| ApertFile::default());
        let now = now_ms();
        let uncovered: Vec<String> = crossed
            .into_iter()
            .filter(|c| !file.is_open_for(c, now))
            .collect();
        if uncovered.is_empty() {
            None
        } else {
            Some((uncovered, target_paths))
        }
    }

    /// The cloister policy for one write: the built-in cloisters unioned with
    /// the wards of every configured repo the write touches. Wards come ONLY
    /// from configured `self.cfg.repos` roots, never from a caller's `root`.
    ///
    /// A repo is touched when the write names it (`repo`), or when its `root`,
    /// `cwd`, or any target path lies inside the repo's path, compared both
    /// lexically and after resolving symlinks. A write with no `repo` argument
    /// is therefore still checked against the repo it writes into. An unknown
    /// `repo` name or an unreadable wards file is an error (fail closed).
    fn cloister_policy_for(&self, args: &Value, target_paths: &[String]) -> Result<CloisterPolicy, RpcErr> {
        let mut touched: BTreeSet<PathBuf> = BTreeSet::new();
        match args.get("repo") {
            None | Some(Value::Null) => {}
            Some(Value::String(name)) => {
                let repo = self.cfg.repos.get(name).ok_or_else(|| {
                    RpcErr::invalid(format!("write names unknown repo `{name}`"))
                })?;
                touched.insert(PathBuf::from(&repo.path));
            }
            Some(_) => return Err(RpcErr::invalid("write `repo` must be a repo name")),
        }
        let mut places: Vec<PathBuf> = target_paths.iter().map(|t| Path::new("/").join(t)).collect();
        collect_root_args(args, 0, &mut places);
        let mut place_forms: Vec<PathBuf> = Vec::new();
        for place in &places {
            place_forms.push(lexical_abs(place));
            if let Some(real) = resolve_through_existing(place) {
                place_forms.push(real);
            }
        }
        for repo in self.cfg.repos.values() {
            let repo_path = Path::new(&repo.path);
            let mut repo_forms = vec![lexical_abs(repo_path)];
            if let Ok(real) = std::fs::canonicalize(repo_path) {
                repo_forms.push(real);
            }
            if place_forms.iter().any(|p| repo_forms.iter().any(|r| p.starts_with(r))) {
                touched.insert(repo_path.to_path_buf());
            }
        }
        load_cloister_policy_union(&touched.into_iter().collect::<Vec<_>>())
    }

    /// [`Core::check_cloister_apert_hold`] plus a Biba gate on the cloister
    /// boundary: a write into a protected cloister whose `apert` window IS open
    /// is still held unless `envelope` reaches the `orth_boundary` sink, with
    /// any endorsement issued by one of `allowed_verifiers`.
    ///
    /// Returns the same `(cloisters, target_paths)` shape; an integrity hold
    /// names the sentinel cloister `cloister-integrity-violation`.
    pub fn check_cloister_apert_integrity_hold<T>(
        &self,
        op: &str,
        args: &Value,
        envelope: &IntegrityEnvelope<T>,
        allowed_verifiers: &[&str],
    ) -> Option<(Vec<String>, Vec<String>)> {
        if let Some(hold) = self.check_cloister_apert_hold(op, args) {
            return Some(hold);
        }
        // The plain check already held on unreadable args or policy.
        let target_paths = extract_write_target_paths_checked(op, args).ok()?;
        let policy = self.cloister_policy_for(args, &target_paths).ok()?;
        if target_paths.is_empty() || policy.matched_inward_cloisters(&target_paths).is_empty() {
            return None;
        }
        match envelope.check_flow_verified(IntegritySink::OrthBoundary, allowed_verifiers) {
            Ok(()) => None,
            Err(_) => Some((vec!["cloister-integrity-violation".to_string()], target_paths)),
        }
    }

    /// Record a held inward cloister write as a batched `offering` in `state/apert.json`.
    pub(crate) fn queue_cloister_offering(
        &self,
        petition_id: &str,
        op: &str,
        cloisters: Vec<String>,
        target_paths: Vec<String>,
    ) {
        let now = now_ms();
        let offering = BatchedOffering {
            offering_id: format!("off-{petition_id}"),
            petition_id: petition_id.to_string(),
            operation: op.to_string(),
            cloisters,
            target_paths,
            queued_at: now,
        };
        if let Ok(mut file) = load_apert_file(&self.paths.state) {
            file.queue_offering(offering);
            let _ = save_apert_file(&self.paths.state, &file);
        }
    }
}

/// Every `root`/`cwd` string in a write's arguments (bounded depth).
fn collect_root_args(v: &Value, depth: usize, out: &mut Vec<PathBuf>) {
    if depth >= 16 {
        return;
    }
    match v {
        Value::Object(m) => {
            for (k, x) in m {
                if let ("root" | "cwd", Value::String(s)) = (k.as_str(), x) {
                    out.push(Path::new("/").join(s.trim_start_matches('/')));
                }
                collect_root_args(x, depth + 1, out);
            }
        }
        Value::Array(a) => a.iter().for_each(|x| collect_root_args(x, depth + 1, out)),
        _ => {}
    }
}

/// `path` made absolute with `.` and `..` resolved lexically.
fn lexical_abs(path: &Path) -> PathBuf {
    let mut out = PathBuf::from("/");
    for c in path.components() {
        match c {
            std::path::Component::Normal(n) => out.push(n),
            std::path::Component::ParentDir => {
                out.pop();
            }
            _ => {}
        }
    }
    out
}

/// `path` with its longest existing ancestor resolved through symlinks and
/// the rest appended, so a target that does not exist yet still resolves.
fn resolve_through_existing(path: &Path) -> Option<PathBuf> {
    let abs = lexical_abs(path);
    let mut base = abs.as_path();
    let mut rest: Vec<&std::ffi::OsStr> = Vec::new();
    loop {
        if let Ok(real) = std::fs::canonicalize(base) {
            let mut out = real;
            for part in rest.iter().rev() {
                out.push(part);
            }
            return Some(out);
        }
        rest.push(base.file_name()?);
        base = base.parent()?;
    }
}
