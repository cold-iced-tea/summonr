//! The `git` reagent: a fixed menu of git operations on repositories the
//! owner lists in config.yaml. No shell, no prompts, no force, and never an
//! operation that could lose uncommitted work.

use crate::reagent::{self, Authority, Fail, Reagent, ScopeKind, ToolSpec};
use crate::reagents::proc;
use crate::ritual::{closed_obj, nullable, Ty};
use crate::util::{Config, RepoConfig};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

// Re-exported for callers outside `reagents/` (`cli/*`, `core/sandbox.rs`, `util.rs`).
pub use crate::reagents::proc::{command, is_sensitive_env};

pub struct Git;

pub(crate) const TOOLS: &[ToolSpec] = &[
    ToolSpec::read("git", "repos", "The configured repository names"),
    ToolSpec::read("git", "log", "Recent commits reachable from HEAD, with subjects, authors, types and changed paths"),
    ToolSpec::read("git", "status", "Branch and uncommitted changes of the main checkout or a listed worktree"),
    ToolSpec::read("git", "ahead_behind", "Commits only in `from` (ahead) and only in `to` (behind)"),
    ToolSpec::read("git", "merged", "Whether a branch is fully contained in the trunk"),
    ToolSpec::read("git", "head", "The commit a local ref points at"),
    ToolSpec::read("git", "remote_head", "The commit a branch points at on the remote"),
    ToolSpec::read("git", "worktrees", "Worktrees with their branch, head and whether they are clean"),
    ToolSpec::read("git", "branches", "Local branches, merged into the trunk or not, and the current one"),
    ToolSpec::read("git", "info", "A repository's trunk and remote"),
    ToolSpec::read("git", "worktree_for", "The worktree a branch is checked out in, if any, and whether it is clean"),
    ToolSpec::read("git", "branch_exists", "Whether a local branch exists"),
    ToolSpec::read("git", "cleanup_plan", "Which worktrees and branches are merged and clean enough to remove, and why others stay"),
    ToolSpec::read("git", "fetch", "Update remote-tracking refs; changes no local branch or file"),
    ToolSpec::write("git", "merge_ff", "Fast-forward the trunk to a branch in a clean main checkout; nothing else", &["repo", "branch"]).bindable(),
    ToolSpec::write("git", "push", "Push one branch to the remote, never forced", &["repo", "branch"]).bindable(),
    ToolSpec::write("git", "delete_branch", "Delete a branch fully merged into the trunk", &["repo", "branch"]),
    ToolSpec::write("git", "delete_remote_branch", "Delete a remote branch fully merged into the remote trunk", &["repo", "branch"]).bindable(),
    ToolSpec::write("git", "remove_worktree", "Remove a clean, listed worktree", &["repo", "path"]).with_segments(&["path"]),
    ToolSpec::write("git", "worktree_add", "Create a branch at an up-to-date trunk in a new worktree beside the main checkout", &["repo", "branch"]),
    ToolSpec::write("git", "commit", "Commit a branch worktree, or its reviewed staged tree when held", &["repo", "branch"]).bindable(),
    ToolSpec::read("git", "hash_paths", "SHA-256 content hashes of relative paths in a checkout or listed worktree; refuses symlinks, `..`, and `.git`"),
    ToolSpec::read("git", "diff", "Bounded unified diff and changed file list of a branch relative to a base ref (default: trunk)"),
    ToolSpec::idempotent_write("git", "apply_patch", "Apply a unified patch in a branch worktree with `git apply --index`, refusing escapes and `.git`", &["repo", "branch", "patch"]),
];

/// Branch, ref and remote names: git's rules plus a conservative alphabet.
pub fn valid_ref_name(s: &str) -> Result<(), Fail> {
    let ok = !s.is_empty()
        && s.len() <= 200
        && s.as_bytes()[0].is_ascii_alphanumeric()
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"._/-".contains(&b))
        && !s.contains("..")
        && !s.contains("//")
        && !s.contains("@{")
        && !s.ends_with('/')
        && !s.ends_with(".lock")
        && !s.ends_with('.');
    if ok {
        Ok(())
    } else {
        Err(Fail::Invalid(format!("`{s}` is not an acceptable branch or ref name")))
    }
}

/// A configured repository, or a refusal.
pub(crate) fn repo<'a>(auth: &'a Authority, name: &str) -> Result<&'a RepoConfig, Fail> {
    let cfg = auth.config.ok_or_else(|| Fail::Denied("no repositories are configured".into()))?;
    cfg.repos
        .get(name)
        .ok_or_else(|| Fail::Denied(format!("`{name}` is not a repository in config.yaml `repos:`")))
}

pub(crate) fn config<'a>(auth: &'a Authority) -> Result<&'a Config, Fail> {
    auth.config.ok_or_else(|| Fail::Denied("no repositories are configured".into()))
}

std::thread_local! {
    /// Per-call `-c` args computed by `inspect_repo_config` (e.g. `protocol.file.allow=always`
    /// for a verified local bare remote).
    static EXTRA_GIT_ARGS: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
    /// TH2/TM2: allowlisted global config values passed in memory as `-c key=val`
    /// (never written to a temp file in TMPDIR; `GIT_CONFIG_GLOBAL` is always `/dev/null`).
    static GLOBAL_GIT_ARGS: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
    /// TH1: per-op cache of `(canonical_cwd -> extra_c_args)` checked by `inspect_repo_config`.
    static INSPECTED_CWDS: std::cell::RefCell<std::collections::BTreeMap<PathBuf, Vec<String>>> = const { std::cell::RefCell::new(std::collections::BTreeMap::new()) };
    /// Re-entrancy guard while `inspect_repo_config` itself runs `git config --list`.
    static INSPECTING_NOW: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// TH3: additional ritual-writable roots from all grants of the running ritual and children.
    static RITUAL_WRITABLE_ROOTS: std::cell::RefCell<Vec<PathBuf>> = const { std::cell::RefCell::new(Vec::new()) };
    /// TH2: private 0700 state directory for read-only index copies (never TMPDIR).
    static RO_INDEX_STATE_DIR: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
    /// RL5: tree id checked by `write_changed_paths` for an upcoming unheld
    /// `git.commit`, bound to `(repo, branch)` and verified before `commit-tree`.
    static CHECKED_COMMIT_TREE: std::cell::RefCell<Option<(String, String, String)>> = const { std::cell::RefCell::new(None) };
    /// L4: current git operation name (e.g. `status`, `commit`, `push`) so per-cwd
    /// refusals report `git.<op>` instead of `git.git`.
    static CURRENT_GIT_OP: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
    /// L3: non-fatal warnings collected during git config vetting (e.g. an included
    /// `credential.helper` that was skipped) for run evidence.
    static GIT_RUN_WARNINGS: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

pub fn take_git_run_warnings() -> Vec<String> {
    GIT_RUN_WARNINGS.with(|c| std::mem::take(&mut *c.borrow_mut()))
}

fn push_git_run_warning(msg: String) {
    GIT_RUN_WARNINGS.with(|c| {
        let mut v = c.borrow_mut();
        if !v.contains(&msg) {
            v.push(msg);
        }
    });
}

struct GitOpGuard(Option<String>);
impl GitOpGuard {
    fn enter(op: &str) -> Self {
        let prev = CURRENT_GIT_OP.with(|c| c.borrow_mut().replace(op.to_string()));
        Self(prev)
    }
}
impl Drop for GitOpGuard {
    fn drop(&mut self) {
        CURRENT_GIT_OP.with(|c| *c.borrow_mut() = self.0.take());
    }
}

/// Scope guard that registers all ritual-writable grant roots (R8H1/TH3) and the
/// private 0700 state directory for read-only index copies (TH2) for the
/// duration of a step. Nested guards union with any outer roots and never shrink
/// the root run's writable set.
pub struct GitRunContextGuard {
    prev_roots: Vec<PathBuf>,
    prev_state_dir: Option<PathBuf>,
}

impl Drop for GitRunContextGuard {
    fn drop(&mut self) {
        RITUAL_WRITABLE_ROOTS.with(|c| *c.borrow_mut() = std::mem::take(&mut self.prev_roots));
        RO_INDEX_STATE_DIR.with(|c| *c.borrow_mut() = self.prev_state_dir.take());
    }
}

pub fn enter_git_run_context(roots: Vec<PathBuf>, state_dir: Option<PathBuf>) -> GitRunContextGuard {
    let mut expanded = RITUAL_WRITABLE_ROOTS.with(|c| c.borrow().clone());
    for r in roots {
        let lex = lexical_abs_path(&r);
        if !expanded.contains(&lex) {
            expanded.push(lex.clone());
        }
        if let Ok(canon) = std::fs::canonicalize(&r) {
            if !expanded.contains(&canon) {
                expanded.push(canon);
            }
        }
    }
    let prev_roots = RITUAL_WRITABLE_ROOTS.with(|c| std::mem::replace(&mut *c.borrow_mut(), expanded));
    let prev_state_dir = RO_INDEX_STATE_DIR.with(|c| {
        let cur = c.borrow().clone();
        let next = state_dir.or_else(|| cur.clone());
        std::mem::replace(&mut *c.borrow_mut(), next)
    });
    GitRunContextGuard { prev_roots, prev_state_dir }
}

struct InspectingGuard(bool);
impl InspectingGuard {
    fn enter() -> Self {
        let prev = INSPECTING_NOW.with(|c| c.replace(true));
        Self(prev)
    }
}
impl Drop for InspectingGuard {
    fn drop(&mut self) {
        INSPECTING_NOW.with(|c| c.set(self.0));
    }
}

fn record_checked_commit_tree(repo: &str, branch: &str, tree: String) {
    CHECKED_COMMIT_TREE.with(|c| *c.borrow_mut() = Some((repo.to_string(), branch.to_string(), tree)));
}

fn take_checked_commit_tree(repo: &str, branch: &str) -> Option<String> {
    CHECKED_COMMIT_TREE.with(|c| {
        let cur = c.borrow_mut().take();
        match cur {
            Some((r, b, tree)) if r == repo && b == branch => Some(tree),
            _ => None,
        }
    })
}

struct ExtraGitArgsGuard {
    prev_args: Vec<String>,
    prev_global: Vec<String>,
    prev_inspected: std::collections::BTreeMap<PathBuf, Vec<String>>,
}

impl ExtraGitArgsGuard {
    fn enter(args: Vec<String>, global: Vec<String>) -> Self {
        let prev_args = EXTRA_GIT_ARGS.with(|c| std::mem::replace(&mut *c.borrow_mut(), args));
        let prev_global = GLOBAL_GIT_ARGS.with(|c| std::mem::replace(&mut *c.borrow_mut(), global));
        let prev_inspected = INSPECTED_CWDS.with(|c| std::mem::take(&mut *c.borrow_mut()));
        Self { prev_args, prev_global, prev_inspected }
    }

    fn set_args(&self, args: Vec<String>) {
        EXTRA_GIT_ARGS.with(|c| *c.borrow_mut() = args);
    }
}

impl Drop for ExtraGitArgsGuard {
    fn drop(&mut self) {
        EXTRA_GIT_ARGS.with(|c| *c.borrow_mut() = std::mem::take(&mut self.prev_args));
        GLOBAL_GIT_ARGS.with(|c| *c.borrow_mut() = std::mem::take(&mut self.prev_global));
        INSPECTED_CWDS.with(|c| *c.borrow_mut() = std::mem::take(&mut self.prev_inspected));
    }
}

fn lexical_abs_path(path: &Path) -> PathBuf {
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

/// Allowlisted inert git config keys (exact lowercase names).
/// Source: briefs/stage4/summonr-pr171-r7.md & briefs/stage4/summonr-pr171-r8.md.
const ALLOWED_EXACT_GIT_CONFIG_KEYS: &[&str] = &[
    "core.repositoryformatversion",
    "core.bare",
    "core.filemode",
    "core.logallrefupdates",
    "core.ignorecase",
    "core.precomposeunicode",
    "core.symlinks",
    "core.autocrlf",
    "core.eol",
    "core.safecrlf",
    "core.excludesfile",
    // Allowed because every ritual-driven git call sets GIT_EDITOR=true,
    // GIT_PAGER=cat and --no-pager, which take precedence over these keys.
    "core.editor",
    "core.pager",
    "extensions.objectformat",
    "extensions.worktreeconfig",
    "user.name",
    "user.email",
    "init.defaultbranch",
    "pull.rebase",
    "pull.ff",
    "push.default",
    "push.followtags",
    "push.pushoption",
    "fetch.prune",
    "fetch.prunetags",
    "fetch.parallel",
    "fetch.writecommitgraph",
    "diff.algorithm",
    "merge.conflictstyle",
    "gc.auto",
    "include.path",
];

fn owner_global_config_paths() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        let hc = std::fs::canonicalize(&home).unwrap_or(home);
        out.push(hc.join(".gitconfig"));
        out.push(hc.join(".config/git/config"));
    }
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from) {
        if !xdg.as_os_str().is_empty() {
            let xc = std::fs::canonicalize(&xdg).unwrap_or(xdg);
            out.push(xc.join("git/config"));
        }
    }
    out
}

fn is_owner_global_config_file(path: &Path) -> bool {
    let lex = lexical_abs_path(path);
    let canon = std::fs::canonicalize(path).unwrap_or_else(|_| lex.clone());
    owner_global_config_paths().into_iter().any(|p| {
        let pl = lexical_abs_path(&p);
        let pc = std::fs::canonicalize(&p).unwrap_or_else(|_| pl.clone());
        lex == pl || canon == pc || lex == pc || canon == pl
    })
}

/// True if `val` is an https, ssh, or scp-like remote URL (never `ext::`,
/// `file://`, `git://`, `http://`, or relative paths).
fn is_https_or_ssh_url(val: &str, allow_scp: bool) -> bool {
    let v = val.trim();
    if v.is_empty() || v.starts_with('-') {
        return false;
    }
    let vl = v.to_ascii_lowercase();
    if vl.starts_with("https://") || vl.starts_with("ssh://") {
        return true;
    }
    if !allow_scp || v.starts_with('/') || v.contains("://") || v.contains("::") {
        return false;
    }
    // scp-like syntax: `[user@]host:path` where host has no `/` or whitespace.
    if let Some((host, path)) = v.split_once(':') {
        return !host.is_empty()
            && !path.is_empty()
            && !host.contains('/')
            && !host.chars().any(char::is_whitespace);
    }
    false
}

/// True if `path` or any of its existing ancestor components is a symlink.
fn has_any_symlink_component(path: &Path) -> bool {
    let mut prefix = PathBuf::new();
    for comp in path.components() {
        prefix.push(comp);
        if let Ok(meta) = std::fs::symlink_metadata(&prefix) {
            if meta.file_type().is_symlink() {
                return true;
            }
        }
    }
    false
}

fn is_bare_git_dir(dir: &Path) -> bool {
    dir.is_dir() && dir.join("HEAD").is_file() && dir.join("objects").is_dir() && dir.join("refs").is_dir()
}

/// True if `val` is a plain absolute local bare-repository path (starts with
/// `/`, never `file://`, `ext::`, or relative) with no symlinked component,
/// outside every worktree and ritual-writable path (briefs/stage4/summonr-pr171-r7.md
/// Local-path remotes ruling).
fn is_local_bare_remote_candidate(val: &str) -> bool {
    let v = val.trim();
    v.starts_with('/') && !v.contains("://") && !v.contains("::")
}

