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
        self.check_cloister_apert_hold_with_deadline(op, args, None)
    }

    pub(crate) fn check_cloister_apert_hold_with_deadline(
        &self,
        op: &str,
        args: &Value,
        deadline: Option<std::time::Instant>,
    ) -> Option<(Vec<String>, Vec<String>)> {
        let scope = match self.write_scope(op, args, deadline) {
            Ok(scope) => scope,
            Err(hold) => return Some(hold),
        };
        let crossed = scope.crossed();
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
            let targets = if scope.targets.is_empty() {
                scope.whole_repos.iter().map(|r| r.display().to_string()).collect()
            } else {
                scope.targets
            };
            Some((uncovered, targets))
        }
    }

    /// What one write may change and the cloister policy that applies to
    /// it, or the hold to file when that cannot be worked out (fail closed).
    ///
    /// Target paths come from the arguments. For `cmd.write`, attribution is
    /// strictly additive: we keep `cwd`, `argv` (splitting on `=`, `:`, `,`
    /// and joined `-X` options), and `stdin` token targets so the built-in
    /// cloister policy ALWAYS applies (even with no configured repos or wards);
    /// if `cwd` or a token lies in a configured repo, every built-in and
    /// repo-declared inward cloister of that repo is crossed; and whenever any
    /// configured repo declares cloisters, every `cmd.write` crosses all
    /// cloisters those repos declare regardless of `cwd`, `argv`, `stdin`, or
    /// script. For `git.commit` and `git.merge_ff`, changed paths are derived
    /// with a bounded deadline (for `git.commit`, from the same staged tree
    /// bound by `commit_digest`); any listing error or timeout crosses every
    /// configured and built-in inward cloister (fail closed).
    fn write_scope(
        &self,
        op: &str,
        args: &Value,
        deadline: Option<std::time::Instant>,
    ) -> Result<WriteScope, (Vec<String>, Vec<String>)> {
        let mut targets = match extract_write_target_paths_checked(op, args) {
            Ok(paths) => paths,
            Err(sentinel) => {
                return Err((
                    vec!["cloister-arg-depth-exceeded".to_string()],
                    vec![sentinel.to_string()],
                ));
            }
        };
        let cap = std::time::Instant::now() + std::time::Duration::from_secs(15);
        let git_deadline = Some(deadline.map_or(cap, |d| d.min(cap)));
        // Fail closed: if the write names an unknown repo, or a touched repo's
        // `.scry-wards.toml` is symlinked, oversized, or malformed, escalate
        // immediately to a `cloister_apert` hold.
        let invalid = |targets: &[String]| {
            let targets = if targets.is_empty() {
                vec![".scry-wards.toml".to_string()]
            } else {
                targets.to_vec()
            };
            (vec!["cloister-policy-invalid".to_string()], targets)
        };
        let push = |targets: &mut Vec<String>, p: &Path| {
            let n = crate::apert::normalize_cloister_path(&p.to_string_lossy());
            if !n.is_empty() && !targets.contains(&n) {
                targets.push(n);
            }
        };
        let mut extra_places: Vec<PathBuf> = Vec::new();
        let mut git_paths_unknown = false;
        if op == "cmd.write" {
            let mut has_unboundable_cmd = false;
            let mut push_tokens = |cwd: &Path, cwd_canon: &Path, tok: &str| {
                let mut candidates: Vec<&str> = vec![tok];
                if let Some((_, v)) = tok.split_once('=') {
                    candidates.push(v);
                }
                if tok.len() > 2 && tok.starts_with('-') && tok.is_char_boundary(2) {
                    candidates.push(&tok[2..]);
                }
                let mut split_extra = Vec::new();
                for c in &candidates {
                    for part in c.split(['=', ':', ',']) {
                        if !part.is_empty() {
                            split_extra.push(part);
                        }
                    }
                }
                for v in candidates.into_iter().chain(split_extra).filter(|v| !v.is_empty()) {
                    let joined = cwd.join(v);
                    push(&mut targets, &joined);
                    let joined_c = cwd_canon.join(v);
                    push(&mut targets, &joined_c);
                    if let Some(real) = resolve_through_existing(&joined_c) {
                        push(&mut targets, &real);
                    }
                }
            };
            match crate::reagents::cmd_reagent::rendered_write(&self.cfg, args) {
                Ok((cwd, argv, stdin)) => {
                    let cwd = PathBuf::from(cwd);
                    let cwd_canon = std::fs::canonicalize(&cwd).unwrap_or_else(|_| lexical_abs(&cwd));
                    if !argv
                        .first()
                        .is_some_and(|prog| crate::reagents::cmd_reagent::is_allowlisted_token_binding_program(prog))
                    {
                        has_unboundable_cmd = true;
                    }
                    if crate::reagents::cmd_reagent::path_has_symlink_component(&cwd, ".") {
                        has_unboundable_cmd = true;
                    }
                    for tok in argv.iter().skip(1) {
                        if tok.chars().any(char::is_whitespace) {
                            has_unboundable_cmd = true;
                        }
                        let candidate = if let Some((_, rhs)) = tok.split_once('=') {
                            if tok.starts_with('-') { rhs } else { tok.as_str() }
                        } else if tok.starts_with('-') {
                            ""
                        } else {
                            tok.as_str()
                        };
                        if !candidate.is_empty()
                            && crate::reagents::cmd_reagent::path_has_symlink_component(&cwd, candidate)
                        {
                            has_unboundable_cmd = true;
                        }
                        push_tokens(&cwd, &cwd_canon, tok);
                    }
                    if let Some(prog) = argv.first() {
                        push_tokens(&cwd, &cwd_canon, prog);
                    }
                    if let Some(body) = stdin {
                        has_unboundable_cmd = true;
                        for tok in body.split_whitespace() {
                            push_tokens(&cwd, &cwd_canon, tok);
                        }
                    }
                    extra_places.push(cwd);
                    extra_places.push(cwd_canon);
                }
                Err(_) => {
                    if let Some(c) = args
                        .get("command")
                        .and_then(Value::as_str)
                        .and_then(|c| self.cfg.commands.get(c))
                    {
                        if !crate::reagents::cmd_reagent::is_allowlisted_token_binding_program(&c.program)
                            || c.stdin.is_some()
                        {
                            has_unboundable_cmd = true;
                        }
                        let p = PathBuf::from(&c.cwd);
                        let pc = std::fs::canonicalize(&p).unwrap_or_else(|_| lexical_abs(&p));
                        extra_places.push(p);
                        extra_places.push(pc);
                    }
                }
            }
            let Ok(touched) = self.touched_repos(args, &targets, &extra_places, git_deadline) else {
                return Err(invalid(&targets));
            };
            let all_repos: Vec<PathBuf> = self
                .cfg
                .repos
                .values()
                .map(|r| PathBuf::from(&r.path))
                .collect();
            let Ok(policy) = load_cloister_policy_union(&all_repos) else {
                return Err(invalid(&targets));
            };
            let builtin: BTreeSet<String> = crate::apert::CloisterPolicy::default_policy()
                .cloisters
                .into_iter()
                .map(|c| c.name)
                .collect();
            let mut whole_repo_cloisters = BTreeSet::new();
            let mut whole_repos = Vec::new();
            // 1. NM3: a canonicalised cwd or argv token inside a configured repo
            //    crosses ALL of that repo's built-in and inward cloisters.
            for root in &touched {
                let Ok(own) = crate::apert::load_cloister_policy_checked(Some(root)) else {
                    return Err(invalid(&targets));
                };
                let names: Vec<String> = own
                    .cloisters
                    .into_iter()
                    .filter(|c| c.inward_requires_apert)
                    .map(|c| c.name)
                    .collect();
                if !names.is_empty() {
                    if !whole_repos.contains(root) {
                        whole_repos.push(root.clone());
                    }
                    whole_repo_cloisters.extend(names);
                }
            }
            // 2. M1: whenever any configured repo declares its own cloisters,
            //    every `cmd.write` crosses those declared cloisters regardless
            //    of cwd, argv, stdin, or script.
            for root in &all_repos {
                let Ok(own) = crate::apert::load_cloister_policy_checked(Some(root)) else {
                    return Err(invalid(&targets));
                };
                let names: Vec<String> = own
                    .cloisters
                    .into_iter()
                    .filter(|c| c.inward_requires_apert && !builtin.contains(&c.name))
                    .map(|c| c.name)
                    .collect();
                if !names.is_empty() {
                    if !whole_repos.contains(root) {
                        whole_repos.push(root.clone());
                    }
                    whole_repo_cloisters.extend(names);
                }
            }
            // 3. NM3 + RM1 + R8H3: an interpreter program, any `stdin` parameter,
            //    or a script token (whitespace in argv) is unboundable and crosses
            //    all built-in inward cloisters.
            //    R8H3: also compare resolved absolute tokens against resolved
            //    cloister locations beneath them (including tokens that resolve
            //    to `cwd` or an ancestor of `cwd`, and `cp -r SRC/. DST` where
            //    `DST` is `.`, `<cwd>`, or `../<dir>`).
            let mut r8h3_cloisters: BTreeSet<String> = BTreeSet::new();
            if let Ok((cwd_s, argv, _)) = crate::reagents::cmd_reagent::rendered_write(&self.cfg, args) {
                let cwd_p = PathBuf::from(&cwd_s);
                let cwd_c = std::fs::canonicalize(&cwd_p).unwrap_or_else(|_| lexical_abs(&cwd_p));
                for tok in argv.iter().skip(1) {
                    if tok.starts_with('-') && !tok.contains('=') {
                        continue;
                    }
                    let raw = if tok.starts_with('-') {
                        tok.split_once('=').map(|(_, v)| v).unwrap_or("")
                    } else {
                        tok.as_str()
                    };
                    if raw.is_empty() {
                        continue;
                    }
                    let joined = cwd_c.join(raw);
                    let resolved = resolve_through_existing(&joined).unwrap_or_else(|| lexical_abs(&joined));
                    // If `resolved` is `cwd` or an ancestor of `cwd`, or is an
                    // existing directory, do a bounded walk beneath it to detect
                    // any built-in/inward cloister below it; fail closed if the
                    // walk hits its bound.
                    let is_cwd_or_ancestor = cwd_c == resolved || cwd_c.starts_with(&resolved);
                    if is_cwd_or_ancestor || resolved.is_dir() {
                        match find_cloisters_under_dir(&resolved, &policy) {
                            Some(found) => r8h3_cloisters.extend(found),
                            None => {
                                // Incomplete bounded walk -> fail closed on every
                                // built-in inward cloister.
                                for c in &policy.cloisters {
                                    if c.inward_requires_apert && builtin.contains(&c.name) {
                                        r8h3_cloisters.insert(c.name.clone());
                                    }
                                }
                            }
                        }
                    }
                }
            }
            whole_repo_cloisters.extend(r8h3_cloisters);
            if has_unboundable_cmd {
                for c in &policy.cloisters {
                    if c.inward_requires_apert && builtin.contains(&c.name) {
                        whole_repo_cloisters.insert(c.name.clone());
                    }
                }
            }
            return Ok(WriteScope {
                targets,
                policy,
                whole_repo_cloisters,
                whole_repos,
            });
        }
        if matches!(op, "git.commit" | "git.merge_ff") {
            let tool = &op["git.".len()..];
            match crate::git_reagent::write_changed_paths(&self.cfg, tool, args, git_deadline) {
                Ok(paths) => paths.iter().for_each(|p| push(&mut targets, p)),
                Err(_) => git_paths_unknown = true,
            }
        }
        let Ok(touched) = self.touched_repos(args, &targets, &extra_places, git_deadline) else {
            return Err(invalid(&targets));
        };
        let Ok(policy) = load_cloister_policy_union(&touched) else {
            return Err(invalid(&targets));
        };
        let mut whole_repo_cloisters = BTreeSet::new();
        let mut whole_repos = Vec::new();
        // RH3 + Round 7 Addendum: hold writes to `.gitattributes` files that
        // declare a filter, diff, or merge driver, and hold writes to
        // `~/.ssh/**`, `~/.gitconfig`, and `$XDG_CONFIG_HOME/git/**`.
        if op.starts_with("file.") {
            if targets
                .iter()
                .any(|t| Path::new(t).file_name().is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case(".gitattributes")))
            {
                let body = args.get("text").and_then(Value::as_str).unwrap_or("");
                let bl = body.to_ascii_lowercase();
                if bl.contains("filter=") || bl.contains("diff=") || bl.contains("merge=") {
                    whole_repo_cloisters.insert("gitattributes-driver".to_string());
                }
            }
            let norm_target = |t: &str| {
                let p = Path::new(t);
                std::fs::canonicalize(p).unwrap_or_else(|_| lexical_abs(p))
            };
            let mut protected_dirs: Vec<(PathBuf, &'static str)> = Vec::new();
            let mut protected_files: Vec<(PathBuf, &'static str)> = Vec::new();
            if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
                let hc = std::fs::canonicalize(&home).unwrap_or(home);
                protected_dirs.push((hc.join(".ssh"), "owner-ssh"));
                protected_dirs.push((hc.join(".config/git"), "owner-git-config"));
                protected_files.push((hc.join(".gitconfig"), "owner-git-config"));
            }
            if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from) {
                if !xdg.as_os_str().is_empty() {
                    let xc = std::fs::canonicalize(&xdg).unwrap_or(xdg);
                    protected_dirs.push((xc.join("git"), "owner-git-config"));
                }
            }
            for t in &targets {
                let nt = norm_target(t);
                for (dir, name) in &protected_dirs {
                    let nd = std::fs::canonicalize(dir).unwrap_or_else(|_| lexical_abs(dir));
                    if nt == nd || nt.starts_with(&nd) {
                        whole_repo_cloisters.insert((*name).to_string());
                    }
                }
                for (f, name) in &protected_files {
                    let nf = std::fs::canonicalize(f).unwrap_or_else(|_| lexical_abs(f));
                    if nt == nf {
                        whole_repo_cloisters.insert((*name).to_string());
                    }
                }
            }
        }
        if git_paths_unknown {
            // Fail closed: when git cannot list changed paths (or times out),
            // cross the union of every configured and built-in inward cloister.
            for c in &policy.cloisters {
                if c.inward_requires_apert {
                    whole_repo_cloisters.insert(c.name.clone());
                }
            }
            whole_repos.extend(touched.iter().cloned());
        }
        Ok(WriteScope {
            targets,
            policy,
            whole_repo_cloisters,
            whole_repos,
        })
    }

    /// R8H4: Summonr's own config, state (including `ro-index`, `sandbox`,
    /// `summonr.db`, `core.lock`) and runtime directories, plus `$HOME`-relative
    /// defaults resolved from the core process's real environment. Never
    /// writable by a ritual and never allowed to overlap a ritual grant.
    pub(crate) fn summonr_protected_dirs(&self) -> Vec<PathBuf> {
        let mut raw = vec![
            self.paths.config.clone(),
            self.paths.state.clone(),
            self.paths.runtime.clone(),
        ];
        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
            raw.push(home.join(".config/summonr"));
            raw.push(home.join(".local/state/summonr"));
        }
        if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from) {
            if !xdg.as_os_str().is_empty() {
                raw.push(xdg.join("summonr"));
            }
        }
        if let Some(xdg) = std::env::var_os("XDG_STATE_HOME").map(PathBuf::from) {
            if !xdg.as_os_str().is_empty() {
                raw.push(xdg.join("summonr"));
            }
        }
        if let Some(xdg) = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from) {
            if !xdg.as_os_str().is_empty() {
                raw.push(xdg.join("summonr"));
            }
        }
        let mut out = Vec::new();
        for p in raw {
            let lex = lexical_abs(&p);
            if !out.contains(&lex) {
                out.push(lex);
            }
            if let Ok(c) = std::fs::canonicalize(&p) {
                if !out.contains(&c) {
                    out.push(c);
                }
            }
        }
        out
    }

    /// True when `path` overlaps any Summonr protected directory in either
    /// direction (`path` inside protected OR protected inside `path`).
    pub(crate) fn overlaps_summonr_protected_dir(&self, path: &Path) -> Option<PathBuf> {
        let lex = lexical_abs(path);
        let resolved = resolve_through_existing(path).unwrap_or_else(|| lex.clone());
        self.summonr_protected_dirs().into_iter().find(|prot| {
            lex == *prot
                || lex.starts_with(prot)
                || prot.starts_with(&lex)
                || resolved == *prot
                || resolved.starts_with(prot)
                || prot.starts_with(&resolved)
        })
    }

    /// R8H4: Refuse any writing reagent (`file.*`, `cmd.write`, etc.) whose
    /// target or command token overlaps Summonr's own config, state, or runtime
    /// directories in either direction.
    pub(crate) fn refuse_summonr_protected_write(
        &self,
        op: &str,
        args: &Value,
    ) -> Result<(), crate::reagent::Fail> {
        let check_path = |p: &Path| -> Result<(), crate::reagent::Fail> {
            if let Some(prot) = self.overlaps_summonr_protected_dir(p) {
                return Err(crate::reagent::Fail::Denied(format!(
                    "refusing {op}: path `{}` overlaps Summonr's protected directory `{}`",
                    p.display(),
                    prot.display()
                )));
            }
            Ok(())
        };
        if op.starts_with("file.") {
            if let Some(root) = args.get("root").and_then(Value::as_str) {
                let root_p = Path::new(root);
                if let Some(rel) = args.get("path").and_then(Value::as_str) {
                    check_path(&root_p.join(rel))?;
                } else {
                    check_path(root_p)?;
                }
            }
            for key in ["from", "to", "src", "dst", "dest", "target"] {
                if let (Some(root), Some(rel)) = (
                    args.get("root").and_then(Value::as_str),
                    args.get(key).and_then(Value::as_str),
                ) {
                    check_path(&Path::new(root).join(rel))?;
                }
            }
        } else if op == "cmd.write" {
            if let Ok((cwd_s, argv, stdin)) = crate::reagents::cmd_reagent::rendered_write(&self.cfg, args) {
                let cwd_p = PathBuf::from(&cwd_s);
                let cwd_c = std::fs::canonicalize(&cwd_p).unwrap_or_else(|_| lexical_abs(&cwd_p));
                check_path(&cwd_c)?;
                for tok in argv.iter().skip(1) {
                    let raw = if tok.starts_with('-') {
                        tok.split_once('=').map(|(_, v)| v).unwrap_or("")
                    } else {
                        tok.as_str()
                    };
                    if !raw.is_empty() {
                        check_path(&cwd_c.join(raw))?;
                    }
                }
                if let Some(body) = stdin {
                    for tok in body.split_whitespace() {
                        if tok.starts_with('/') || tok.contains('/') {
                            check_path(&cwd_c.join(tok))?;
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// The configured repos one write touches. Wards come ONLY from
    /// configured `self.cfg.repos` roots, never from a caller's `root`.
    ///
    /// Worktree mapping is the UNION of:
    /// 1. Direct containment inside `repo.path` (lexically or canonicalized),
    /// 2. The configured `worktree_root` and sibling `<repo>-*` path rules,
    /// 3. Worktrees listed by `git worktree list --porcelain` run in `repo.path`
    ///    (using `cfg.git` and `git_env`, never trusting the target dir alone).
    ///
    /// Additionally, if a target's nearest `.git` entry cannot be resolved by
    /// git, we fail closed and treat it as touching every configured repo.
    fn touched_repos(
        &self,
        args: &Value,
        target_paths: &[String],
        extra_places: &[PathBuf],
        deadline: Option<std::time::Instant>,
    ) -> Result<Vec<PathBuf>, RpcErr> {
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
        if self.cfg.repos.is_empty() {
            return Ok(touched.into_iter().collect());
        }
        let mut places: Vec<PathBuf> = target_paths.iter().map(|t| Path::new("/").join(t)).collect();
        collect_root_args(args, 0, &mut places);
        places.extend(extra_places.iter().map(|p| Path::new("/").join(p)));
        let mut place_forms: Vec<PathBuf> = Vec::new();
        for place in &places {
            place_forms.push(lexical_abs(place));
            if let Some(real) = resolve_through_existing(place) {
                place_forms.push(real);
            }
        }
        let forms = |p: &Path| {
            let mut v = vec![lexical_abs(p)];
            if let Ok(real) = std::fs::canonicalize(p) {
                v.push(real);
            }
            v
        };
        let sibling = |p: &Path, r: &Path| {
            let (Some(parent), Some(dir)) = (r.parent(), r.file_name()) else {
                return false;
            };
            let Ok(rest) = p.strip_prefix(parent) else {
                return false;
            };
            let prefix = format!("{}-", dir.to_string_lossy());
            rest.components().next().is_some_and(|c| {
                let c = c.as_os_str().to_string_lossy();
                c.len() > prefix.len() && c.starts_with(&prefix)
            })
        };

        let mut repo_commons: Vec<(&Path, Option<PathBuf>)> = Vec::new();
        let has_place_git_entry = place_forms.iter().any(|p| nearest_git_entry_dir(p).is_some());
        for repo in self.cfg.repos.values() {
            let repo_path = Path::new(&repo.path);
            let repo_forms = forms(repo_path);
            let wt_forms = repo
                .worktree_root
                .as_deref()
                .map(|w| forms(Path::new(w)))
                .unwrap_or_default();
            let direct_hit = place_forms.iter().any(|p| {
                repo_forms.iter().any(|r| p.starts_with(r) || sibling(p, r))
                    || wt_forms.iter().any(|w| p.starts_with(w))
            });
            if direct_hit {
                touched.insert(repo_path.to_path_buf());
                continue;
            }
            let mut porcelain_forms: Vec<PathBuf> = Vec::new();
            let mut porcelain_failed = false;
            match crate::git_reagent::repo_worktree_paths(&self.cfg, repo_path, deadline) {
                Ok(wts) => {
                    for wt in wts {
                        porcelain_forms.extend(forms(&wt));
                    }
                }
                Err(_) if repo_path.join(".git").symlink_metadata().is_ok() => {
                    porcelain_failed = true;
                }
                Err(_) => {}
            }
            let hit = porcelain_failed
                || place_forms
                    .iter()
                    .any(|p| porcelain_forms.iter().any(|w| p.starts_with(w)));
            if hit {
                touched.insert(repo_path.to_path_buf());
                continue;
            }
            let common = if has_place_git_entry {
                crate::git_reagent::git_common_dir(&self.cfg, repo_path, deadline)
            } else {
                None
            };
            repo_commons.push((repo_path, common));
        }

        // Fail closed on any unresolvable `.git` entry on a target's ancestor
        // chain, and also match resolved common dirs back to any remaining
        // untouched configured repos.
        if !repo_commons.is_empty() && has_place_git_entry {
            let mut checked_git_dirs: BTreeSet<PathBuf> = BTreeSet::new();
            let mut unresolvable_git = false;
            let mut place_common_dirs: BTreeSet<PathBuf> = BTreeSet::new();
            for p in &place_forms {
                if let Some(git_root) = nearest_git_entry_dir(p) {
                    if checked_git_dirs.insert(git_root.clone()) {
                        match crate::git_reagent::git_common_dir(&self.cfg, &git_root, deadline) {
                            Some(common) => {
                                place_common_dirs.insert(common);
                            }
                            None => {
                                unresolvable_git = true;
                            }
                        }
                    }
                }
            }
            if unresolvable_git {
                for (repo_path, _) in repo_commons {
                    touched.insert(repo_path.to_path_buf());
                }
            } else {
                for (repo_path, common) in repo_commons {
                    if common
                        .as_ref()
                        .is_some_and(|c| place_common_dirs.contains(c))
                    {
                        touched.insert(repo_path.to_path_buf());
                    }
                }
            }
        }
        Ok(touched.into_iter().collect())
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
        let scope = self.write_scope(op, args, None).ok()?;
        if scope.crossed().is_empty() {
            return None;
        }
        match envelope.check_flow_verified(IntegritySink::OrthBoundary, allowed_verifiers) {
            Ok(()) => None,
            Err(_) => Some((vec!["cloister-integrity-violation".to_string()], scope.targets)),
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
/// What one write may change (see `Core::write_scope`).
struct WriteScope {
    targets: Vec<String>,
    policy: CloisterPolicy,
    /// Cloisters crossed because the write cannot be bounded within a repo.
    whole_repo_cloisters: BTreeSet<String>,
    whole_repos: Vec<PathBuf>,
}

impl WriteScope {
    /// Every inward cloister the write crosses.
    fn crossed(&self) -> Vec<String> {
        let mut out: BTreeSet<String> = self.whole_repo_cloisters.clone();
        if !self.targets.is_empty() {
            out.extend(self.policy.matched_inward_cloisters(&self.targets));
        }
        out.into_iter().collect()
    }
}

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

/// Nearest existing directory ancestor of `path` containing a `.git` file or
/// directory (used to detect broken/unresolvable `.git` entries fail-closed).
fn nearest_git_entry_dir(path: &Path) -> Option<PathBuf> {
    let mut cur = path;
    while !cur.is_dir() {
        cur = cur.parent()?;
    }
    let canon = std::fs::canonicalize(cur).unwrap_or_else(|_| lexical_abs(cur));
    let mut dir = canon.as_path();
    loop {
        if dir.join(".git").symlink_metadata().is_ok() {
            return Some(dir.to_path_buf());
        }
        dir = dir.parent()?;
    }
}

/// R8H3: Bounded walk under `root` to detect any existing path beneath it that
/// matches an inward cloister in `policy`. Returns `Some(matched_cloisters)`
/// when the walk completes within its entry/depth budget, or `None` when the
/// walk is incomplete or unreadable (caller fails closed).
fn find_cloisters_under_dir(
    root: &Path,
    policy: &crate::apert::CloisterPolicy,
) -> Option<BTreeSet<String>> {
    const MAX_ENTRIES: usize = 2000;
    const MAX_DEPTH: usize = 6;
    let mut found = BTreeSet::new();
    let mut stack: Vec<(PathBuf, usize)> = vec![(root.to_path_buf(), 0)];
    let mut seen: usize = 0;
    while let Some((dir, depth)) = stack.pop() {
        let rd = std::fs::read_dir(&dir).ok()?;
        for entry in rd {
            seen += 1;
            if seen > MAX_ENTRIES {
                return None;
            }
            let entry = entry.ok()?;
            let path = entry.path();
            let path_s = path.to_string_lossy().into_owned();
            for c in policy.matched_inward_cloisters(&[path_s]) {
                found.insert(c);
            }
            let ft = entry.file_type().ok()?;
            if ft.is_dir() && !ft.is_symlink() {
                if depth + 1 >= MAX_DEPTH {
                    return None;
                }
                stack.push((path, depth + 1));
            }
        }
    }
    Some(found)
}