/// TH2 + TM2 + SM2 + SL5: Resolve allowlisted global gitconfig keys in
/// `repo_dir`'s own context (so `includeIf gitdir:` matches) and return them
/// directly as `-c key=value` arguments (never writing a file into `TMPDIR`).
/// Keys already set in `local`/`worktree` scope are skipped so repo config
/// keeps normal Git precedence over global config.
/// Also carries `core.excludesfile` (or explicit owner XDG `git/ignore` when
/// unset) so ritual commits honour the owner's global ignore rules.
fn vetted_global_config_args(
    cfg: &Config,
    repo_dir: &Path,
    deadline: Option<Instant>,
) -> Vec<String> {
    let Ok((code, out, _)) = git_inspect_hooks(
        cfg,
        repo_dir,
        &["config", "--list", "--show-origin", "--show-scope", "--includes", "--null"],
        deadline,
    ) else {
        return Vec::new();
    };
    if code != 0 {
        return Vec::new();
    }
    let mut forbidden_roots: Vec<PathBuf> = cfg
        .repos
        .values()
        .flat_map(|r| {
            let p = PathBuf::from(&r.path);
            let mut v = vec![lexical_abs_path(&p)];
            if let Ok(c) = std::fs::canonicalize(&p) {
                v.push(c);
            }
            if let Some(wt) = r.worktree_root.as_deref() {
                let wp = PathBuf::from(wt);
                v.push(lexical_abs_path(&wp));
                if let Ok(c) = std::fs::canonicalize(&wp) {
                    v.push(c);
                }
            }
            v
        })
        .collect();
    for cmd in cfg.commands.values() {
        let cp = PathBuf::from(&cmd.cwd);
        forbidden_roots.push(lexical_abs_path(&cp));
        if let Ok(c) = std::fs::canonicalize(&cp) {
            forbidden_roots.push(c);
        }
    }
    RITUAL_WRITABLE_ROOTS.with(|c| forbidden_roots.extend(c.borrow().iter().cloned()));

    let mut local_keys: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    let mut global_entries: Vec<(String, String)> = Vec::new();
    let mut saw_owner_cred_helper = false;
    let mut included_cred_helper_origins: Vec<String> = Vec::new();
    let mut parts = out.split('\0');
    while let Some(scope) = parts.next() {
        if scope.is_empty() {
            break;
        }
        let Some(origin) = parts.next() else { break };
        let Some(kv) = parts.next() else { break };
        let (key, val) = match kv.split_once('\n') {
            Some((k, v)) => (k, v),
            None => (kv, ""),
        };
        let kl = key.to_ascii_lowercase();
        if matches!(scope, "local" | "worktree") {
            local_keys.insert(kl);
            continue;
        }
        if scope != "global" {
            continue;
        }
        let Some(orig_file) = origin.strip_prefix("file:") else {
            continue;
        };
        let orig_p = PathBuf::from(orig_file);
        let orig_lex = lexical_abs_path(&orig_p);
        let orig_canon = std::fs::canonicalize(&orig_p).unwrap_or_else(|_| orig_lex.clone());
        if forbidden_roots
            .iter()
            .any(|r| orig_lex.starts_with(r) || orig_canon.starts_with(r))
        {
            continue;
        }
        let allowed = if kl == "credential.helper" {
            // SL5 + L3: credential.helper is copied ONLY from the owner's own
            // `~/.gitconfig` or `$XDG_CONFIG_HOME/git/config`. If found only in
            // an included file, report it in run evidence rather than dropping silently.
            if is_owner_global_config_file(&orig_p) {
                saw_owner_cred_helper = true;
                true
            } else {
                let s = orig_canon.display().to_string();
                if !included_cred_helper_origins.contains(&s) {
                    included_cred_helper_origins.push(s);
                }
                false
            }
        } else {
            matches!(
                kl.as_str(),
                "user.name"
                    | "user.email"
                    | "safe.directory"
                    | "init.defaultbranch"
                    | "pull.rebase"
                    | "pull.ff"
                    | "push.default"
                    | "push.followtags"
                    | "push.pushoption"
                    | "fetch.prune"
                    | "fetch.prunetags"
                    | "fetch.parallel"
                    | "fetch.writecommitgraph"
                    | "diff.algorithm"
                    | "merge.conflictstyle"
                    | "core.editor"
                    | "core.pager"
                    | "core.excludesfile"
                    | "gc.auto"
            ) || kl.starts_with("color.")
                || kl.starts_with("advice.")
                || kl.starts_with("maintenance.")
        };
        if allowed && !val.contains('\0') && !val.contains('\n') {
            global_entries.push((key.to_string(), val.to_string()));
        }
    }
    if !saw_owner_cred_helper && !included_cred_helper_origins.is_empty() {
        push_git_run_warning(format!(
            "credential.helper found only in included global git config ({}); ignored (only ~/.gitconfig or $XDG_CONFIG_HOME/git/config is carried)",
            included_cred_helper_origins.join(", ")
        ));
    }

    let mut out_args: Vec<String> = Vec::new();
    let mut has_excludesfile = local_keys.contains("core.excludesfile");
    for (key, val) in global_entries {
        let kl = key.to_ascii_lowercase();
        if local_keys.contains(&kl) {
            continue;
        }
        if kl == "core.excludesfile" {
            has_excludesfile = true;
        }
        out_args.push("-c".into());
        out_args.push(format!("{key}={val}"));
    }
    // TM2: when `core.excludesfile` is unset, carry the owner's default XDG
    // ignore file (`$XDG_CONFIG_HOME/git/ignore` or `~/.config/git/ignore`) if
    // it exists, since `XDG_CONFIG_HOME=/dev/null` would otherwise hide it.
    if !has_excludesfile {
        let mut xdg_candidates: Vec<PathBuf> = Vec::new();
        if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from) {
            if !xdg.as_os_str().is_empty() {
                xdg_candidates.push(xdg.join("git/ignore"));
            }
        }
        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
            xdg_candidates.push(home.join(".config/git/ignore"));
        }
        for cand in xdg_candidates {
            if cand.is_file() {
                if let Some(s) = cand.to_str() {
                    out_args.push("-c".into());
                    out_args.push(format!("core.excludesFile={s}"));
                }
                break;
            }
        }
    }
    out_args
}

/// Invariant guard (Round 8): every `git push` invocation MUST pass an explicit
/// refspec (`<non-empty-src>:refs/heads/<branch>` or `--delete refs/heads/<branch>`)
/// and MUST NOT pass `--mirror` or `--all`.
fn validate_push_args(args: &[&str]) -> Result<(), Fail> {
    if args.first() != Some(&"push") {
        return Ok(());
    }
    let mut is_delete = false;
    let mut positionals: Vec<&str> = Vec::new();
    for &a in &args[1..] {
        if a == "--delete" {
            is_delete = true;
            continue;
        }
        if a == "--quiet"
            || a == "--no-follow-tags"
            || a == "--recurse-submodules=no"
            || a.starts_with("--force-with-lease=")
        {
            continue;
        }
        if a.starts_with('-') {
            return Err(Fail::Invalid(format!(
                "git push option `{a}` is not allowlisted; an explicit refspec is required"
            )));
        }
        positionals.push(a);
    }
    if positionals.len() < 2 {
        return Err(Fail::Invalid(
            "git push requires a remote and an explicit refspec".into(),
        ));
    }
    if is_delete {
        if positionals.len() != 2 || !positionals[1].starts_with("refs/heads/") {
            return Err(Fail::Invalid(
                "git push --delete requires an explicit refs/heads/<branch> ref".into(),
            ));
        }
        return Ok(());
    }
    for &spec in &positionals[1..] {
        let Some((src, dst)) = spec.split_once(':') else {
            return Err(Fail::Invalid(format!(
                "git push refspec `{spec}` must be an explicit <src>:refs/heads/<branch>"
            )));
        };
        if src.is_empty() || src.starts_with('-') || !dst.starts_with("refs/heads/") {
            return Err(Fail::Invalid(format!(
                "git push refspec `{spec}` must be an explicit <src>:refs/heads/<branch>"
            )));
        }
    }
    Ok(())
}

fn run_git_proc(
    cfg: &Config,
    args: &[&str],
    cwd: &Path,
    deadline: Option<Instant>,
    output: proc::OutputPolicy,
    stdin: Option<&[u8]>,
    index: Option<&Path>,
) -> Result<(i32, String, String), Fail> {
    validate_push_args(args)?;
    // TH1: check the config allowlist for the EXACT `cwd` of every git call
    // (cached per op by canonical cwd), covering `config.worktree`,
    // `includeIf onbranch:` / `gitdir:`, and every worktree.
    let mut cwd_extra_c: Vec<String> = Vec::new();
    let already_inspecting = INSPECTING_NOW.with(std::cell::Cell::get);
    let is_config_cmd = args.first().is_some_and(|a| *a == "config");
    if !already_inspecting && !is_config_cmd && cwd != Path::new("/") && cwd.is_dir() {
        let canon_cwd = std::fs::canonicalize(cwd).unwrap_or_else(|_| lexical_abs_path(cwd));
        let cached = INSPECTED_CWDS.with(|c| c.borrow().get(&canon_cwd).cloned());
        match cached {
            Some(cached_args) => cwd_extra_c = cached_args,
            None => {
                // Only inspect if `cwd` is inside a git repo/worktree (avoids failing
                // on scratch dirs before `git init`).
                if canon_cwd.join(".git").symlink_metadata().is_ok() || is_bare_git_dir(&canon_cwd) {
                    let op_name = CURRENT_GIT_OP
                        .with(|c| c.borrow().clone())
                        .unwrap_or_else(|| args.first().copied().unwrap_or("git").to_string());
                    let inspected = inspect_repo_config(cfg, &canon_cwd, &op_name, deadline)?;
                    INSPECTED_CWDS.with(|c| {
                        c.borrow_mut().insert(canon_cwd, inspected.clone());
                    });
                    cwd_extra_c = inspected;
                }
            }
        }
    }

    let prog = cfg.git.as_deref().unwrap_or("git");
    let env = if cfg.git_env.is_empty() {
        proc::EnvPolicy::Base
    } else {
        proc::EnvPolicy::Allowlist(proc::allowlisted_env(&cfg.git_env, cfg)?)
    };
    let mut extra = vec![
        ("LC_ALL", std::ffi::OsStr::new("C")),
        ("GIT_CONFIG_NOSYSTEM", std::ffi::OsStr::new("1")),
        ("GIT_CONFIG_GLOBAL", std::ffi::OsStr::new("/dev/null")),
        ("XDG_CONFIG_HOME", std::ffi::OsStr::new("/dev/null")),
        ("GIT_EDITOR", std::ffi::OsStr::new("true")),
        ("GIT_PAGER", std::ffi::OsStr::new("cat")),
    ];
    if let Some(index) = index {
        extra.push(("GIT_INDEX_FILE", index.as_os_str()));
    }
    let global_c: Vec<String> = if already_inspecting {
        Vec::new()
    } else {
        GLOBAL_GIT_ARGS.with(|c| c.borrow().clone())
    };
    let extra_c: Vec<String> = EXTRA_GIT_ARGS.with(|c| c.borrow().clone());
    // Round 8 (TH1/TH2/SH1/SH2): allowlisted global `-c` args go first, then
    // security pins (which always win), then per-op/per-cwd verified transport
    // args (`protocol.file.allow=always` only after local bare remote checks).
    let mut full: Vec<&str> = Vec::with_capacity(global_c.len() + 30 + extra_c.len() + cwd_extra_c.len() + args.len());
    full.push("--no-pager");
    for a in &global_c {
        full.push(a.as_str());
    }
    full.extend_from_slice(&[
        "-c",
        "core.quotepath=false",
        "-c",
        "core.fsmonitor=false",
        "-c",
        "core.hooksPath=/dev/null",
        "-c",
        "commit.gpgSign=false",
        "-c",
        "tag.gpgSign=false",
        "-c",
        "diff.external=",
        "-c",
        "core.alternateRefsCommand=",
        "-c",
        "maintenance.auto=false",
        "-c",
        "gc.auto=0",
        "-c",
        "protocol.allow=never",
        "-c",
        "protocol.https.allow=always",
        "-c",
        "protocol.ssh.allow=always",
    ]);
    for a in &extra_c {
        full.push(a.as_str());
    }
    for a in &cwd_extra_c {
        full.push(a.as_str());
    }
    full.extend_from_slice(args);
    proc::run_process(&proc::ProcSpec {
        prog,
        args: &full,
        cwd: Some(cwd),
        deadline,
        env,
        extra_env: &extra,
        no_prompts: true,
        stdin,
        output,
        detach_session: false,
        cfg: Some(cfg),
    })
    .map(proc::ProcOutput::into_strings)
}

/// Read-only git probe (RL6 exception: intentionally preserves the owner's
/// global config without `-c core.hooksPath=/dev/null` solely to inspect
/// configured hooks or read allowlisted global identity keys; never executes
/// hooks and always disables `core.fsmonitor`).
fn git_inspect_hooks(
    cfg: &Config,
    cwd: &Path,
    args: &[&str],
    deadline: Option<Instant>,
) -> Result<(i32, String, String), Fail> {
    let prog = cfg.git.as_deref().unwrap_or("git");
    let env = if cfg.git_env.is_empty() {
        proc::EnvPolicy::Base
    } else {
        proc::EnvPolicy::Allowlist(proc::allowlisted_env(&cfg.git_env, cfg)?)
    };
    let extra = vec![
        ("LC_ALL", std::ffi::OsStr::new("C")),
        ("GIT_CONFIG_NOSYSTEM", std::ffi::OsStr::new("1")),
    ];
    let mut full = vec!["-c", "core.fsmonitor=false"];
    full.extend_from_slice(args);
    proc::run_process(&proc::ProcSpec {
        prog,
        args: &full,
        cwd: Some(cwd),
        deadline,
        env,
        extra_env: &extra,
        no_prompts: true,
        stdin: None,
        output: proc::OutputPolicy::Unbounded,
        detach_session: false,
        cfg: Some(cfg),
    })
    .map(proc::ProcOutput::into_strings)
}

/// The most a change summary may hold, so it fits in a ritual's message.
const SUMMARY_BYTES: usize = 300;

/// A short, bounded description of changed paths for messages:
/// `a.txt`, or `42 paths: a.txt, b.txt and 40 more`.
pub(crate) fn change_summary(changed: &[String]) -> String {
    let cut = crate::util::truncate_bytes;
    match changed {
        [] => String::new(),
        [one] => cut(one, SUMMARY_BYTES).to_string(),
        _ => {
            let mut text = format!("{} paths: ", changed.len());
            let mut shown = 0;
            for p in changed {
                let sep = if shown == 0 { "" } else { ", " };
                // Leave room for " and N more".
                if text.len() + sep.len() + p.len() + 16 > SUMMARY_BYTES {
                    break;
                }
                text.push_str(sep);
                text.push_str(p);
                shown += 1;
            }
            if shown == 0 {
                let room = SUMMARY_BYTES - text.len() - 16;
                text.push_str(cut(&changed[0], room));
                shown = 1;
            }
            if shown < changed.len() {
                text.push_str(&format!(" and {} more", changed.len() - shown));
            }
            text
        }
    }
}

/// Run git with vetted global config, no system config, fsmonitor off, and gpg
/// signing off; a non-zero exit is a failure carrying git's last error line.
pub(crate) fn git(cfg: &Config, cwd: &Path, args: &[&str], deadline: Option<Instant>) -> Result<String, Fail> {
    let (code, out, err) = run_git_proc(cfg, args, cwd, deadline, proc::OutputPolicy::Unbounded, None, None)?;
    if code != 0 {
        let last = proc::last_error_line(&err);
        return Err(Fail::Failed(format!("git {}: {last}", args.first().unwrap_or(&""))));
    }
    Ok(out)
}

/// git with vetted global config, where exit code 1 is `false`.
fn git_test(cfg: &Config, cwd: &Path, args: &[&str], deadline: Option<Instant>) -> Result<bool, Fail> {
    let (code, _, err) = run_git_proc(cfg, args, cwd, deadline, proc::OutputPolicy::Unbounded, None, None)?;
    match code {
        0 => Ok(true),
        1 => Ok(false),
        _ => Err(Fail::Failed(format!("git {}: {}", args.first().unwrap_or(&""), err.trim()))),
    }
}

/// Return every file path git's own config reader resolves for `repo_dir`
/// (including `[include]`, `[includeIf]`, nested includes, etc.).
pub fn repo_config_origin_files(
    cfg: &Config,
    repo_dir: &Path,
    deadline: Option<Instant>,
) -> Vec<PathBuf> {
    let Ok((0, out, _)) = run_git_proc(
        cfg,
        &["config", "--list", "--show-origin", "--show-scope", "--includes", "--null"],
        repo_dir,
        deadline,
        proc::OutputPolicy::Unbounded,
        None,
        None,
    ) else {
        return Vec::new();
    };
    let mut files = std::collections::BTreeSet::new();
    let mut parts = out.split('\0');
    while let Some(scope) = parts.next() {
        if scope.is_empty() {
            break;
        }
        let Some(origin) = parts.next() else { break };
        let Some(_kv) = parts.next() else { break };
        if let Some(raw) = origin.strip_prefix("file:") {
            let p = Path::new(raw);
            let abs = if p.is_absolute() { p.to_path_buf() } else { repo_dir.join(p) };
            files.insert(std::fs::canonicalize(&abs).unwrap_or_else(|_| lexical_abs_path(&abs)));
        }
    }
    files.into_iter().collect()
}

/// Resolve every `include.path` and `includeIf.<cond>.path` target reachable
/// from `config_file` using git's own parser (`git config --file`), handling
/// backslash continuations, mid-value quotes, comments, one-line sections,
/// nested includes, and missing targets (SH2).
pub fn git_config_includes_via_git(
    cfg: &Config,
    config_file: &Path,
    deadline: Option<Instant>,
) -> Result<Vec<PathBuf>, Fail> {
    let mut out = Vec::new();
    let mut visited = std::collections::BTreeSet::new();
    let mut stack = vec![config_file.to_path_buf()];
    let home = std::env::var_os("HOME").map(PathBuf::from);
    while let Some(cur) = stack.pop() {
        let cur_key = std::fs::canonicalize(&cur).unwrap_or_else(|_| lexical_abs_path(&cur));
        if !visited.insert(cur_key) || !cur.is_file() {
            continue;
        }
        let base_dir = cur.parent().unwrap_or_else(|| Path::new("/"));
        let Some(cur_str) = cur.to_str() else {
            continue;
        };
        let mut raw_paths: Vec<String> = Vec::new();
        // 1. Plain `[include] path = ...`
        let (c1, o1, e1) = run_git_proc(
            cfg,
            &["config", "--file", cur_str, "--null", "--get-all", "include.path"],
            base_dir,
            deadline,
            proc::OutputPolicy::Unbounded,
            None,
            None,
        )?;
        if c1 == 0 {
            for val in o1.split('\0').filter(|s| !s.is_empty()) {
                raw_paths.push(val.to_string());
            }
        } else if c1 != 1 {
            return Err(Fail::Failed(format!(
                "git config include check failed on `{}`: {}",
                cur.display(),
                e1.trim()
            )));
        }
        // 2. Conditional `[includeIf "<cond>"] path = ...`
        let (c2, o2, e2) = run_git_proc(
            cfg,
            &[
                "config",
                "--file",
                cur_str,
                "--null",
                "--get-regexp",
                r"^includeif\..*\.path$",
            ],
            base_dir,
            deadline,
            proc::OutputPolicy::Unbounded,
            None,
            None,
        )?;
        if c2 == 0 {
            for entry in o2.split('\0').filter(|s| !s.is_empty()) {
                if let Some((_, val)) = entry.split_once('\n') {
                    if !val.is_empty() {
                        raw_paths.push(val.to_string());
                    }
                }
            }
        } else if c2 != 1 {
            return Err(Fail::Failed(format!(
                "git config includeIf check failed on `{}`: {}",
                cur.display(),
                e2.trim()
            )));
        }
        for clean in raw_paths {
            let p = if let Some(rest) = clean.strip_prefix("~/") {
                home.as_ref()
                    .map(|h| h.join(rest))
                    .unwrap_or_else(|| PathBuf::from(&clean))
            } else if Path::new(&clean).is_absolute() {
                PathBuf::from(&clean)
            } else {
                base_dir.join(&clean)
            };
            let lex = lexical_abs_path(&p);
            let resolved = std::fs::canonicalize(&p).unwrap_or_else(|_| lex.clone());
            out.push(lex.clone());
            if resolved != lex {
                out.push(resolved.clone());
            }
            stack.push(resolved);
        }
    }
    Ok(out)
}

/// Round 7 (SH1 + SH2 + SL5 + Local-path remotes): Validate the effective repo
/// config using git's own reader (`git config --list --show-origin --show-scope
/// --includes --null`) against the strict allowlist in
/// `briefs/stage4/summonr-pr171-r7.md`.
///
/// - Any key whose origin is inside a worktree (outside `<git-common-dir>`) or
///   a configured `cmd` cwd refuses immediately regardless of key name.
/// - Any key not on the allowlist refuses before the first git call, naming
///   the key, its origin, and how to run without it.
/// - `remote.<n>.url` / `.pushurl` allow https, ssh, scp-like, OR a plain
///   absolute path to a bare repo with no symlinks outside every worktree and
///   ritual-writable path whose own config passes this allowlist and which has
///   no executable hooks (in which case `-c protocol.file.allow=always` is
///   returned for that call only).
fn inspect_repo_config(
    cfg: &Config,
    repo_dir: &Path,
    op: &str,
    deadline: Option<Instant>,
) -> Result<Vec<String>, Fail> {
    inspect_repo_config_inner(cfg, repo_dir, op, deadline, 0)
}

fn inspect_repo_config_inner(
    cfg: &Config,
    repo_dir: &Path,
    op: &str,
    deadline: Option<Instant>,
    depth: u8,
) -> Result<Vec<String>, Fail> {
    if depth > 2 {
        return Err(Fail::Denied("refusing git operation: nested local remote depth exceeded".into()));
    }
    let _inspect_guard = InspectingGuard::enter();
    let (code, out, err) = run_git_proc(
        cfg,
        &["config", "--list", "--show-origin", "--show-scope", "--includes", "--null"],
        repo_dir,
        deadline,
        proc::OutputPolicy::Unbounded,
        None,
        None,
    )?;
    if code != 0 {
        return Err(Fail::Failed(format!("git config check failed: {}", err.trim())));
    }
    let common_dir = git_common_dir(cfg, repo_dir, deadline);
    let mut worktree_roots: Vec<PathBuf> = Vec::new();
    if !is_bare_git_dir(repo_dir) {
        worktree_roots.push(lexical_abs_path(repo_dir));
        worktree_roots.push(std::fs::canonicalize(repo_dir).unwrap_or_else(|_| lexical_abs_path(repo_dir)));
    }
    if let Ok(wts) = repo_worktree_paths(cfg, repo_dir, deadline) {
        for wt in wts {
            worktree_roots.push(lexical_abs_path(&wt));
            if let Ok(c) = std::fs::canonicalize(&wt) {
                worktree_roots.push(c);
            }
        }
    }
    for r in cfg.repos.values() {
        let rp = PathBuf::from(&r.path);
        worktree_roots.push(lexical_abs_path(&rp));
        if let Ok(c) = std::fs::canonicalize(&rp) {
            worktree_roots.push(c);
        }
        if let Some(wt) = r.worktree_root.as_deref() {
            let wp = PathBuf::from(wt);
            worktree_roots.push(lexical_abs_path(&wp));
            if let Ok(c) = std::fs::canonicalize(&wp) {
                worktree_roots.push(c);
            }
        }
    }
    let mut cmd_cwds: Vec<PathBuf> = Vec::new();
    for c in cfg.commands.values() {
        let cp = PathBuf::from(&c.cwd);
        cmd_cwds.push(lexical_abs_path(&cp));
        if let Ok(cc) = std::fs::canonicalize(&cp) {
            cmd_cwds.push(cc);
        }
    }
    let grant_roots: Vec<PathBuf> = RITUAL_WRITABLE_ROOTS.with(|c| c.borrow().clone());

    let mut extra_args: Vec<String> = Vec::new();
    let mut allow_file_protocol = false;
    let mut saw_bare_true = false;

    let mut parts = out.split('\0');
    while let Some(scope) = parts.next() {
        if scope.is_empty() {
            break;
        }
        let Some(origin) = parts.next() else { break };
        let Some(kv) = parts.next() else { break };
        if !matches!(scope, "local" | "worktree" | "global" | "command") {
            continue;
        }
        let (key, val) = match kv.split_once('\n') {
            Some((k, v)) => (k, v),
            None => (kv, ""),
        };
        let kl = key.to_ascii_lowercase();
        // L5: honour `command` scope: only our own exact `-c` safety pins are
        // permitted at command scope; any other command-scope key (e.g. injected
        // via GIT_CONFIG_PARAMETERS / GIT_CONFIG_COUNT) must pass the allowlist
        // or refuse.
        if scope == "command" {
            let is_known_pin = matches!(
                (kl.as_str(), val),
                (
                    "core.quotepath"
                        | "core.fsmonitor"
                        | "commit.gpgsign"
                        | "tag.gpgsign"
                        | "maintenance.auto",
                    "false"
                ) | ("core.hookspath", "/dev/null")
                    | ("diff.external" | "core.alternaterefscommand", "")
                    | ("gc.auto", "0")
                    | ("protocol.allow", "never")
                    | (
                        "protocol.https.allow" | "protocol.ssh.allow" | "protocol.file.allow",
                        "always"
                    )
            );
            if is_known_pin {
                continue;
            }
        }
        if kl == "core.bare" && val.eq_ignore_ascii_case("true") && scope == "local" {
            saw_bare_true = true;
        }

        // Origin validation: any key from inside a worktree (outside
        // `<git-common-dir>`), a configured `cmd` cwd, or any ritual file-grant
        // root refuses immediately (TH1/TH3).
        let orig_canon = if let Some(raw_file) = origin.strip_prefix("file:") {
            let p = Path::new(raw_file);
            let abs = if p.is_absolute() { p.to_path_buf() } else { repo_dir.join(p) };
            let lex = lexical_abs_path(&abs);
            let canon = std::fs::canonicalize(&abs).unwrap_or_else(|_| lex.clone());
            let in_common = common_dir
                .as_ref()
                .is_some_and(|c| lex.starts_with(c) || canon.starts_with(c));
            let in_worktree = worktree_roots
                .iter()
                .any(|w| lex.starts_with(w) || canon.starts_with(w));
            let in_cmd_cwd = cmd_cwds
                .iter()
                .any(|w| lex.starts_with(w) || canon.starts_with(w));
            let in_grant_root = grant_roots
                .iter()
                .any(|w| lex.starts_with(w) || canon.starts_with(w));
            if (in_worktree || in_cmd_cwd || in_grant_root) && !in_common {
                return Err(Fail::Denied(format!(
                    "refusing git.{op}: config key `{key}` comes from ritual-writable path `{}`",
                    canon.display()
                )));
            }
            Some(canon)
        } else {
            None
        };

        // Strict allowlist check (briefs/stage4/summonr-pr171-r7.md & r8.md).
        let refuse_key = |why: &str| {
            Fail::Denied(format!(
                "refusing git.{op}: disallowed config key `{key}` from `{origin}` ({why}); run the operation directly with Git or unset `{key}`"
            ))
        };

        // R8H2: refuse ANY `include.path` or `includeIf.*.path` in a local bare
        // remote's config, whether or not the target file exists.
        if depth > 0 && (kl == "include.path" || (kl.starts_with("includeif.") && kl.ends_with(".path"))) {
            return Err(refuse_key("includes are not allowed in a local bare remote's config"));
        }
        if ALLOWED_EXACT_GIT_CONFIG_KEYS.contains(&kl.as_str()) {
            continue;
        }
        if kl.starts_with("includeif.") && kl.ends_with(".path") {
            continue;
        }
        if kl.starts_with("color.") || kl.starts_with("advice.") || kl.starts_with("maintenance.") {
            continue;
        }
        if kl == "safe.directory" {
            if scope == "global" {
                continue;
            }
            return Err(refuse_key("safe.directory is only allowed from global scope"));
        }
        if kl == "credential.helper" {
            if scope == "global"
                && orig_canon
                    .as_deref()
                    .is_some_and(is_owner_global_config_file)
            {
                continue;
            }
            return Err(refuse_key("credential.helper is only allowed from the owner's global gitconfig"));
        }
        if matches!(kl.as_str(), "commit.gpgsign" | "tag.gpgsign") && val.eq_ignore_ascii_case("false") {
            continue;
        }
        // Round 8 TM2 usability: any `branch.<n>.<subkey>` is inert data (e.g.
        // `branch.<n>.remote`, `.merge`, `.vscode-merge-base`).
        if let Some(rest) = kl.strip_prefix("branch.") {
            if rest.contains('.') {
                continue;
            }
            return Err(refuse_key("not on the inert branch.* allowlist"));
        }
        if let Some(rest) = kl.strip_prefix("submodule.") {
            if let Some((_, attr)) = rest.rsplit_once('.') {
                if matches!(attr, "path" | "active") {
                    continue;
                }
                if attr == "url" {
                    if is_https_or_ssh_url(val, false) {
                        continue;
                    }
                    return Err(refuse_key("submodule url must use https:// or ssh://"));
                }
            }
            return Err(refuse_key("not on the inert submodule.* allowlist"));
        }
        if let Some(rest) = kl.strip_prefix("remote.") {
            if let Some((_, attr)) = rest.rsplit_once('.') {
                if matches!(attr, "fetch" | "push" | "prune" | "tagopt") {
                    continue;
                }
                if attr == "mirror" {
                    let is_writing_op = matches!(
                        op,
                        "commit"
                            | "push"
                            | "merge_ff"
                            | "worktree_add"
                            | "apply_patch"
                            | "delete_branch"
                            | "delete_remote_branch"
                            | "remove_worktree"
                    );
                    if is_writing_op {
                        return Err(refuse_key("remote.*.mirror turns push into push --mirror and is refused for writing ops"));
                    }
                    continue;
                }
                if matches!(attr, "url" | "pushurl") {
                    if is_https_or_ssh_url(val, true) {
                        continue;
                    }
                    if is_local_bare_remote_candidate(val) {
                        let remote_path = Path::new(val.trim());
                        if has_any_symlink_component(remote_path) {
                            return Err(refuse_key("local remote path traverses a symlink"));
                        }
                        let Ok(remote_canon) = std::fs::canonicalize(remote_path) else {
                            return Err(refuse_key("local remote path does not exist"));
                        };
                        if !is_bare_git_dir(&remote_canon) {
                            return Err(refuse_key("local remote path is not a bare repository"));
                        }
                        let in_wt = worktree_roots
                            .iter()
                            .any(|w| remote_canon.starts_with(w));
                        let in_cmd = cmd_cwds.iter().any(|w| remote_canon.starts_with(w));
                        let in_grant = grant_roots.iter().any(|w| remote_canon.starts_with(w));
                        if in_wt || in_cmd || in_grant {
                            return Err(refuse_key("local bare remote lies inside a worktree or ritual-writable path"));
                        }
                        // R8H2: refuse any `include.path` or `includeIf.*.path` in a
                        // local bare remote's config, whether or not the target exists.
                        let bare_includes = git_config_includes_via_git(cfg, &remote_canon.join("config"), deadline)?;
                        if !bare_includes.is_empty() {
                            return Err(refuse_key("includes are not allowed in a local bare remote's config"));
                        }
                        // Local push/fetch runs receive-pack/upload-pack on this host:
                        // check the bare repo's own config allowlist, `core.bare=true` (TL3),
                        // AND hooks.
                        inspect_repo_config_inner(cfg, &remote_canon, op, deadline, depth + 1)?;
                        refuse_any_file_hooks(cfg, &remote_canon, &format!("local remote `{}`", remote_canon.display()), deadline)?;
                        allow_file_protocol = true;
                        continue;
                    }
                    return Err(refuse_key(
                        "remote url must be https://, ssh://, scp-like, or a bare local directory outside worktrees",
                    ));
                }
            }
            return Err(refuse_key("not on the inert remote.* allowlist"));
        }
        // Any other key (hook.*, core.hooksPath, http.*, commit.gpgsign,
        // gpg.*, filter.*, diff.external, merge.*.driver, rerere.*, protocol.*,
        // url.*.insteadof, etc.) refuses unconditionally.
        return Err(refuse_key("not on the inert git config allowlist"));
    }

    // TL3: a local bare remote MUST explicitly declare `core.bare = true` in its
    // own local config (rejecting a non-bare repo's `.git` directory).
    if depth > 0 && !saw_bare_true {
        return Err(Fail::Denied(format!(
            "refusing git.{op}: local remote `{}` does not set `core.bare = true`",
            repo_dir.display()
        )));
    }

    if allow_file_protocol {
        extra_args.push("-c".into());
        extra_args.push("protocol.file.allow=always".into());
    }
    Ok(extra_args)
}

/// SL4: Check the owner's raw global config in `repo_dir` context for SSH/GPG
/// signing settings (`commit.gpgsign=true`, `tag.gpgsign=true`, `gpg.format`,
/// `gpg.program`, `gpg.ssh.program`, `user.signingkey`) and refuse writing ops
/// with a clear message rather than silently dropping signatures.
fn refuse_owner_signing_config(
    cfg: &Config,
    repo_dir: &Path,
    op_label: &str,
    deadline: Option<Instant>,
) -> Result<(), Fail> {
    let Ok((code, out, _)) = git_inspect_hooks(
        cfg,
        repo_dir,
        &["config", "--list", "--show-scope", "--includes", "--null"],
        deadline,
    ) else {
        return Ok(());
    };
    if code != 0 {
        return Ok(());
    }
    let mut parts = out.split('\0');
    while let Some(scope) = parts.next() {
        if scope.is_empty() {
            break;
        }
        let Some(kv) = parts.next() else { break };
        if !matches!(scope, "global" | "local" | "worktree") {
            continue;
        }
        let (key, val) = match kv.split_once('\n') {
            Some((k, v)) => (k, v),
            None => (kv, ""),
        };
        let kl = key.to_ascii_lowercase();
        let signing_active = (matches!(kl.as_str(), "commit.gpgsign" | "tag.gpgsign")
            && val.eq_ignore_ascii_case("true"))
            || matches!(
                kl.as_str(),
                "gpg.format" | "gpg.program" | "gpg.ssh.program" | "user.signingkey"
            );
        if signing_active {
            return Err(Fail::Invalid(format!(
                "{op_label} refused because Git signing is configured (`{key}`); run the reviewed operation directly with Git so your signature is not silently dropped"
            )));
        }
    }
    Ok(())
}

/// SH1 + SL4: Read-only probe that lists EVERY executable file in the effective
/// hooks directory other than `*.sample` (for every event, not a fixed list).
/// Refuses writing ops naming the hook(s), while `run_git_proc` keeps
/// `-c core.hooksPath=/dev/null` so hooks never execute.
fn refuse_any_file_hooks(
    cfg: &Config,
    worktree: &Path,
    op_label: &str,
    deadline: Option<Instant>,
) -> Result<(), Fail> {
    use std::os::unix::fs::PermissionsExt;
    let (code, out, err) = git_inspect_hooks(
        cfg,
        worktree,
        &["rev-parse", "--git-path", "hooks"],
        deadline,
    )?;
    if code != 0 {
        return Err(Fail::Failed(format!(
            "cannot check the Git hooks directory: {}",
            err.trim()
        )));
    }
    let hooks_dir = {
        let raw = out.trim_end_matches('\n');
        let p = Path::new(raw);
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            worktree.join(p)
        }
    };
    let entries = match std::fs::read_dir(&hooks_dir) {
        Ok(rd) => rd,
        Err(e) if matches!(e.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory) => {
            return Ok(());
        }
        Err(e) => {
            return Err(Fail::Failed(format!(
                "cannot read Git hooks directory `{}`: {e}",
                hooks_dir.display()
            )));
        }
    };
    let mut found: Vec<String> = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| Fail::Failed(format!("cannot read Git hooks directory: {e}")))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.ends_with(".sample") {
            continue;
        }
        let path = entry.path();
        if let Ok(meta) = std::fs::metadata(&path) {
            if meta.is_file() && (meta.permissions().mode() & 0o111 != 0) {
                found.push(name);
            }
        }
    }
    found.sort();
    if !found.is_empty() {
        return Err(Fail::Invalid(format!(
            "{op_label} cannot run the configured Git hook(s) ({}); run the reviewed operation with Git",
            found.join(", ")
        )));
    }
    Ok(())
}

/// Canonical common git directory (`git rev-parse --git-common-dir`) for `dir`,
/// using the configured `cfg.git` binary and git environment.
pub fn git_common_dir(cfg: &Config, dir: &Path, deadline: Option<Instant>) -> Option<PathBuf> {
    if !dir.is_dir() {
        return None;
    }
    let out = git(cfg, dir, &["--no-optional-locks", "rev-parse", "--git-common-dir"], deadline).ok()?;
    let trimmed = out.trim();
    if trimmed.is_empty() {
        return None;
    }
    let p = Path::new(trimmed);
    let abs = if p.is_absolute() { p.to_path_buf() } else { dir.join(p) };
    Some(std::fs::canonicalize(&abs).unwrap_or(abs))
}

/// Worktree roots reported by `git worktree list --porcelain` run in `repo_dir`,
/// using the configured `cfg.git` binary and git environment.
pub fn repo_worktree_paths(
    cfg: &Config,
    repo_dir: &Path,
    deadline: Option<Instant>,
) -> Result<Vec<PathBuf>, Fail> {
    let out = git(
        cfg,
        repo_dir,
        &["--no-optional-locks", "worktree", "list", "--porcelain"],
        deadline,
    )?;
    let mut paths = Vec::new();
    for line in out.lines() {
        if let Some(rest) = line.strip_prefix("worktree ") {
            let p = PathBuf::from(rest.trim());
            if !p.as_os_str().is_empty() {
                paths.push(p);
            }
        }
    }
    Ok(paths)
}

fn arg<'a>(args: &'a Value, key: &str) -> Result<&'a str, Fail> {
    args[key].as_str().ok_or_else(|| Fail::Invalid(format!("`{key}` is required")))
}

pub(crate) struct Worktree {
    pub path: PathBuf,
    pub branch: Option<String>,
    pub head: String,
    pub main: bool,
    /// Its directory is gone; `git worktree prune` would forget it.
    pub prunable: bool,
    pub locked: bool,
}

pub(crate) fn list_worktrees(cfg: &Config, r: &RepoConfig, deadline: Option<Instant>) -> Result<Vec<Worktree>, Fail> {
    let out = git(cfg, Path::new(&r.path), &["worktree", "list", "--porcelain"], deadline)?;
    let mut list = Vec::new();
    for block in out.split("\n\n").filter(|b| !b.trim().is_empty()) {
        let mut w = Worktree { path: PathBuf::new(), branch: None, head: String::new(), main: list.is_empty(), prunable: false, locked: false };
        for line in block.lines() {
            if let Some(p) = line.strip_prefix("worktree ") {
                w.path = PathBuf::from(p);
            } else if let Some(h) = line.strip_prefix("HEAD ") {
                w.head = h.to_string();
            } else if let Some(b) = line.strip_prefix("branch ") {
                w.branch = Some(b.strip_prefix("refs/heads/").unwrap_or(b).to_string());
            } else if line == "locked" || line.starts_with("locked ") {
                w.locked = true;
            } else if line == "prunable" || line.starts_with("prunable ") {
                w.prunable = true;
            }
        }
        list.push(w);
    }
    Ok(list)
}

/// (branch or None when detached, changed paths) of a checkout.
pub(crate) fn checkout_state(cfg: &Config, path: &Path, deadline: Option<Instant>) -> Result<(Option<String>, Vec<String>), Fail> {
    let (code, out, _) = run_git_proc(
        cfg,
        &["symbolic-ref", "-q", "--short", "HEAD"],
        path,
        deadline,
        proc::OutputPolicy::Unbounded,
        None,
        None,
    )?;
    let branch = (code == 0).then(|| out.trim().to_string());
    let changed = status_entries(cfg, path, deadline)?.into_iter().map(|e| e.path).collect();
    Ok((branch, changed))
}

/// One entry of `git status`: its two-letter code, path, and (for a rename
/// or copy) the path it came from. Read with `-z`, so names are exact.
pub(crate) struct Entry {
    pub code: String,
    pub path: String,
    pub from: Option<String>,
}

pub(crate) fn status_entries(cfg: &Config, path: &Path, deadline: Option<Instant>) -> Result<Vec<Entry>, Fail> {
    let out = git(cfg, path, &["status", "--porcelain=v1", "-z", "--untracked-files=all"], deadline)?;
    let mut parts = out.split('\0').filter(|p| !p.is_empty());
    let mut list = Vec::new();
    while let Some(p) = parts.next() {
        if p.len() < 4 {
            continue;
        }
        let code = p[..2].to_string();
        let from = if code.contains('R') || code.contains('C') { parts.next().map(String::from) } else { None };
        list.push(Entry { code, path: p[3..].to_string(), from });
    }
    Ok(list)
}

/// Ignored, untracked entries of a checkout (directories end in `/`).
pub(crate) fn ignored(cfg: &Config, path: &Path, deadline: Option<Instant>) -> Result<Vec<String>, Fail> {
    let out = git(cfg, path, &["ls-files", "--others", "--ignored", "--exclude-standard", "--directory"], deadline)?;
    Ok(out.lines().filter(|l| !l.is_empty()).map(String::from).collect())
}

/// Whether an ignored entry falls strictly under one of the repo's configured `disposable` paths.
fn is_disposable_entry(entry: &str, disposable: &[String]) -> bool {
    let e = entry.trim_end_matches('/');
    disposable.iter().any(|raw| {
        let d = raw.trim().trim_start_matches("./").trim_end_matches('/');
        !d.is_empty() && (e == d || e.starts_with(&format!("{d}/")))
    })
}

/// Whether any configured `disposable` entry is nested strictly beneath directory `dir` (ending with `/`).
fn has_nested_disposable(dir: &str, disposable: &[String]) -> bool {
    let prefix = dir.trim_end_matches('/');
    if prefix.is_empty() {
        return false;
    }
    let with_slash = format!("{prefix}/");
    disposable.iter().any(|raw| {
        let d = raw.trim().trim_start_matches("./").trim_end_matches('/');
        d.starts_with(&with_slash)
    })
}

/// Ignored entries a removal would destroy that the owner hasn't called disposable.
fn precious(cfg: &Config, r: &RepoConfig, path: &Path, deadline: Option<Instant>) -> Result<Vec<String>, Fail> {
    let mut keep = Vec::new();
    for entry in ignored(cfg, path, deadline)? {
        if is_disposable_entry(&entry, &r.disposable) {
            continue;
        }
        if entry.ends_with('/') && has_nested_disposable(&entry, &r.disposable) {
            let expanded = git(
                cfg,
                path,
                &["ls-files", "--others", "--ignored", "--exclude-standard", "--", &entry],
                deadline,
            )?;
            for sub in expanded.lines().filter(|l| !l.is_empty()) {
                if !is_disposable_entry(sub, &r.disposable) {
                    keep.push(sub.to_string());
                }
            }
        } else {
            keep.push(entry);
        }
    }
    Ok(keep)
}

/// Files over this size are refused by `commit`.
const MAX_COMMIT_FILE: u64 = 5 * 1024 * 1024;

/// Names that usually hold credentials; `commit` refuses them.
fn looks_secret(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path).to_ascii_lowercase();
    [".env", ".envrc", ".netrc", ".npmrc", ".pypirc", ".pgpass"].contains(&name.as_str())
        || name.starts_with(".env.")
        || name.contains("credentials")
        || [".pem", ".key", ".p12", ".pfx", ".keystore", ".jks", ".gpg"].iter().any(|ext| name.ends_with(ext))
        || ["id_rsa", "id_ed25519", "id_ecdsa", "id_dsa", "secrets.", "service-account"].iter().any(|p| name.starts_with(p))
}

/// The checkout a call names: the main checkout, or a worktree `worktrees` lists.
pub(crate) fn checkout_path(cfg: &Config, r: &RepoConfig, args: &Value, deadline: Option<Instant>) -> Result<PathBuf, Fail> {
    match args["worktree"].as_str() {
        None => Ok(PathBuf::from(&r.path)),
        Some(w) => {
            let want = std::fs::canonicalize(w).unwrap_or_else(|_| PathBuf::from(w));
            list_worktrees(cfg, r, deadline)?
                .into_iter()
                .map(|t| t.path)
                .find(|p| std::fs::canonicalize(p).unwrap_or_else(|_| p.clone()) == want)
                .ok_or_else(|| Fail::Denied(format!("`{w}` is not a worktree of this repository")))
        }
    }
}

fn names_in(name: &str) -> &'static [&'static str] {
    match name {
        "ahead_behind" => &["from", "to"],
        "merged" | "remote_head" | "merge_ff" | "push" | "delete_branch" | "delete_remote_branch" | "worktree_for" | "branch_exists" | "worktree_add" | "commit" | "apply_patch" | "diff" => &["branch"],
        "head" => &["ref"],
        _ => &[],
    }
}

fn branch_tip(
    cfg: &Config, main: &Path, branch: &str, deadline: Option<Instant>,
) -> Result<String, Fail> {
    valid_ref_name(branch)?;
    let reference = format!("refs/heads/{branch}^{{commit}}");
    git(cfg, main, &["rev-parse", "--verify", "--quiet", &reference], deadline)
        .map(|tip| tip.trim().to_owned())
}

pub(crate) fn target_digest(
    cfg: Option<&Config>, args: &Value, deadline: Option<Instant>,
) -> Result<String, Fail> {
    let cfg = cfg.ok_or_else(|| Fail::Denied("no repositories are configured".into()))?;
    let name = arg(args, "repo")?;
    let r = cfg.repos.get(name).ok_or_else(|| Fail::Denied(format!("unknown repository `{name}`")))?;
    let main = Path::new(&r.path);
    let extra = inspect_repo_config(cfg, main, "target_digest", deadline)?;
    let _guard = ExtraGitArgsGuard::enter(extra, Vec::new());
    branch_tip(cfg, main, arg(args, "branch")?, deadline)
}

/// A fast-forward's binding: the exact commit range, trunk tip to source tip.
/// Binding the source alone would let a rewound trunk widen the range.
fn ff_range(cfg: &Config, main: &Path, trunk: &str, branch: &str, deadline: Option<Instant>) -> Result<(String, String), Fail> {
    Ok((branch_tip(cfg, main, trunk, deadline)?, branch_tip(cfg, main, branch, deadline)?))
}

fn ff_range_digest((trunk, source): &(String, String)) -> String {
    json!({"trunk": trunk, "source": source}).to_string()
}

pub(crate) fn merge_digest(
    cfg: Option<&Config>, args: &Value, deadline: Option<Instant>,
) -> Result<String, Fail> {
    let cfg = cfg.ok_or_else(|| Fail::Denied("no repositories are configured".into()))?;
    let name = arg(args, "repo")?;
    let r = cfg.repos.get(name).ok_or_else(|| Fail::Denied(format!("unknown repository `{name}`")))?;
    let main = Path::new(&r.path);
    let extra = inspect_repo_config(cfg, main, "merge_ff", deadline)?;
    let _guard = ExtraGitArgsGuard::enter(extra, Vec::new());
    ff_range(cfg, main, &r.trunk, arg(args, "branch")?, deadline).map(|range| ff_range_digest(&range))
}

fn remote_branch_tip(
    cfg: &Config,
    r: &RepoConfig,
    main: &Path,
    branch: &str,
    deadline: Option<Instant>,
) -> Result<Option<String>, Fail> {
    valid_ref_name(branch)?;
    let refname = format!("refs/heads/{branch}");
    let out = git(cfg, main, &["ls-remote", &r.remote, &refname], deadline)?;
    Ok(out.split_whitespace().next().map(str::to_owned))
}

pub(crate) fn delete_remote_branch_digest(
    cfg: Option<&Config>,
    args: &Value,
    deadline: Option<Instant>,
) -> Result<Option<String>, Fail> {
    let cfg = cfg.ok_or_else(|| Fail::Denied("no repositories are configured".into()))?;
    let name = arg(args, "repo")?;
    let r = cfg.repos.get(name).ok_or_else(|| Fail::Denied(format!("unknown repository `{name}`")))?;
    let main = Path::new(&r.path);
    let extra = inspect_repo_config(cfg, main, "delete_remote_branch", deadline)?;
    let _guard = ExtraGitArgsGuard::enter(extra, Vec::new());
    remote_branch_tip(cfg, r, main, arg(args, "branch")?, deadline)
}

fn commit_worktree(
    cfg: &Config, r: &RepoConfig, branch: &str, deadline: Option<Instant>,
) -> Result<Worktree, Fail> {
    valid_ref_name(branch)?;
    if branch == r.trunk {
        return Err(Fail::Invalid(format!("refusing to commit on the trunk ({branch}); commit in a branch's worktree")));
    }
    list_worktrees(cfg, r, deadline)?.into_iter()
        .find(|w| !w.main && !w.prunable && w.branch.as_deref() == Some(branch))
        .ok_or_else(|| Fail::Invalid(format!("branch {branch} has no worktree to commit from")))
}

struct IndexFile(PathBuf);

impl Drop for IndexFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

struct StagedCommit {
    head: String,
    tree: String,
    _index_lock: IndexFile,
}

impl StagedCommit {
    fn digest(&self) -> String {
        json!({"head": self.head, "tree": self.tree}).to_string()
    }
}

fn staged_commit(cfg: &Config, worktree: &Path, branch: &str, deadline: Option<Instant>) -> Result<StagedCommit, Fail> {
    use std::os::unix::fs::OpenOptionsExt;
    let index = git(cfg, worktree, &["rev-parse", "--git-path", "index"], deadline)?;
    let index = worktree.join(index.trim_end_matches('\n'));
    let storage = |e: std::io::Error| Fail::Failed(format!("cannot read the staged tree: {e}"));
    let create = |path: &Path| {
        std::fs::OpenOptions::new().create_new(true).write(true).mode(0o600).open(path).map_err(storage)
    };
    let mut lock_path = index.as_os_str().to_owned();
    lock_path.push(".lock");
    let lock_path = PathBuf::from(lock_path);
    create(&lock_path)?;
    let index_lock = IndexFile(lock_path);

    let reference = format!("refs/heads/{branch}");
    let checked_out = git(cfg, worktree, &["symbolic-ref", "--quiet", "HEAD"], deadline)?;
    if checked_out.trim() != reference {
        return Err(Fail::Invalid(format!("branch {branch} is no longer checked out in the worktree")));
    }
    let head = branch_tip(cfg, worktree, branch, deadline)?;
    // write-tree takes its own lock and may update the cache in the index.
    // Give it a copy while the real index stays locked through publication.
    let copy_path = index.with_file_name(crate::util::new_id("summonr-index"));
    let mut copy = create(&copy_path)?;
    let _scratch_lock = IndexFile(copy_path.with_extension("lock"));
    let scratch = IndexFile(copy_path);
    std::io::copy(&mut std::fs::File::open(&index).map_err(storage)?, &mut copy).map_err(storage)?;
    drop(copy);
    let (code, out, err) = run_git_proc(
        cfg,
        &["--no-replace-objects", "write-tree"],
        worktree,
        deadline,
        proc::OutputPolicy::Unbounded,
        None,
        Some(&scratch.0),
    )?;
    if code != 0 {
        return Err(Fail::Failed(format!("git write-tree: {}", err.trim())));
    }
    let tree = out.trim().to_owned();
    if tree == git(cfg, worktree, &["--no-replace-objects", "rev-parse", &format!("{head}^{{tree}}")], deadline)?.trim() {
        return Err(Fail::Invalid("no staged changes to review; stage the files before filing the commit".into()));
    }
    Ok(StagedCommit { head, tree, _index_lock: index_lock })
}

/// Compute `(head, tree)` from a private temporary copy of the worktree's
/// index without ever creating `<gitdir>/index.lock`. When `stage_all` is true,
/// `git add --all -- .` runs against the private copy only.
fn readonly_index_tree(
    cfg: &Config,
    worktree: &Path,
    branch: &str,
    stage_all: bool,
    deadline: Option<Instant>,
) -> Result<(String, String), Fail> {
    use std::os::unix::fs::OpenOptionsExt;
    let index = git(cfg, worktree, &["rev-parse", "--git-path", "index"], deadline)?;
    let index = worktree.join(index.trim_end_matches('\n'));
    let storage = |e: std::io::Error| Fail::Failed(format!("cannot read the staged tree: {e}"));
    let reference = format!("refs/heads/{branch}");
    let checked_out = git(cfg, worktree, &["symbolic-ref", "--quiet", "HEAD"], deadline)?;
    if checked_out.trim() != reference {
        return Err(Fail::Invalid(format!("branch {branch} is no longer checked out in the worktree")));
    }
    let head = branch_tip(cfg, worktree, branch, deadline)?;
    // TH2: place the private read-only index copy inside a 0700 directory
    // under Summonr's state dir (never directly in ritual-writable TMPDIR).
    let ro_dir = RO_INDEX_STATE_DIR
        .with(|c| c.borrow().clone())
        .or_else(|| std::env::var_os("SUMMONR_HOME").map(|h| PathBuf::from(h).join("state/ro-index")))
        .unwrap_or_else(|| {
            std::env::temp_dir().join(format!("summonr-ro-index-{}", std::process::id()))
        });
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        let _ = std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&ro_dir);
    }
    let copy_path = ro_dir.join(crate::util::new_id("summonr-ro-index"));
    let mut copy = std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&copy_path)
        .map_err(storage)?;
    let _scratch_lock = IndexFile(copy_path.with_extension("lock"));
    let scratch = IndexFile(copy_path);
    std::io::copy(&mut std::fs::File::open(&index).map_err(storage)?, &mut copy).map_err(storage)?;
    drop(copy);
    if stage_all {
        let (acode, _, aerr) = run_git_proc(
            cfg,
            &["add", "--all", "--", "."],
            worktree,
            deadline,
            proc::OutputPolicy::Unbounded,
            None,
            Some(&scratch.0),
        )?;
        if acode != 0 {
            return Err(Fail::Failed(format!("git add (private index): {}", aerr.trim())));
        }
    }
    let (code, out, err) = run_git_proc(
        cfg,
        &["--no-replace-objects", "write-tree"],
        worktree,
        deadline,
        proc::OutputPolicy::Unbounded,
        None,
        Some(&scratch.0),
    )?;
    if code != 0 {
        return Err(Fail::Failed(format!("git write-tree: {}", err.trim())));
    }
    Ok((head, out.trim().to_owned()))
}

/// The paths a `git.commit` (derived from a private read-only index copy —
/// matching the exact tree `op_commit` will commit) or `git.merge_ff` (the
/// trunk-to-branch range) would change, as absolute paths in the checkout they
/// land in. Read-only: never takes `<gitdir>/index.lock`.
pub fn write_changed_paths(
    cfg: &Config, tool: &str, args: &Value, deadline: Option<Instant>,
) -> Result<Vec<PathBuf>, Fail> {
    let name = arg(args, "repo")?;
    let r = cfg.repos.get(name).ok_or_else(|| Fail::Denied(format!("unknown repository {name}")))?;
    let branch = arg(args, "branch")?;
    valid_ref_name(branch)?;
    match tool {
        "commit" => {
            let w = commit_worktree(cfg, r, branch, deadline)?;
            let vetted_global = vetted_global_config_args(cfg, &w.path, deadline);
            let neutralise = inspect_repo_config(cfg, &w.path, "commit", deadline)?;
            let _guard = ExtraGitArgsGuard::enter(neutralise, vetted_global);
            let (head, idx_tree) = readonly_index_tree(cfg, &w.path, branch, false, deadline)?;
            let head_tree = git(
                cfg,
                &w.path,
                &["--no-replace-objects", "rev-parse", &format!("{head}^{{tree}}")],
                deadline,
            )?;
            let tree = if idx_tree != head_tree.trim() {
                // Index already has staged changes: `op_commit` commits ONLY this tree.
                idx_tree
            } else {
                // Clean index: `op_commit` stages all working-tree changes first.
                let (_, all_tree) = readonly_index_tree(cfg, &w.path, branch, true, deadline)?;
                if all_tree == head_tree.trim() {
                    return Ok(Vec::new());
                }
                all_tree
            };
            let changed = staged_commit_paths_for(cfg, &w.path, &head, &tree, false, deadline)?;
            if changed.is_empty() {
                return Err(Fail::Failed(
                    "git returned an empty staged change list for a non-empty staged tree".into(),
                ));
            }
            record_checked_commit_tree(name, branch, tree);
            Ok(changed.into_iter().map(|p| w.path.join(p)).collect())
        }
        "merge_ff" => {
            let main = PathBuf::from(&r.path);
            let extra = inspect_repo_config(cfg, &main, "merge_ff", deadline)?;
            let _guard = ExtraGitArgsGuard::enter(extra, Vec::new());
            let range = format!("{}...{branch}", r.trunk);
            let raw = git(
                cfg,
                &main,
                &["--no-optional-locks", "diff", "--no-renames", "--name-only", "-z", &range, "--"],
                deadline,
            )?;
            Ok(raw.split_terminator('\0').map(|p| main.join(p)).collect())
        }
        other => Err(Fail::Invalid(format!("git.{other} has no changed-path set"))),
    }
}

pub(crate) fn commit_digest(
    cfg: Option<&Config>, args: &Value, deadline: Option<Instant>,
) -> Result<String, Fail> {
    let cfg = cfg.ok_or_else(|| Fail::Denied("no repositories are configured".into()))?;
    let name = arg(args, "repo")?;
    let r = cfg.repos.get(name).ok_or_else(|| Fail::Denied(format!("unknown repository {name}")))?;
    let branch = arg(args, "branch")?;
    let internal_cap = deadline.is_none();
    let cap_15s = Instant::now() + std::time::Duration::from_secs(15);
    let bounded = Some(deadline.map_or(cap_15s, |d| d.min(cap_15s)));
    let map_timeout = |e: Fail| match e {
        Fail::Exhausted(msg) if internal_cap => Fail::Failed(format!("git timeout: {msg}")),
        other => other,
    };
    let main = Path::new(&r.path);
    let extra = inspect_repo_config(cfg, main, "commit", bounded).map_err(map_timeout)?;
    let _guard = ExtraGitArgsGuard::enter(extra, Vec::new());
    let worktree = commit_worktree(cfg, r, branch, bounded).map_err(map_timeout)?;
    // SH1: also inspect worktree config before running `readonly_index_tree` / `write-tree`.
    let wt_extra = inspect_repo_config(cfg, &worktree.path, "commit", bounded).map_err(map_timeout)?;
    let _wt_guard = ExtraGitArgsGuard::enter(wt_extra, Vec::new());
    // RL2: compute the petition digest from a private read-only index copy,
    // never taking the worktree's real `<gitdir>/index.lock`.
    let (head, tree) = readonly_index_tree(cfg, &worktree.path, branch, false, bounded).map_err(map_timeout)?;
    let head_tree = git(
        cfg,
        &worktree.path,
        &["--no-replace-objects", "rev-parse", &format!("{head}^{{tree}}")],
        bounded,
    )
    .map_err(map_timeout)?;
    if tree == head_tree.trim() {
        return Err(Fail::Invalid(
            "no staged changes to review; stage the files before filing the commit".into(),
        ));
    }
    Ok(json!({"head": head, "tree": tree}).to_string())
}

fn staged_commit_paths(
    cfg: &Config, worktree: &Path, commit: &StagedCommit, deadline: Option<Instant>,
) -> Result<Vec<String>, Fail> {
    staged_commit_paths_for(cfg, worktree, &commit.head, &commit.tree, true, deadline)
}

fn staged_commit_paths_for(
    cfg: &Config, worktree: &Path, head: &str, tree: &str, check_policy: bool, deadline: Option<Instant>,
) -> Result<Vec<String>, Fail> {
    let raw = git(cfg, worktree, &[
        "--no-replace-objects", "diff-tree", "-r", "--no-renames", "--no-abbrev", "--raw", "-z", head, tree,
    ], deadline)?;
    let invalid = || Fail::Failed("git returned an invalid staged change list".into());
    let mut records = raw.split_terminator('\0');
    let mut changed = Vec::new();
    let mut blob_ids: Vec<(String, String)> = Vec::new();
    while let Some(header) = records.next() {
        let path = records.next().ok_or_else(invalid)?;
        let mut fields = header.split_whitespace();
        let mode = fields.nth(1).ok_or_else(invalid)?;
        let id = fields.nth(1).ok_or_else(invalid)?;
        if check_policy && looks_secret(path) {
            return Err(Fail::Invalid(format!(
                "refusing to commit staged file that looks like a secret or exceeds {} MiB: {path:?}",
                MAX_COMMIT_FILE / (1024 * 1024),
            )));
        }
        if check_policy && matches!(mode, "100644" | "100755") {
            blob_ids.push((id.to_owned(), path.to_owned()));
        }
        changed.push(path.to_owned());
    }
    // Batch blob size checks in one `git cat-file --batch-check` call (NL1).
    if !blob_ids.is_empty() {
        let mut stdin = String::new();
        for (id, _) in &blob_ids {
            stdin.push_str(id);
            stdin.push('\n');
        }
        let (code, out, err) = run_git_proc(
            cfg,
            &["--no-replace-objects", "cat-file", "--batch-check=%(objectsize)"],
            worktree,
            deadline,
            proc::OutputPolicy::Unbounded,
            Some(stdin.as_bytes()),
            None,
        )?;
        if code != 0 {
            return Err(Fail::Failed(format!("git cat-file: {}", err.trim())));
        }
        let sizes: Vec<&str> = out.lines().collect();
        if sizes.len() != blob_ids.len() {
            return Err(invalid());
        }
        for (size_str, (_, path)) in sizes.iter().zip(blob_ids.iter()) {
            let sz = size_str.trim().parse::<u64>().map_err(|_| invalid())?;
            if sz > MAX_COMMIT_FILE {
                return Err(Fail::Invalid(format!(
                    "refusing to commit staged file that looks like a secret or exceeds {} MiB: {path:?}",
                    MAX_COMMIT_FILE / (1024 * 1024),
                )));
            }
        }
    }
    Ok(changed)
}

fn apply_staged_commit(
    cfg: &Config, worktree: &Path, branch: &str, staged: StagedCommit,
    message: &str, deadline: Option<Instant>,
) -> Result<Value, Fail> {
    // Detect owner-configured file hooks of any event; refuse rather than
    // silently skipping them (SH1 + SL4).
    refuse_any_file_hooks(cfg, worktree, "git.commit", deadline)?;
    let changed = staged_commit_paths(cfg, worktree, &staged, deadline)?;
    let args = [
        "--no-replace-objects", "commit-tree", &staged.tree, "-p", &staged.head, "-m", message,
    ];
    let commit = git(cfg, worktree, &args, deadline)?;
    let commit = commit.trim();
    let reference = format!("refs/heads/{branch}");
    git(cfg, worktree, &["update-ref", "--no-deref", "-m", "summonr: approve held commit", &reference, commit, &staged.head], deadline)
        .map_err(|e| {
            let why = e.message();
            if why.contains("but expected") || why.contains("unable to resolve reference") {
                Fail::Stale { current: None, message: format!("branch {branch} moved while applying the reviewed commit") }
            } else {
                e
            }
        })?;
    Ok(json!({"commit":commit,"files":changed}))
}

fn write_tip(
    cfg: &Config, main: &Path, branch: &str, auth: &Authority<'_>,
) -> Result<String, Fail> {
    let tip = branch_tip(cfg, main, branch, auth.deadline);
    if let Some(want) = auth.expected_digest {
        return reagent::verify_binding(
            want, tip, |tip| Some(tip.clone()),
            format!("branch `{branch}` changed after its petition was filed"),
        );
    }
    tip
}

/// What `clean-merged` may remove: worktrees and branches fully merged into
/// the trunk with nothing uncommitted. Everything else stays, with a reason.
fn cleanup_plan(cfg: &Config, r: &RepoConfig, d: Option<Instant>) -> Result<Value, Fail> {
    let main = Path::new(&r.path);
    let merged = |b: &str| git_test(cfg, main, &["merge-base", "--is-ancestor", b, &r.trunk], d);
    let trees = list_worktrees(cfg, r, d)?;
    let mut worktrees = Vec::new();
    for w in trees.iter().filter(|w| !w.main) {
        let (action, reason) = if w.prunable {
            ("keep", "prunable: its directory is gone; run git worktree prune".to_string())
        } else if w.locked {
            ("keep", "locked".to_string())
        } else {
            let (_, changed) = checkout_state(cfg, &w.path, d)?;
            let keep = precious(cfg, r, &w.path, d)?;
            match &w.branch {
                None => ("keep", "detached HEAD".to_string()),
                Some(_) if !changed.is_empty() => ("keep", format!("uncommitted changes: {}", changed.join(", "))),
                Some(_) if !keep.is_empty() => ("keep", format!("ignored files that removal would delete: {}", keep.join(", "))),
                Some(b) if !merged(b)? => ("keep", format!("{b} is not merged into {}", r.trunk)),
                Some(_) => ("remove", "merged and clean".to_string()),
            }
        };
        worktrees.push(json!({"path": w.path, "branch": w.branch, "action": action, "reason": reason}));
    }
    let current = trees.iter().find(|w| w.main).and_then(|w| w.branch.clone());
    let out = git(cfg, main, &["for-each-ref", "--format=%(refname:short)", "refs/heads"], d)?;
    let mut branches = Vec::new();
    for b in out.lines().filter(|l| !l.is_empty()) {
        let in_tree = trees.iter().find(|w| !w.main && w.branch.as_deref() == Some(b));
        let (action, reason) = if b == r.trunk {
            ("keep", "the trunk".to_string())
        } else if current.as_deref() == Some(b) {
            ("keep", "checked out in the main checkout".to_string())
        } else if let Some(w) = in_tree {
            ("keep", format!("checked out in {}", w.path.display()))
        } else if !merged(b)? {
            ("keep", format!("not merged into {}", r.trunk))
        } else {
            ("remove", "merged".to_string())
        };
        branches.push(json!({"name": b, "action": action, "reason": reason}));
    }
    Ok(json!({"worktrees": worktrees, "branches": branches}))
}

/// Git quotes unusual path bytes in line-oriented output. Preserve that
/// spelling so distinct paths (including non-UTF-8 paths) stay distinct.
fn history(cfg: &Config, cwd: &Path, since: Option<&str>, deadline: Option<Instant>) -> Result<Value, Fail> {
    const MAX_OUTPUT: usize = 256 * 1024;
    let window = format!("--since-as-filter={}", since.unwrap_or("7 days ago"));
    let limit = if since.is_some() { "--max-count=101" } else { "--max-count=30" };
    let run = |args: &[&str]| {
        run_git_proc(
            cfg,
            args,
            cwd,
            deadline,
            proc::OutputPolicy::KeepTail(MAX_OUTPUT + 1),
            None,
            None,
        )
    };
    let (code, head, err) = run(&["rev-parse", "--verify", "--quiet", "HEAD"])?;
    if code == 1 {
        return Ok(json!([]));
    }
    if code != 0 {
        return Err(Fail::Failed(format!("git rev-parse: {}", err.trim())));
    }
    let head = head.trim();
    let malformed = || Fail::Failed("git log returned malformed history".into());
    let valid_id = |id: &str| matches!(id.len(), 40 | 64) && id.bytes().all(|b| b.is_ascii_hexdigit());
    if !valid_id(head) {
        return Err(malformed());
    }

    let args = [
        "--no-replace-objects", "-c", "core.quotepath=true", "log", limit, &window,
        "--format=%x00%H%x00%an <%ae>%x00%s%x00", "--encoding=UTF-8",
        "--name-only", "--diff-merges=first-parent", "--no-renames", "--no-notes",
        "--no-decorate", "--no-color", "--no-show-signature", "--no-ext-diff",
        "--no-textconv", "--full-diff", head, "--",
    ];
    let (code, out, err) = run(&args)?;
    if code != 0 {
        return Err(Fail::Failed(format!("git log: {}", err.trim())));
    }
    if out.len() > MAX_OUTPUT {
        return Err(Fail::Invalid("git log exceeds 256 KiB; use a shorter history window".into()));
    }
    let mut fields = out.split('\0');
    if fields.next() != Some("") {
        return Err(malformed());
    }
    let mut commits = Vec::new();
    while let Some(id) = fields.next() {
        if !valid_id(id) {
            return Err(malformed());
        }
        let author = fields.next().ok_or_else(malformed)?;
        let subject = fields.next().ok_or_else(malformed)?;
        let files: Vec<_> = fields.next().ok_or_else(malformed)?
            .split('\n').filter(|path| !path.is_empty()).collect();
        commits.push(json!({
            "id": id, "author": author, "subject": subject, "files": files,
            "kind": conventional_kind(subject).unwrap_or("other"),
        }));
    }
    if commits.len() > 100 {
        return Err(Fail::Invalid("git log window exceeds 100 commits; use a more recent --since".into()));
    }
    Ok(json!(commits))
}

fn conventional_kind(subject: &str) -> Option<&str> {
    let (prefix, _) = subject.split_once(": ")?;
    let prefix = prefix.strip_suffix('!').unwrap_or(prefix);
    let kind = match prefix.split_once('(') {
        Some((kind, scope)) if scope.ends_with(')') && scope.len() > 1 => kind,
        Some(_) => return None,
        None => prefix,
    };
    (!kind.is_empty() && kind.bytes().all(|b| b.is_ascii_alphabetic())).then_some(kind)
}

impl Reagent for Git {
    fn name(&self) -> &'static str {
        "git"
    }
    fn tools(&self) -> &'static [ToolSpec] {
        TOOLS
    }
    fn scope_kind(&self) -> ScopeKind {
        ScopeKind::Named("repo")
    }
    fn target_digest(
        &self,
        _: Option<&str>,
        cfg: Option<&Config>,
        tool: &str,
        args: &Value,
        deadline: Option<Instant>,
    ) -> Result<Option<String>, Fail> {
        match tool {
            "push" => target_digest(cfg, args, deadline).map(Some),
            "merge_ff" => merge_digest(cfg, args, deadline).map(Some),
            "commit" => commit_digest(cfg, args, deadline).map(Some),
            "delete_remote_branch" => delete_remote_branch_digest(cfg, args, deadline),
            _ => Ok(None),
        }
    }
    fn output_type(
        &self,
        tool: &str,
        _: Option<&BTreeMap<String, Value>>,
        _: &BTreeMap<String, Ty>,
    ) -> Option<Ty> {
        Some(match tool {
            "repos" => Ty::List(Box::new(Ty::Str)),
            "log" => Ty::List(Box::new(closed_obj([
                ("id", Ty::Str),
                ("author", Ty::Str),
                ("subject", Ty::Str),
                ("kind", Ty::Str),
                ("files", Ty::List(Box::new(Ty::Str))),
            ]))),
            "status" => closed_obj([
                ("branch", nullable(Ty::Str)),
                ("clean", Ty::Bool),
                ("summary", Ty::Str),
                ("changed", Ty::List(Box::new(Ty::Str))),
            ]),
            "ahead_behind" => closed_obj([("ahead", Ty::Int), ("behind", Ty::Int)]),
            "merged" => closed_obj([("merged", Ty::Bool)]),
            "head" => closed_obj([("commit", Ty::Str)]),
            "remote_head" => closed_obj([("commit", nullable(Ty::Str))]),
            "worktrees" => Ty::List(Box::new(closed_obj([
                ("path", Ty::Str),
                ("branch", nullable(Ty::Str)),
                ("head", Ty::Str),
                ("clean", nullable(Ty::Bool)),
                ("main", Ty::Bool),
                ("prunable", Ty::Bool),
                ("locked", Ty::Bool),
            ]))),
            "branches" => Ty::List(Box::new(closed_obj([
                ("name", Ty::Str),
                ("merged", Ty::Bool),
                ("current", Ty::Bool),
            ]))),
            "info" => closed_obj([("trunk", Ty::Str), ("remote", Ty::Str)]),
            "worktree_for" => closed_obj([
                ("path", nullable(Ty::Str)),
                ("clean", nullable(Ty::Bool)),
                ("summary", Ty::Str),
                ("changed", Ty::List(Box::new(Ty::Str))),
            ]),
            "branch_exists" => closed_obj([("exists", Ty::Bool)]),
            "cleanup_plan" => closed_obj([
                (
                    "worktrees",
                    Ty::List(Box::new(closed_obj([
                        ("path", Ty::Str),
                        ("branch", nullable(Ty::Str)),
                        ("action", Ty::Str),
                        ("reason", Ty::Str),
                    ]))),
                ),
                (
                    "branches",
                    Ty::List(Box::new(closed_obj([
                        ("name", Ty::Str),
                        ("action", Ty::Str),
                        ("reason", Ty::Str),
                    ]))),
                ),
            ]),
            "fetch" => closed_obj([("fetched", Ty::Bool)]),
            "merge_ff" => closed_obj([("trunk", Ty::Str), ("commit", Ty::Str)]),
            "push" => closed_obj([("branch", Ty::Str), ("commit", Ty::Str)]),
            "delete_branch" => closed_obj([("deleted", Ty::Str)]),
            "delete_remote_branch" => closed_obj([
                ("deleted", Ty::Str),
                ("remote", Ty::Str),
                ("existed", Ty::Bool),
            ]),
            "remove_worktree" => closed_obj([("removed", Ty::Str)]),
            "worktree_add" => closed_obj([
                ("path", Ty::Str),
                ("branch", Ty::Str),
                ("commit", Ty::Str),
            ]),
            "commit" => closed_obj([
                ("commit", Ty::Str),
                ("files", Ty::List(Box::new(Ty::Str))),
            ]),
            "hash_paths" => closed_obj([
                (
                    "hashes",
                    Ty::Obj {
                        fields: BTreeMap::new(),
                        closed: false,
                    },
                ),
                ("digest", Ty::Str),
            ]),
            "diff" => closed_obj([
                ("base_sha", Ty::Str),
                ("head_sha", Ty::Str),
                ("patch", Ty::Str),
                ("files", Ty::List(Box::new(Ty::Str))),
            ]),
            "apply_patch" => closed_obj([
                ("applied", Ty::Bool),
                ("already_applied", Ty::Bool),
                ("files", Ty::List(Box::new(Ty::Str))),
                ("reason", nullable(Ty::Str)),
            ]),
            _ => return None,
        })
    }
    fn schema(&self, name: &str) -> Option<Value> {
        let s = |props: Value, req: &[&str]| json!({"type": "object", "properties": props, "required": req, "additionalProperties": false});
        let repo = json!({"type": "string", "minLength": 1, "maxLength": 32});
        let name_s = json!({"type": "string", "minLength": 1, "maxLength": 200});
        Some(match name {
            "repos" => s(json!({}), &[]),
            "log" => s(json!({"repo": repo, "since": {"type": "string", "minLength": 1, "maxLength": 100}}), &["repo"]),
            "status" => s(json!({"repo": repo, "worktree": {"type": "string", "minLength": 1, "maxLength": 4096}}), &["repo"]),
            "ahead_behind" => s(json!({"repo": repo, "from": name_s, "to": name_s}), &["repo", "from", "to"]),
            "merge_ff" => s(json!({"repo": repo, "branch": name_s, "expect": {"type": "string", "minLength": 40, "maxLength": 64}}), &["repo", "branch"]),
            "merged" | "remote_head" | "push" | "delete_branch" | "delete_remote_branch" | "worktree_for" | "branch_exists" | "worktree_add" => {
                s(json!({"repo": repo, "branch": name_s}), &["repo", "branch"])
            }
            "info" | "cleanup_plan" | "worktrees" | "branches" | "fetch" => s(json!({"repo": repo}), &["repo"]),
            "commit" => s(json!({"repo": repo, "branch": name_s, "message": {"type": "string", "minLength": 1, "maxLength": 10000}}), &["repo", "branch", "message"]),
            "hash_paths" => s(json!({
                "repo": repo,
                "worktree": {"type": "string", "minLength": 1, "maxLength": 4096},
                "paths": {"type": "array", "maxItems": 1000, "items": {"type": "string", "minLength": 1, "maxLength": 1024}}
            }), &["repo", "paths"]),
            "diff" => s(json!({
                "repo": repo,
                "branch": name_s,
                "base": name_s
            }), &["repo", "branch"]),
            "apply_patch" => s(json!({
                "repo": repo,
                "branch": name_s,
                "patch": {"type": "string", "maxLength": 1048576}
            }), &["repo", "branch", "patch"]),
            "remove_worktree" => s(json!({"repo": repo, "path": {"type": "string", "minLength": 1, "maxLength": 4096}}), &["repo", "path"]),
            "head" => s(json!({"repo": repo, "ref": name_s}), &["repo", "ref"]),
            _ => return None,
        })
    }
    fn authorize(&self, _: Option<&str>, name: &str, args: &Value, auth: &Authority) -> Result<(), Fail> {
        if name == "repos" {
            config(auth)?;
            return reagent::require(auth, reagent::need("git", "repos", &[], &[]));
        }
        let repo_name = arg(args, "repo")?;
        repo(auth, repo_name)?;
        for key in names_in(name) {
            valid_ref_name(arg(args, key)?)?;
        }
        if name == "diff" {
            if let Some(base) = args.get("base").and_then(Value::as_str) {
                valid_ref_name(base)?;
            }
        }
        reagent::require(auth, reagent::need("git", name, &[("repo", repo_name)], &[]))
    }
    fn call(&self, root: Option<&str>, name: &str, args: &Value, auth: &Authority) -> Result<Value, Fail> {
        self.authorize(root, name, args, auth)?;
        let cfg = config(auth)?;
        let d = auth.deadline;
        if name == "repos" {
            return Ok(json!(cfg.repos.keys().collect::<Vec<_>>()));
        }
        let r = repo(auth, arg(args, "repo")?)?;
        let main = Path::new(&r.path);
        // TH3: include any file-grant roots from `auth.grants` alongside any
        // broader ritual/children grant roots already registered by `exec`.
        let mut auth_file_roots: Vec<PathBuf> = RITUAL_WRITABLE_ROOTS.with(|c| c.borrow().clone());
        for g in auth.grants {
            if g.reagent == "file" {
                for key in ["root", "under"] {
                    if let Some(p) = g.on.get(key) {
                        auth_file_roots.push(PathBuf::from(p));
                    }
                }
            }
        }
        let state_dir_cur = RO_INDEX_STATE_DIR.with(|c| c.borrow().clone());
        let _op_guard = GitOpGuard::enter(name);
        let _ctx_guard = enter_git_run_context(auth_file_roots, state_dir_cur);
        let vetted_global = vetted_global_config_args(cfg, main, d);
        let _git_guard = ExtraGitArgsGuard::enter(Vec::new(), vetted_global);
        let extra = inspect_repo_config(cfg, main, name, d)?;
        _git_guard.set_args(extra);
        if matches!(
            name,
            "commit"
                | "push"
                | "merge_ff"
                | "worktree_add"
                | "apply_patch"
                | "delete_branch"
                | "delete_remote_branch"
                | "remove_worktree"
        ) {
            refuse_owner_signing_config(cfg, main, &format!("git.{name}"), d)?;
            refuse_any_file_hooks(cfg, main, &format!("git.{name}"), d)?;
        }
        match name {
            "log" => history(cfg, main, args["since"].as_str(), d),
            "status" => {
                let path = checkout_path(cfg, r, args, d)?;
                let (branch, changed) = checkout_state(cfg, &path, d)?;
                Ok(json!({"branch": branch, "clean": changed.is_empty(), "summary": change_summary(&changed), "changed": changed}))
            }
            "ahead_behind" => {
                let range = format!("{}...{}", arg(args, "from")?, arg(args, "to")?);
                let out = git(cfg, main, &["rev-list", "--left-right", "--count", &range], d)?;
                let mut n = out.split_whitespace().map(|x| x.parse::<i64>().unwrap_or(0));
                Ok(json!({"ahead": n.next().unwrap_or(0), "behind": n.next().unwrap_or(0)}))
            }
            "merged" => {
                let merged = git_test(cfg, main, &["merge-base", "--is-ancestor", arg(args, "branch")?, &r.trunk], d)?;
                Ok(json!({"merged": merged}))
            }
            "head" => {
                let spec = format!("{}^{{commit}}", arg(args, "ref")?);
                Ok(json!({"commit": git(cfg, main, &["rev-parse", "--verify", "--quiet", &spec], d)?.trim()}))
            }
            "remote_head" => {
                let refname = format!("refs/heads/{}", arg(args, "branch")?);
                let out = git(cfg, main, &["ls-remote", &r.remote, &refname], d)?;
                Ok(json!({"commit": out.split_whitespace().next()}))
            }
            "worktrees" => {
                let mut list = Vec::new();
                for w in list_worktrees(cfg, r, d)? {
                    let clean = if w.prunable { Value::Null } else { json!(checkout_state(cfg, &w.path, d)?.1.is_empty()) };
                    list.push(json!({"path": w.path, "branch": w.branch, "head": w.head, "clean": clean, "main": w.main, "prunable": w.prunable, "locked": w.locked}));
                }
                Ok(Value::Array(list))
            }
            "branches" => {
                let out = git(cfg, main, &["for-each-ref", "--format=%(refname:short)%09%(HEAD)", "refs/heads"], d)?;
                let mut list = Vec::new();
                for line in out.lines().filter(|l| !l.is_empty()) {
                    let (b, current) = match line.split_once('\t') {
                        Some((b, h)) => (b.to_string(), h.trim() == "*"),
                        None => (line.to_string(), false),
                    };
                    let merged = git_test(cfg, main, &["merge-base", "--is-ancestor", &b, &r.trunk], d)?;
                    list.push(json!({"name": b, "merged": merged, "current": current}));
                }
                Ok(Value::Array(list))
            }
            "info" => Ok(json!({"trunk": r.trunk, "remote": r.remote})),
            "worktree_for" => {
                let branch = arg(args, "branch")?;
                match list_worktrees(cfg, r, d)?.into_iter().find(|w| !w.main && !w.prunable && w.branch.as_deref() == Some(branch)) {
                    Some(w) => {
                        let (_, changed) = checkout_state(cfg, &w.path, d)?;
                        Ok(json!({"path": w.path, "clean": changed.is_empty(), "summary": change_summary(&changed), "changed": changed}))
                    }
                    None => Ok(json!({"path": null, "clean": null, "summary": "", "changed": []})),
                }
            }
            "branch_exists" => {
                let refname = format!("refs/heads/{}", arg(args, "branch")?);
                Ok(json!({"exists": git_test(cfg, main, &["show-ref", "--verify", "--quiet", &refname], d)?}))
            }
            "cleanup_plan" => cleanup_plan(cfg, r, d),
            "fetch" => {
                git(cfg, main, &["fetch", "--quiet", &r.remote], d)?;
                Ok(json!({"fetched": true}))
            }
            "merge_ff" => op_merge_ff(cfg, r, main, args, auth, d),
            "push" => {
                let branch = arg(args, "branch")?;
                let tip = write_tip(cfg, main, branch, auth)?;
                let refspec = format!("{tip}:refs/heads/{branch}");
                git(cfg, main, &[
                    "push", "--quiet", "--no-follow-tags", "--recurse-submodules=no",
                    &r.remote, &refspec,
                ], d)?;
                Ok(json!({"branch": branch, "commit": tip}))
            }
            "delete_branch" => op_delete_branch(cfg, r, main, args, d),
            "delete_remote_branch" => op_delete_remote_branch(cfg, r, main, args, auth, d),
            "remove_worktree" => op_remove_worktree(cfg, r, main, args, d),
            "worktree_add" => op_worktree_add(cfg, r, main, args, d),
            "commit" => op_commit(cfg, r, args, auth, d),
            "hash_paths" => {
                let path = checkout_path(cfg, r, args, d)?;
                let paths = args["paths"]
                    .as_array()
                    .ok_or_else(|| Fail::Invalid("`paths` must be an array of relative paths".into()))?;
                hash_checkout_paths(&path, paths, auth)
            }
            "diff" => op_diff(cfg, r, main, args, d),
            "apply_patch" => op_apply_patch(cfg, r, args, d),
            other => Err(Fail::Failed(format!("reagent `git` has no tool `{other}`"))),
        }
    }
}

fn op_merge_ff(cfg: &Config, r: &RepoConfig, main: &Path, args: &Value, auth: &Authority, d: Option<Instant>) -> Result<Value, Fail> {
                let branch = arg(args, "branch")?;
                let (on, changed) = checkout_state(cfg, main, d)?;
                if on.as_deref() != Some(r.trunk.as_str()) {
                    return Err(Fail::Invalid(format!("the main checkout is not on {}", r.trunk)));
                }
                if !changed.is_empty() {
                    return Err(Fail::Invalid(format!("the main checkout has uncommitted changes: {}", changed.join(", "))));
                }
                // Merge exactly the range that was reviewed, if the write was held.
                let range = ff_range(cfg, main, &r.trunk, branch, auth.deadline);
                let (_, tip) = match auth.expected_digest {
                    Some(want) => reagent::verify_binding(
                        want, range, |range| Some(ff_range_digest(range)),
                        format!("{} or `{branch}` changed after its petition was filed", r.trunk),
                    )?,
                    None => range?,
                };
                // And exactly the commit that was checked, if one was named.
                if let Some(want) = args["expect"].as_str() {
                    if want != tip {
                        return Err(Fail::Invalid(format!("{branch} moved since it was tested (tested {want}, now {tip})")));
                    }
                }
                if !git_test(cfg, main, &["merge-base", "--is-ancestor", &r.trunk, &tip], d)? {
                    let range = format!("{branch}..{}", r.trunk);
                    let lacks = git(cfg, main, &["rev-list", "--count", &range], d)?;
                    return Err(Fail::Invalid(format!(
                        "{branch} does not fast-forward {} ({} has {} commit(s) it lacks)",
                        r.trunk,
                        r.trunk,
                        lacks.trim()
                    )));
                }
                // An ignored file in the main checkout at a path the branch adds
                // would be silently overwritten by the merge: refuse instead.
                let range = format!("{}..{tip}", r.trunk);
                let added = git(cfg, main, &["diff", "--name-only", "--diff-filter=A", &range], d)?;
                let ignored_here = ignored(cfg, main, d)?;
                let clobbered: Vec<&str> = added
                    .lines()
                    .filter(|a| ignored_here.iter().any(|e| e == a || (e.ends_with('/') && a.starts_with(e.as_str()))))
                    .collect();
                if !clobbered.is_empty() {
                    return Err(Fail::Invalid(format!(
                        "merging {branch} would overwrite ignored files in the main checkout: {}",
                        clobbered.join(", ")
                    )));
                }
                git(cfg, main, &["merge", "--ff-only", "--quiet", &tip], d)?;
                let commit = git(cfg, main, &["rev-parse", "HEAD"], d)?;
                Ok(json!({"trunk": r.trunk, "commit": commit.trim()}))
}

fn op_delete_branch(cfg: &Config, r: &RepoConfig, main: &Path, args: &Value, d: Option<Instant>) -> Result<Value, Fail> {
                let branch = arg(args, "branch")?;
                if branch == r.trunk {
                    return Err(Fail::Invalid(format!("refusing to delete the trunk ({branch})")));
                }
                if list_worktrees(cfg, r, d)?.iter().any(|w| w.branch.as_deref() == Some(branch)) {
                    return Err(Fail::Invalid(format!("`{branch}` is checked out in a worktree")));
                }
                if git_test(cfg, main, &["merge-base", "--is-ancestor", branch, &r.trunk], d)? {
                    git(cfg, main, &["branch", "--delete", branch], d)?;
                    return Ok(json!({"deleted": branch}));
                }
                let remote_trunk = format!("refs/remotes/{}/{}", r.remote, r.trunk);
                let refname = format!("refs/heads/{branch}");
                let oid = branch_tip(cfg, main, branch, d)?;
                let remote_trunk_exists = git_test(cfg, main, &["show-ref", "--verify", "--quiet", &remote_trunk], d)?;
                if remote_trunk_exists
                    && git_test(cfg, main, &["merge-base", "--is-ancestor", &oid, &remote_trunk], d)?
                {
                    git(cfg, main, &["update-ref", "-d", &refname, &oid], d)?;
                    return Ok(json!({"deleted": branch}));
                }
                Err(Fail::Invalid(format!("`{branch}` is not fully merged into {}", r.trunk)))
}

fn op_delete_remote_branch(
    cfg: &Config,
    r: &RepoConfig,
    main: &Path,
    args: &Value,
    auth: &Authority<'_>,
    d: Option<Instant>,
) -> Result<Value, Fail> {
                let branch = arg(args, "branch")?;
                if branch == r.trunk {
                    return Err(Fail::Invalid(format!("refusing to delete the remote trunk ({branch})")));
                }
                let refname = format!("refs/heads/{branch}");
                let tip = remote_branch_tip(cfg, r, main, branch, d);
                let remote_sha = if let Some(want) = auth.expected_digest {
                    let current = reagent::verify_binding(
                        want,
                        tip,
                        Clone::clone,
                        format!("remote branch `{branch}` changed after its petition was filed"),
                    )?;
                    match current {
                        Some(sha) => sha,
                        None => {
                            return Err(Fail::Failed(format!(
                                "remote branch `{branch}` disappeared after its petition was filed"
                            )));
                        }
                    }
                } else {
                    match tip? {
                        Some(sha) => sha,
                        None => return Ok(json!({"deleted": branch, "remote": r.remote, "existed": false})),
                    }
                };
                let remote_trunk = format!("refs/remotes/{}/{}", r.remote, r.trunk);
                let remote_trunk_exists = git_test(cfg, main, &["show-ref", "--verify", "--quiet", &remote_trunk], d)?;
                let known_commit = git_test(
                    cfg,
                    main,
                    &["rev-parse", "--verify", "--quiet", &format!("{remote_sha}^{{commit}}")],
                    d,
                )?;
                if !remote_trunk_exists
                    || !known_commit
                    || !git_test(cfg, main, &["merge-base", "--is-ancestor", &remote_sha, &remote_trunk], d)?
                {
                    return Err(Fail::Invalid(format!(
                        "remote `{branch}` is not fully merged into {}/{}",
                        r.remote, r.trunk
                    )));
                }
                let lease = format!("--force-with-lease={refname}:{remote_sha}");
                git(
                    cfg,
                    main,
                    &["push", "--quiet", "--no-follow-tags", "--recurse-submodules=no", &lease, &r.remote, "--delete", &refname],
                    d,
                )?;
                Ok(json!({"deleted": branch, "remote": r.remote, "existed": true}))
}

fn op_remove_worktree(cfg: &Config, r: &RepoConfig, main: &Path, args: &Value, d: Option<Instant>) -> Result<Value, Fail> {
                let want = arg(args, "path")?;
                let canon = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
                let target = canon(Path::new(want));
                let w = list_worktrees(cfg, r, d)?
                    .into_iter()
                    .find(|w| canon(&w.path) == target)
                    .ok_or_else(|| Fail::Denied(format!("`{want}` is not a worktree of this repository")))?;
                if w.main {
                    return Err(Fail::Invalid("refusing to remove the main checkout".into()));
                }
                if w.locked {
                    return Err(Fail::Invalid(format!("{} is locked", w.path.display())));
                }
                if w.prunable {
                    return Err(Fail::Invalid(format!("{} is already gone; run git worktree prune", w.path.display())));
                }
                let (_, changed) = checkout_state(cfg, &w.path, d)?;
                if !changed.is_empty() {
                    return Err(Fail::Invalid(format!("{} has uncommitted changes: {}", w.path.display(), changed.join(", "))));
                }
                let keep = precious(cfg, r, &w.path, d)?;
                if !keep.is_empty() {
                    return Err(Fail::Invalid(format!(
                        "{} has ignored files that removal would delete: {} (list build output under the repo's `disposable:` to allow it)",
                        w.path.display(),
                        keep.join(", ")
                    )));
                }
                let path = w.path.to_string_lossy().into_owned();
                git(cfg, main, &["worktree", "remove", &path], d)?;
                Ok(json!({"removed": path}))
}

fn op_worktree_add(cfg: &Config, r: &RepoConfig, main: &Path, args: &Value, d: Option<Instant>) -> Result<Value, Fail> {
                let branch = arg(args, "branch")?;
                let (on, _) = checkout_state(cfg, main, d)?;
                if on.as_deref() != Some(r.trunk.as_str()) {
                    return Err(Fail::Invalid(format!("the main checkout is not on {}", r.trunk)));
                }
                if git_test(cfg, main, &["show-ref", "--verify", "--quiet", &format!("refs/heads/{branch}")], d)? {
                    return Err(Fail::Invalid(format!("branch `{branch}` already exists")));
                }
                let path = if let Some(ref root) = r.worktree_root {
                    let rp = Path::new(root);
                    if root.contains('\0') || !rp.is_absolute() || !rp.is_dir() {
                        return Err(Fail::Invalid(format!(
                            "worktree_root `{root}` must be an existing absolute directory"
                        )));
                    }
                    rp.join(branch.replace('/', "-"))
                } else {
                    let dir = main.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    main.parent().unwrap_or(main).join(format!("{dir}-{}", branch.replace('/', "-")))
                };
                if path.exists() {
                    return Err(Fail::Invalid(format!("{} already exists", path.display())));
                }
                // Fetch the trunk by name, so a trunk the remote no longer has
                // is an error rather than a stale tracking ref that looks fine.
                let refspec = format!("+refs/heads/{0}:refs/remotes/{1}/{0}", r.trunk, r.remote);
                if let Err(e) = git(cfg, main, &["fetch", "--quiet", &r.remote, &refspec], d) {
                    if e.message().contains("couldn't find remote ref") {
                        return Err(Fail::Invalid(format!(
                            "{} has no branch `{}`, so the trunk cannot be checked as up to date; push it there first",
                            r.remote, r.trunk
                        )));
                    }
                    return Err(e);
                }
                let range = format!("{}..{}/{}", r.trunk, r.remote, r.trunk);
                let behind = git(cfg, main, &["rev-list", "--count", &range], d)?;
                if behind.trim() != "0" {
                    return Err(Fail::Invalid(format!(
                        "{} is behind {}/{} by {} commit(s); bring it up to date first",
                        r.trunk,
                        r.remote,
                        r.trunk,
                        behind.trim()
                    )));
                }
                let target = path.to_string_lossy().into_owned();
                git(cfg, main, &["worktree", "add", "--quiet", "-b", branch, &target, &r.trunk], d)?;
                let commit = git(cfg, &path, &["rev-parse", "HEAD"], d)?;
                Ok(json!({"path": path, "branch": branch, "commit": commit.trim()}))
}

fn op_commit(cfg: &Config, r: &RepoConfig, args: &Value, auth: &Authority, d: Option<Instant>) -> Result<Value, Fail> {
                let repo_name = arg(args, "repo")?;
                let branch = arg(args, "branch")?;
                let checked_tree = take_checked_commit_tree(repo_name, branch);
                let message = arg(args, "message")?;
                if message.trim().is_empty() {
                    return Err(Fail::Invalid("a commit needs a message".into()));
                }
                if message.chars().any(|c| c.is_control() && c != '\n' && c != '\t') {
                    return Err(Fail::Invalid("the commit message contains control characters".into()));
                }
                let worktree = commit_worktree(cfg, r, branch, d);
                let (w, staged) = match auth.expected_digest {
                    Some(expected) => {
                        let target = worktree.and_then(|w| {
                            staged_commit(cfg, &w.path, branch, d).map(|staged| (w, staged))
                        });
                        let (w, staged) = reagent::verify_binding(expected, target,
                            |(_, staged)| Some(staged.digest()),
                            format!("branch {branch} HEAD or staged tree changed after the petition was filed"),
                        )?;
                        (w, Some(staged))
                    }
                    None => (worktree?, None),
                };
                // An unfinished merge, cherry-pick, revert or rebase would be
                // committed with its conflicts marked resolved.
                for marker in ["MERGE_HEAD", "CHERRY_PICK_HEAD", "REVERT_HEAD", "rebase-merge", "rebase-apply"] {
                    let at = git(cfg, &w.path, &["rev-parse", "--git-path", marker], d)?;
                    if w.path.join(at.trim()).exists() {
                        return Err(Fail::Invalid(format!("{} has an unfinished merge, rebase, cherry-pick or revert ({marker}); finish it first", w.path.display())));
                    }
                }
                if let Some(staged) = staged {
                    return apply_staged_commit(cfg, &w.path, branch, staged, message, d);
                }
                // NH1: if the index already has staged changes, commit ONLY
                // that staged tree (the exact tree checked by `write_changed_paths`)
                // with no `git add --all`.
                match staged_commit(cfg, &w.path, branch, d) {
                    Ok(staged) => {
                        if let Some(ref want_tree) = checked_tree {
                            if staged.tree != *want_tree {
                                return Err(Fail::Stale {
                                    current: Some(staged.tree),
                                    message: format!(
                                        "staged tree for branch {branch} changed between cloister check ({want_tree}) and commit"
                                    ),
                                });
                            }
                        }
                        return apply_staged_commit(cfg, &w.path, branch, staged, message, d);
                    }
                    Err(Fail::Invalid(ref msg)) if msg.starts_with("no staged changes to review") => {}
                    Err(e) => return Err(e),
                }
                // Clean index: stage working-tree changes, then commit that exact tree.
                let entries = status_entries(cfg, &w.path, d)?;
                if let Some(c) = entries.iter().find(|e| ["UU", "AA", "DD", "AU", "UA", "DU", "UD"].contains(&e.code.as_str())) {
                    return Err(Fail::Invalid(format!("{} has unresolved conflicts: {}", w.path.display(), c.path)));
                }
                let changed: Vec<String> = entries.iter().map(|e| e.path.clone()).collect();
                if changed.is_empty() {
                    return Err(Fail::Invalid(format!("nothing to commit in {}", w.path.display())));
                }
                let risky: Vec<String> = entries
                    .iter()
                    .filter(|e| {
                        let deleted = e.code.contains('D');
                        let too_big = match std::fs::symlink_metadata(w.path.join(&e.path)) {
                            Ok(m) => m.is_file() && m.len() > MAX_COMMIT_FILE,
                            Err(_) => !deleted,
                        };
                        looks_secret(&e.path) || e.from.as_deref().is_some_and(looks_secret) || too_big
                    })
                    .map(|e| e.path.clone())
                    .collect();
                if !risky.is_empty() {
                    return Err(Fail::Invalid(format!(
                        "refusing to commit files that look like secrets or are over {} MiB: {}",
                        MAX_COMMIT_FILE / (1024 * 1024),
                        risky.join(", ")
                    )));
                }
                git(cfg, &w.path, &["add", "--all", "--", "."], d)?;
                let staged = staged_commit(cfg, &w.path, branch, d).map_err(|e| {
                    Fail::Failed(format!("the changes are staged in {} but nothing was committed: {}", w.path.display(), e.message()))
                })?;
                if let Some(ref want_tree) = checked_tree {
                    if staged.tree != *want_tree {
                        return Err(Fail::Stale {
                            current: Some(staged.tree),
                            message: format!(
                                "staged tree for branch {branch} changed between cloister check ({want_tree}) and commit"
                            ),
                        });
                    }
                }
                apply_staged_commit(cfg, &w.path, branch, staged, message, d).map_err(|e| match e {
                    Fail::Invalid(msg) if msg.contains("cannot run the configured") => Fail::Invalid(msg),
                    other => Fail::Failed(format!("the changes are staged in {} but nothing was committed: {}", w.path.display(), other.message())),
                })
}

fn op_diff(cfg: &Config, r: &RepoConfig, main: &Path, args: &Value, d: Option<Instant>) -> Result<Value, Fail> {
                const MAX_DIFF_BYTES: usize = 256 * 1024;
                let branch = arg(args, "branch")?;
                let base_ref = args
                    .get("base")
                    .and_then(Value::as_str)
                    .unwrap_or(&r.trunk);
                valid_ref_name(base_ref)?;
                let base_spec = format!("{base_ref}^{{commit}}");
                let head_spec = format!("{branch}^{{commit}}");
                let base_sha = git(cfg, main, &["rev-parse", "--verify", "--quiet", &base_spec], d)?
                    .trim()
                    .to_string();
                let head_sha = git(cfg, main, &["rev-parse", "--verify", "--quiet", &head_spec], d)?
                    .trim()
                    .to_string();
                let range = format!("{base_sha}...{head_sha}");
                let files_out = git(cfg, main, &["diff", "--name-only", &range], d)?;
                let mut files: Vec<String> = files_out
                    .lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
                    .map(String::from)
                    .collect();
                files.sort();
                let (code, out, err) = run_git_proc(
                    cfg,
                    &["diff", "--no-color", "--no-ext-diff", "--no-textconv", &range],
                    main,
                    d,
                    proc::OutputPolicy::KeepTail(MAX_DIFF_BYTES + 1),
                    None,
                    None,
                )?;
                if code != 0 {
                    return Err(Fail::Failed(format!(
                        "git diff failed (exit {code}): {}",
                        crate::util::tail_lines(&err, 10)
                    )));
                }
                if out.len() > MAX_DIFF_BYTES {
                    return Err(Fail::Failed(format!(
                        "diff between `{base_ref}` and `{branch}` exceeds {} KiB cap",
                        MAX_DIFF_BYTES / 1024
                    )));
                }
                Ok(json!({
                    "base_sha": base_sha,
                    "head_sha": head_sha,
                    "patch": out,
                    "files": files,
                }))
}

fn op_apply_patch(cfg: &Config, r: &RepoConfig, args: &Value, d: Option<Instant>) -> Result<Value, Fail> {
                let branch = arg(args, "branch")?;
                let w = commit_worktree(cfg, r, branch, d)?;
                let patch = args["patch"]
                    .as_str()
                    .ok_or_else(|| Fail::Invalid("`patch` must be a string".into()))?;
                let insp = crate::stdlib::inspect_patch(patch);
                if !insp.safe {
                    return Err(Fail::Denied(
                        insp.reason.unwrap_or_else(|| "unsafe patch rejected".into()),
                    ));
                }
                if patch.trim().is_empty() {
                    return Ok(json!({
                        "applied": false,
                        "already_applied": false,
                        "files": [],
                        "reason": "empty patch",
                    }));
                }
                let patch_bytes = patch.as_bytes();
                let git_files = git_patch_paths(cfg, &w.path, patch_bytes, d)?;
                refuse_patch_symlinks_or_gitlinks(cfg, &w.path, &git_files, d)?;
                if git_files != insp.files {
                    return Err(Fail::Denied(format!(
                        "patch target mismatch: git apply parsed {git_files:?} but inspect_patch parsed {:?}",
                        insp.files
                    )));
                }
                let (check_code, check_out, check_err) = run_git_proc(
                    cfg,
                    &["apply", "--check", "--index"],
                    &w.path,
                    d,
                    proc::OutputPolicy::KeepTail(65_536),
                    Some(patch_bytes),
                    None,
                )?;
                if check_code == 0 {
                    let (apply_code, apply_out, apply_err) = run_git_proc(
                        cfg,
                        &["apply", "--index"],
                        &w.path,
                        d,
                        proc::OutputPolicy::KeepTail(65_536),
                        Some(patch_bytes),
                        None,
                    )?;
                    if apply_code == 0 {
                        Ok(json!({
                            "applied": true,
                            "already_applied": false,
                            "files": git_files,
                            "reason": Value::Null,
                        }))
                    } else {
                        Ok(json!({
                            "applied": false,
                            "already_applied": false,
                            "files": [],
                            "reason": crate::util::tail_lines(&format!("{apply_out}{apply_err}"), 20),
                        }))
                    }
                } else {
                    let (rev_code, _, _) = run_git_proc(
                        cfg,
                        &["apply", "--reverse", "--check", "--index"],
                        &w.path,
                        d,
                        proc::OutputPolicy::KeepTail(65_536),
                        Some(patch_bytes),
                        None,
                    )?;
                    if rev_code == 0 {
                        Ok(json!({
                            "applied": true,
                            "already_applied": true,
                            "files": git_files,
                            "reason": Value::Null,
                        }))
                    } else {
                        Ok(json!({
                            "applied": false,
                            "already_applied": false,
                            "files": [],
                            "reason": crate::util::tail_lines(&format!("{check_out}{check_err}"), 20),
                        }))
                    }
                }
}

/// Ask `git apply` itself (with `--index`, matching the real apply invocation)
/// which paths and modes the patch touches, failing closed if git rejects the
/// patch structure or emits anything that does not parse cleanly.
///
/// `git apply --numstat -z` reports `new_name` (or `old_name` for deletions),
/// while `git apply --numstat -z --reverse` swaps `old_name` and `new_name`
/// before printing, giving exact NUL-delimited unquoted paths for both sides of
/// every rename and copy; `git apply --summary` cross-checks summary lines and
/// canonicalized octal modes.
fn git_patch_paths(
    cfg: &Config,
    worktree: &Path,
    patch: &[u8],
    d: Option<Instant>,
) -> Result<Vec<String>, Fail> {
    let run_git_query = |args: &[&str]| -> Result<String, Fail> {
        let (code, out, err) =
            run_git_proc(cfg, args, worktree, d, proc::OutputPolicy::Unbounded, Some(patch), None)?;
        if code != 0 {
            let msg = match proc::last_error_line(&err) {
                "" => "invalid patch",
                s => s,
            };
            return Err(Fail::Denied(format!(
                "git apply rejected patch before applying: {msg}"
            )));
        }
        Ok(out)
    };

    let fwd_out = run_git_query(&[
        "-c",
        "core.quotepath=false",
        "apply",
        "--numstat",
        "-z",
        "--index",
        "-",
    ])?;
    let rev_out = run_git_query(&[
        "-c",
        "core.quotepath=false",
        "apply",
        "--numstat",
        "-z",
        "--reverse",
        "--index",
        "-",
    ])?;
    let sum_out = run_git_query(&[
        "-c",
        "core.quotepath=false",
        "apply",
        "--summary",
        "--index",
        "-",
    ])?;

    let mut paths = parse_git_apply_numstat_z(&fwd_out)?;
    for p in parse_git_apply_numstat_z(&rev_out)? {
        paths.insert(p);
    }
    validate_git_apply_summary(&sum_out)?;
    if paths.is_empty() {
        return Err(Fail::Denied(
            "git apply --numstat reported no target paths".into(),
        ));
    }
    Ok(paths.into_iter().collect())
}

fn parse_git_apply_numstat_z(out: &str) -> Result<std::collections::BTreeSet<String>, Fail> {
    if out.is_empty() || !out.ends_with('\0') {
        return Err(Fail::Denied(
            "cannot parse `git apply --numstat -z` output".into(),
        ));
    }
    let parts: Vec<&str> = out[..out.len() - 1].split('\0').collect();
    if parts.is_empty() {
        return Err(Fail::Denied(
            "`git apply --numstat -z` produced no records".into(),
        ));
    }
    let is_count = |s: &str| s == "-" || (!s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()));
    let mut paths = std::collections::BTreeSet::new();
    let mut i = 0;
    while i < parts.len() {
        let rec = parts[i];
        let Some((added, rest)) = rec.split_once('\t') else {
            return Err(Fail::Denied(
                "malformed record in `git apply --numstat -z` output".into(),
            ));
        };
        let Some((deleted, path)) = rest.split_once('\t') else {
            return Err(Fail::Denied(
                "malformed record in `git apply --numstat -z` output".into(),
            ));
        };
        if !is_count(added) || !is_count(deleted) {
            return Err(Fail::Denied(
                "invalid line counts in `git apply --numstat -z` output".into(),
            ));
        }
        if path.is_empty() {
            // Two-path `-z` rename/copy record (`<added>\t<deleted>\t\0<old>\0<new>\0`).
            let (Some(&old_p), Some(&new_p)) = (parts.get(i + 1), parts.get(i + 2)) else {
                return Err(Fail::Denied(
                    "truncated rename record in `git apply --numstat -z` output".into(),
                ));
            };
            if old_p.is_empty() || new_p.is_empty() {
                return Err(Fail::Denied(
                    "empty path in `git apply --numstat -z` rename record".into(),
                ));
            }
            paths.insert(old_p.to_string());
            paths.insert(new_p.to_string());
            i += 3;
        } else {
            paths.insert(path.to_string());
            i += 1;
        }
    }
    Ok(paths)
}

fn validate_git_apply_summary(out: &str) -> Result<(), Fail> {
    let check_regular_mode = |m: &str| -> Result<(), Fail> {
        if m.is_empty() || !m.bytes().all(|b| matches!(b, b'0'..=b'7')) {
            return Err(Fail::Denied(format!(
                "invalid mode `{m}` in `git apply --summary` output"
            )));
        }
        let Ok(mode) = u32::from_str_radix(m, 8) else {
            return Err(Fail::Denied(format!(
                "invalid mode `{m}` in `git apply --summary` output"
            )));
        };
        if (mode & 0o170000) != 0o100000 {
            return Err(Fail::Denied(format!(
                "patch refuses non-regular file mode {m}"
            )));
        }
        Ok(())
    };

    for line in out.lines().filter(|l| !l.is_empty()) {
        if let Some(rest) = line
            .strip_prefix(" create mode ")
            .or_else(|| line.strip_prefix(" delete mode "))
        {
            let Some((mode, path)) = rest.split_once(' ') else {
                return Err(Fail::Denied(
                    "malformed create/delete line in `git apply --summary` output".into(),
                ));
            };
            if path.is_empty() {
                return Err(Fail::Denied(
                    "empty path in `git apply --summary` output".into(),
                ));
            }
            check_regular_mode(mode)?;
        } else if let Some(rest) = line.strip_prefix(" mode change ") {
            let modes_part = rest.split(' ').take(3).collect::<Vec<_>>();
            if modes_part.len() != 3 || modes_part[1] != "=>" {
                return Err(Fail::Denied(
                    "malformed mode change line in `git apply --summary` output".into(),
                ));
            }
            check_regular_mode(modes_part[0])?;
            check_regular_mode(modes_part[2])?;
        } else if line.starts_with(" rename ")
            || line.starts_with(" copy ")
            || line.starts_with(" rewrite ")
        {
            if !line.ends_with("%)") {
                return Err(Fail::Denied(
                    "malformed rename/copy/rewrite line in `git apply --summary` output".into(),
                ));
            }
        } else {
            return Err(Fail::Denied(
                "unrecognized line in `git apply --summary` output".into(),
            ));
        }
    }
    Ok(())
}

/// Refuse `apply_patch` when any path touched by the patch (including rename/copy
/// sources and destinations, or any ancestor directory along a touched path) is a
/// symlink (`0o120000`), gitlink (`0o160000`), or other non-regular entry in the git
/// index (`git ls-files -s -z`) or on disk (`symlink_metadata`). Fails closed.
fn refuse_patch_symlinks_or_gitlinks(
    cfg: &Config,
    worktree: &Path,
    touched: &[String],
    d: Option<Instant>,
) -> Result<(), Fail> {
    if touched.is_empty() {
        return Ok(());
    }
    let mut exact_or_ancestors = std::collections::BTreeSet::new();
    for rel in touched {
        if rel.is_empty()
            || rel.starts_with('/')
            || rel.starts_with('\\')
            || rel.contains('\0')
            || rel.contains('\r')
            || rel.contains('\n')
            || (rel.as_bytes().get(1) == Some(&b':') && rel.as_bytes()[0].is_ascii_alphabetic())
        {
            return Err(Fail::Denied(format!("patch refuses unsafe path `{rel}`")));
        }
        let mut prefix = String::new();
        for seg in rel.split(['/', '\\']) {
            if seg.is_empty() || seg == "." || seg == ".." || seg.eq_ignore_ascii_case(".git") {
                return Err(Fail::Denied(format!("patch refuses unsafe path `{rel}`")));
            }
            if !prefix.is_empty() {
                prefix.push('/');
            }
            prefix.push_str(seg);
            exact_or_ancestors.insert(prefix.clone());
        }
    }

    // 1. Check the git index (`git ls-files -s -z`), failing closed on command or parse errors.
    let ls_out = match git(cfg, worktree, &["ls-files", "-s", "-z"], d) {
        Ok(out) => out,
        Err(e @ (Fail::Cancelled | Fail::Exhausted(_))) => return Err(e),
        Err(e) => {
            return Err(Fail::Denied(format!(
                "cannot inspect git index before apply_patch: {}",
                e.message()
            )));
        }
    };
    for rec in ls_out.split('\0').filter(|s| !s.is_empty()) {
        let Some((meta, entry_path)) = rec.split_once('\t') else {
            return Err(Fail::Denied(
                "cannot parse `git ls-files -s` output before apply_patch".into(),
            ));
        };
        let Some(mode_str) = meta.split_ascii_whitespace().next() else {
            return Err(Fail::Denied(
                "missing file mode in `git ls-files -s` output".into(),
            ));
        };
        let Ok(mode) = u32::from_str_radix(mode_str, 8) else {
            return Err(Fail::Denied(format!(
                "invalid file mode `{mode_str}` in `git ls-files -s` output"
            )));
        };
        let file_type = mode & 0o170000;
        if file_type == 0o100000 {
            continue;
        }
        let overlaps = exact_or_ancestors.contains(entry_path)
            || touched
                .iter()
                .any(|t| entry_path.starts_with(&format!("{t}/")));
        if overlaps {
            return match file_type {
                0o120000 => Err(Fail::Denied(format!(
                    "patch refuses to touch tracked symlink `{entry_path}`"
                ))),
                0o160000 => Err(Fail::Denied(format!(
                    "patch refuses to touch tracked gitlink `{entry_path}`"
                ))),
                _ => Err(Fail::Denied(format!(
                    "patch refuses to touch non-regular index entry `{entry_path}` (mode {mode_str})"
                ))),
            };
        }
    }

    // 2. Check every component along each touched path on disk via `symlink_metadata`,
    //    failing closed on symlinks, gitlink checkouts, non-regular files, or unexpected I/O errors.
    for rel in touched {
        let mut cur = worktree.to_path_buf();
        let mut cur_rel = String::new();
        for seg in rel.split('/') {
            if !cur_rel.is_empty() {
                cur_rel.push('/');
            }
            cur_rel.push_str(seg);
            cur.push(seg);
            match std::fs::symlink_metadata(&cur) {
                Ok(meta) => {
                    let ft = meta.file_type();
                    if ft.is_symlink() {
                        return Err(Fail::Denied(format!(
                            "patch refuses to touch symlink on disk `{cur_rel}`"
                        )));
                    }
                    if ft.is_dir() {
                        match std::fs::symlink_metadata(cur.join(".git")) {
                            Ok(_) => {
                                return Err(Fail::Denied(format!(
                                    "patch refuses to touch gitlink checkout on disk `{cur_rel}`"
                                )));
                            }
                            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                            Err(e) => {
                                return Err(Fail::Denied(format!(
                                    "cannot inspect `{cur_rel}/.git` before apply_patch: {e}"
                                )));
                            }
                        }
                    } else if !ft.is_file() {
                        return Err(Fail::Denied(format!(
                            "patch refuses to touch non-regular file on disk `{cur_rel}`"
                        )));
                    }
                }
                Err(e)
                    if e.kind() == std::io::ErrorKind::NotFound
                        || e.raw_os_error() == Some(libc::ENOTDIR) =>
                {
                    break;
                }
                Err(e) => {
                    return Err(Fail::Denied(format!(
                        "cannot inspect `{cur_rel}` on disk before apply_patch: {e}"
                    )));
                }
            }
        }
    }

    Ok(())
}

const MAX_HASH_FILE_BYTES: usize = 16 * 1024 * 1024;

fn hash_one_rel_path(root: &Path, rel: &str, auth: &Authority) -> Result<String, Fail> {
    use std::os::unix::fs::OpenOptionsExt;

    let parts = crate::file_reagent::segments(rel)?;
    if parts.is_empty() {
        return Err(Fail::Invalid("hash_paths requires non-empty relative paths".into()));
    }
    if parts.iter().any(|p| p.eq_ignore_ascii_case(".git")) {
        return Err(Fail::Denied(format!("hash_paths refuses `.git` path `{rel}`")));
    }
    let mut dir = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY)
        .open(root)
        .map_err(|e| Fail::Failed(format!("cannot open worktree {}: {e}", root.display())))?;
    let (&leaf, parents) = parts.split_last().expect("non-empty parts");
    for part in parents {
        let Some(next) = crate::file_reagent::open_at_optional(&dir, part, true)? else {
            return Ok("missing".to_string());
        };
        dir = next;
    }
    let Some(mut file) = crate::file_reagent::open_at_optional(&dir, leaf, false)? else {
        return Ok("missing".to_string());
    };
    let data = crate::file_reagent::read_bounded_bytes(&mut file, MAX_HASH_FILE_BYTES, Some(auth))?;
    Ok(crate::util::sha256_hex(&data))
}

fn hash_checkout_paths(root: &Path, paths: &[Value], auth: &Authority) -> Result<Value, Fail> {
    let mut hashes = serde_json::Map::new();
    let mut sorted = std::collections::BTreeMap::new();
    for item in paths {
        let rel = item
            .as_str()
            .ok_or_else(|| Fail::Invalid("each entry in `paths` must be a string".into()))?;
        let digest = hash_one_rel_path(root, rel, auth)?;
        sorted.insert(rel.to_string(), digest);
    }
    for (k, v) in &sorted {
        hashes.insert(k.clone(), Value::String(v.clone()));
    }
    let hashes_val = Value::Object(hashes);
    let digest = crate::util::sha256_hex(crate::util::canonical_json(&hashes_val).as_bytes());
    Ok(json!({
        "hashes": hashes_val,
        "digest": digest,
    }))
}

#[cfg(test)]
#[path = "git_reagent_tests.rs"]
mod tests;
