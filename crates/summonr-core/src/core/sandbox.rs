//! Disposable copies for drilling write paths. A sandbox clones the owner's
//! configured repositories and copies the file roots a ritual requires into
//! a temporary directory, and rewrites paths from the real locations to the
//! copies. The drill then runs in a throwaway core that knows only the
//! copies, so a write the ritual makes can only land in the sandbox; the
//! directory is deleted when the sandbox is dropped.
use super::*;
use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::process::Command;

pub(crate) struct Sandbox {
    pub dir: PathBuf,
    /// Real path prefix -> its copy, longest first.
    map: Vec<(PathBuf, PathBuf)>,
    pub repos: Vec<String>,
    pub roots: Vec<String>,
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        if fs::remove_dir_all(&self.dir).is_err() {
            // Archive copies can preserve read-only directories. Make any
            // remaining directories removable without following copied links.
            let mut pending = vec![self.dir.clone()];
            while let Some(path) = pending.pop() {
                let Ok(meta) = fs::symlink_metadata(&path) else {
                    continue;
                };
                if !meta.is_dir() {
                    continue;
                }
                let _ = fs::set_permissions(
                    &path,
                    fs::Permissions::from_mode(meta.permissions().mode() | 0o700),
                );
                if let Ok(entries) = fs::read_dir(&path) {
                    pending.extend(entries.filter_map(Result::ok).map(|entry| entry.path()));
                }
            }
            let _ = fs::remove_dir_all(&self.dir);
        }
    }
}

fn git(cfg: &Config, cwd: &Path, args: &[&str], deadline: Option<std::time::Instant>) -> Result<String, RpcErr> {
    let bin = cfg.git.as_deref().unwrap_or("git");
    let deadline = Some(deadline.unwrap_or_else(|| std::time::Instant::now() + std::time::Duration::from_secs(30)));
    let mut full: Vec<&str> = vec![
        "--no-pager",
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
        "protocol.allow=never",
        "-c",
        "protocol.file.allow=always",
    ];
    full.extend_from_slice(args);
    let extra = [
        ("LC_ALL", std::ffi::OsStr::new("C")),
        ("GIT_CONFIG_NOSYSTEM", std::ffi::OsStr::new("1")),
        ("GIT_CONFIG_GLOBAL", std::ffi::OsStr::new("/dev/null")),
        ("XDG_CONFIG_HOME", std::ffi::OsStr::new("/dev/null")),
        ("GIT_EDITOR", std::ffi::OsStr::new("true")),
        ("GIT_PAGER", std::ffi::OsStr::new("cat")),
    ];
    let (code, stdout, stderr) = crate::reagents::proc::run_process(&crate::reagents::proc::ProcSpec {
        prog: bin,
        args: &full,
        cwd: Some(cwd),
        deadline,
        env: crate::reagents::proc::EnvPolicy::Base,
        extra_env: &extra,
        no_prompts: true,
        stdin: None,
        output: crate::reagents::proc::OutputPolicy::Unbounded,
        detach_session: false,
        cfg: Some(cfg),
    })
    .map(crate::reagents::proc::ProcOutput::into_strings)
    .map_err(|e| RpcErr::invalid(format!("sandbox: cannot run git: {}", e.message())))?;
    if code != 0 {
        return Err(RpcErr::invalid(format!(
            "sandbox: git {} failed: {}",
            args.join(" "),
            stderr.trim()
        )));
    }
    Ok(stdout.trim().to_string())
}

fn fs_error(error: std::io::Error) -> RpcErr {
    RpcErr::invalid(format!("sandbox: {error}"))
}

fn absolute_path(path: &str) -> Result<PathBuf, RpcErr> {
    crate::file_reagent::validate_root(path)
        .map_err(|error| RpcErr::invalid(format!("sandbox: {path:?}: {error}")))?;
    Ok(Path::new(path).components().collect())
}

fn refuse_symlink(path: &Path) -> RpcErr {
    RpcErr::invalid(format!("sandbox: symlink at {}", path.display()))
}

/// Check each existing component. A missing suffix can be created later
/// by the drill, for example when the root is a planned Git worktree.
fn existing_directory(path: &Path) -> Result<bool, RpcErr> {
    let mut prefix = PathBuf::new();
    for component in path.components() {
        prefix.push(component);
        match fs::symlink_metadata(&prefix) {
            Ok(meta) if meta.file_type().is_symlink() => return Err(refuse_symlink(&prefix)),
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => {
                return Err(RpcErr::invalid(format!(
                    "sandbox: {} is not a directory",
                    prefix.display()
                )))
            }
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(fs_error(e)),
        }
    }
    Ok(true)
}

fn path_utf8(path: &Path) -> Result<&str, RpcErr> {
    path.to_str().ok_or_else(|| {
        RpcErr::invalid(format!(
            "sandbox: path {} must be UTF-8",
            path.display()
        ))
    })
}

fn check_copied_tree(root: &Path) -> Result<(), RpcErr> {
    if !existing_directory(root)? {
        return Err(RpcErr::invalid(format!(
            "sandbox: missing copy at {}",
            root.display()
        )));
    }
    let mut dirs = vec![root.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(dir).map_err(fs_error)? {
            let entry = entry.map_err(fs_error)?;
            let kind = entry.file_type().map_err(fs_error)?;
            if kind.is_symlink() {
                return Err(refuse_symlink(&entry.path()));
            }
            if kind.is_dir() {
                dirs.push(entry.path());
            } else if !kind.is_file() {
                return Err(RpcErr::invalid(format!(
                    "sandbox: unsupported special file at {}",
                    entry.path().display()
                )));
            }
        }
    }
    Ok(())
}

impl Sandbox {
    /// `s` with a real path prefix replaced by its copy. Only a whole path
    /// or a path under it is rewritten (`/a/b` and `/a/b/c`, not `/a/bc`).
    pub fn rewrite_str(&self, s: &str) -> String {
        absolute_path(s)
            .ok()
            .and_then(|path| self.rewrite_path(&path))
            .and_then(|path| path.into_os_string().into_string().ok())
            .unwrap_or_else(|| s.to_string())
    }

    fn rewrite_path(&self, path: &Path) -> Option<PathBuf> {
        self.map.iter().find_map(|(real, copy)| {
            let rest = path.strip_prefix(real).ok()?;
            Some(if rest.as_os_str().is_empty() {
                copy.clone()
            } else {
                copy.join(rest)
            })
        })
    }

    pub fn rewrite(&self, v: &Value) -> Value {
        match v {
            Value::String(s) => Value::String(self.rewrite_str(s)),
            Value::Array(a) => Value::Array(a.iter().map(|x| self.rewrite(x)).collect()),
            Value::Object(m) => Value::Object(
                m.iter()
                    .map(|(k, x)| (k.clone(), self.rewrite(x)))
                    .collect(),
            ),
            other => other.clone(),
        }
    }

    fn add_map(&mut self, real: PathBuf, copy: PathBuf) {
        self.map.push((real, copy));
        self.map
            .sort_by_key(|(real, _)| std::cmp::Reverse(real.components().count()));
    }

    /// Clone `repos` (from `cfg`) and copy `roots` into a new temporary
    /// directory. The real repositories and roots are only read.
    #[cfg(test)]
    pub fn build(cfg: &Config, repos: &[String], roots: &[String]) -> Result<Sandbox, RpcErr> {
        Self::build_with_deadline(cfg, repos, roots, None)
    }

    /// Like [`Sandbox::build`], propagating the drill's run deadline (TL4).
    #[cfg(test)]
    pub fn build_with_deadline(
        cfg: &Config,
        repos: &[String],
        roots: &[String],
        deadline: Option<std::time::Instant>,
    ) -> Result<Sandbox, RpcErr> {
        Self::build_in(cfg, repos, roots, &std::env::temp_dir(), deadline)
    }

    /// L6 + TL4: Build a drill sandbox inside `<state_dir>/sandbox` (mode 0700),
    /// protected from ritual writes by R8H4, propagating the drill's run deadline.
    pub fn build_in_state_with_deadline(
        cfg: &Config,
        repos: &[String],
        roots: &[String],
        state_dir: &Path,
        deadline: Option<std::time::Instant>,
    ) -> Result<Sandbox, RpcErr> {
        let parent = state_dir.join("sandbox");
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&parent)
            .map_err(fs_error)?;
        Self::build_in(cfg, repos, roots, &parent, deadline)
    }

    fn build_in(
        cfg: &Config,
        repos: &[String],
        roots: &[String],
        temp: &Path,
        deadline: Option<std::time::Instant>,
    ) -> Result<Sandbox, RpcErr> {
        let temp = temp.canonicalize().map_err(fs_error)?;
        if temp.to_str().is_none() {
            return Err(RpcErr::invalid(
                "sandbox: temporary parent path must be UTF-8",
            ));
        }
        let dir = temp.join(new_id("summonr-sandbox"));
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&dir)
            .map_err(fs_error)?;
        let mut sb = Sandbox {
            dir,
            map: Vec::new(),
            repos: Vec::new(),
            roots: Vec::new(),
        };
        let dir = sb.dir.clone();
        fs::create_dir(dir.join("remotes")).map_err(fs_error)?;
        sb.repos = repos.to_vec();
        sb.roots = roots.to_vec();
        let mut repo_paths = Vec::new();
        let mut wt_roots = Vec::new();
        for name in repos {
            let r = cfg.repos.get(name).ok_or_else(|| {
                RpcErr::invalid(format!(
                    "sandbox: `{name}` is not a repository in config.yaml `repos:`"
                ))
            })?;
            let real = absolute_path(&r.path)?;
            if !existing_directory(&real)? {
                return Err(RpcErr::invalid(format!(
                    "sandbox: repository {} does not exist",
                    r.path
                )));
            }
            if let Some(wt) = r.worktree_root.as_deref() {
                wt_roots.push(absolute_path(wt)?);
            }
            repo_paths.push((real, r));
        }
        // A worktree is made beside its checkout. Map parent directories
        // shallowest first so a nested repo shares the outer repo's mapping.
        repo_paths.sort_by_key(|(real, _)| real.components().count());
        for (i, (real, r)) in repo_paths.into_iter().enumerate() {
            let (Some(parent), Some(leaf)) = (real.parent(), real.file_name()) else {
                return Err(RpcErr::invalid(format!(
                    "sandbox: repository path {} has no parent",
                    r.path
                )));
            };
            let temp_parent = match sb.rewrite_path(parent) {
                Some(mapped) => mapped,
                None => {
                    let mapped = dir.join(format!("p{i}"));
                    sb.add_map(parent.to_path_buf(), mapped.clone());
                    mapped
                }
            };
            fs::create_dir_all(&temp_parent).map_err(fs_error)?;
            // Committed history only: a bare copy stands in for the remote,
            // and the checkout is cloned from it, so pushes stay here too.
            let bare = dir.join("remotes").join(format!("{i}.git"));
            let bare_s = path_utf8(&bare)?;
            let real_s = path_utf8(&real)?;
            git(
                cfg,
                &dir,
                &[
                    "clone",
                    "--bare",
                    "--quiet",
                    "--no-local",
                    "--",
                    real_s,
                    bare_s,
                ],
                deadline,
            )?;
            // Strip the upstream remote pointing back at the real non-bare host
            // repo so the sandbox's bare mirror is self-contained.
            let _ = git(cfg, &bare, &["remote", "remove", "origin"], deadline);
            let main = temp_parent.join(leaf);
            let main_s = path_utf8(&main)?;
            git(
                cfg,
                &dir,
                &[
                    "clone", "--quiet", "--origin", &r.remote, "--branch", &r.trunk, "--", bare_s,
                    main_s,
                ],
                deadline,
            )?;
            check_copied_tree(&main)?;
            for key in ["user.name", "user.email"] {
                if let Ok(v) = git(cfg, &real, &["config", "--get", key], deadline) {
                    if !v.is_empty() {
                        git(cfg, &main, &["config", key, &v], deadline)?;
                    }
                }
            }
        }
        let mut file_roots = roots
            .iter()
            .map(|root| absolute_path(root))
            .collect::<Result<Vec<_>, _>>()?;
        // A copied parent already contains its child roots. Process it first
        // so overlapping declarations see the same files in the drill.
        file_roots.sort_by_key(|root| root.components().count());
        for (i, root) in file_roots.into_iter().enumerate() {
            let exists = existing_directory(&root)?;
            let copy = match sb.rewrite_path(&root) {
                Some(mapped) => mapped,
                None => {
                    let leaf = root
                        .file_name()
                        .unwrap_or_else(|| std::ffi::OsStr::new("root"));
                    let copy = dir.join(format!("r{i}")).join(leaf);
                    sb.add_map(root.clone(), copy.clone());
                    copy
                }
            };
            // A missing root can be a worktree that the drill will create.
            if exists && !existing_directory(&copy)? {
                if copy.starts_with(&root) {
                    return Err(RpcErr::invalid(format!(
                        "sandbox: copy is inside source root {}",
                        root.display()
                    )));
                }
                check_copied_tree(&root)?;
                if let Some(parent) = copy.parent() {
                    fs::create_dir_all(parent).map_err(fs_error)?;
                }
                let status = Command::new("cp")
                    .args(["-a", "--reflink=auto", "--no-target-directory", "--"])
                    .arg(&root)
                    .arg(&copy)
                    .status()
                    .map_err(fs_error)?;
                if !status.success() {
                    return Err(RpcErr::invalid(format!(
                        "sandbox: copying {} failed",
                        root.display()
                    )));
                }
                check_copied_tree(&copy)?;
            }
        }
        // Map any worktree_root after file_roots so a declared file root equal to
        // or containing a worktree_root keeps its copied contents instead of being
        // shadowed by an empty wt{i} directory.
        wt_roots.sort_by_key(|p| p.components().count());
        for (i, wt_real) in wt_roots.into_iter().enumerate() {
            let mapped = match sb.rewrite_path(&wt_real) {
                Some(mapped) => mapped,
                None => {
                    let mapped = dir.join(format!("wt{i}"));
                    sb.add_map(wt_real, mapped.clone());
                    mapped
                }
            };
            fs::create_dir_all(&mapped).map_err(fs_error)?;
        }
        Ok(sb)
    }

    /// The configuration the sandbox's core runs with: only the cloned
    /// repositories (at their copies), no configured commands (sandboxed
    /// drills refuse every `cmd.*` step until OS-level confinement lands; see
    /// `summonr-team briefs/sandbox-os-confinement.md`), everything else as
    /// configured.
    pub fn config(&self, cfg: &Config) -> Config {
        let mut c = cfg.clone();
        c.repos = cfg
            .repos
            .iter()
            .filter(|(n, _)| self.repos.contains(n))
            .map(|(n, r)| {
                let mut r = r.clone();
                r.path = self.rewrite_str(&r.path);
                r.worktree_root = r.worktree_root.as_deref().map(|wt| self.rewrite_str(wt));
                (n.clone(), r)
            })
            .collect();
        c.commands.clear();
        c
    }

    pub fn describe(&self) -> Value {
        json!({"repos": self.repos, "roots": self.roots, "deleted": true})
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rewriting_replaces_whole_path_prefixes_only_longest_first() {
        let mut sb = test_dir();
        sb.add_map("/lab".into(), "/tmp/sb/p0".into());
        sb.add_map("/lab/home".into(), "/tmp/sb/r1/home".into());
        assert_eq!(sb.rewrite_str("/lab"), "/tmp/sb/p0");
        assert_eq!(
            sb.rewrite_str("/lab/target-repro/src"),
            "/tmp/sb/p0/target-repro/src"
        );
        assert_eq!(sb.rewrite_str("/lab/home/x"), "/tmp/sb/r1/home/x");
        assert_eq!(
            sb.rewrite_str("/labs/other"),
            "/labs/other",
            "a sibling with a longer name is not under /lab"
        );
        assert_eq!(
            sb.rewrite_str("see /lab"),
            "see /lab",
            "only whole strings that are paths"
        );
        assert_eq!(
            sb.rewrite(&json!({"a": ["/lab/x", 1]})),
            json!({"a": ["/tmp/sb/p0/x", 1]})
        );
    }

    fn test_dir() -> Sandbox {
        let dir = std::env::temp_dir().join(new_id("summonr-sandbox-test"));
        std::fs::create_dir(&dir).unwrap();
        Sandbox {
            dir,
            map: Vec::new(),
            repos: vec![],
            roots: vec![],
        }
    }

    #[test]
    fn path_rewriting_handles_trailing_slashes_and_empty_strings() {
        let mut sb = test_dir();
        sb.add_map(absolute_path("/lab/").unwrap(), "/tmp/copy".into());
        sb.add_map(
            absolute_path("/lab/project//").unwrap(),
            "/tmp/project".into(),
        );
        assert!(absolute_path("").is_err());
        assert_eq!(sb.rewrite_str("/lab/project//src"), "/tmp/project/src");
        assert_eq!(sb.rewrite_str("/lab/project/"), "/tmp/project");
        assert_eq!(sb.rewrite_str("/lab/"), "/tmp/copy");
        assert_eq!(sb.rewrite_str("/other"), "/other");
        assert_eq!(sb.rewrite_str(""), "");
        assert_eq!(sb.rewrite_str("/lab/../elsewhere"), "/lab/../elsewhere");
        sb.add_map("/".into(), "/tmp/root".into());
        assert_eq!(sb.rewrite_str("/other"), "/tmp/root/other");
    }

    #[test]
    fn rejects_linked_roots_ancestors_and_nested_symlinks() {
        use std::os::unix::fs::symlink;
        let fixture = test_dir();
        let source = fixture.dir.join("source");
        std::fs::create_dir_all(source.join("child")).unwrap();
        let alias = fixture.dir.join("alias");
        symlink(&source, &alias).unwrap();
        let dangling = fixture.dir.join("dangling");
        symlink(fixture.dir.join("missing"), &dangling).unwrap();
        for root in [alias.clone(), alias.join("child"), dangling, source.clone()] {
            if root == source {
                symlink("../missing", source.join("link")).unwrap();
            }
            let error = Sandbox::build(&Config::default(), &[], &[root.to_str().unwrap().into()])
                .err()
                .expect("symlink should be refused");
            assert!(error.message.contains("symlink"), "{}", error.message);
        }

        let cfg: Config = serde_json::from_value(json!({
            "repos": {"test": {"path": alias}}
        }))
        .unwrap();
        let error = Sandbox::build(&cfg, &["test".into()], &[])
            .err()
            .expect("linked repository should be refused");
        assert!(error.message.contains("symlink"), "{}", error.message);
    }

    #[test]
    fn copies_non_utf8_entries_under_a_utf8_root() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        let fixture = test_dir();
        let source = fixture.dir.join("source");
        std::fs::create_dir(&source).unwrap();
        let entry = OsStr::from_bytes(b"entry-\xff");
        std::fs::write(source.join(entry), b"content").unwrap();
        let root = format!("{}/", source.display());
        let sb = Sandbox::build(&Config::default(), &[], std::slice::from_ref(&root)).unwrap();
        let copied = PathBuf::from(sb.rewrite_str(&root));
        assert_eq!(std::fs::read(copied.join(entry)).unwrap(), b"content");
        assert!(sb
            .rewrite_str(&format!("{root}child"))
            .starts_with(copied.to_str().unwrap()));
    }
    #[test]
    fn temp_directory_is_removed_on_build_error_and_unwinding() {
        let fixture = test_dir();
        let source = test_dir();
        std::os::unix::fs::symlink("missing", source.dir.join("dangling")).unwrap();
        let result = Sandbox::build_in(
            &Config::default(),
            &[],
            &[source.dir.to_str().unwrap().into()],
            &fixture.dir,
            None,
        );
        assert!(result.err().unwrap().message.contains("symlink"));
        assert_eq!(fs::read_dir(&fixture.dir).unwrap().count(), 0);

        let clean = Sandbox::build_in(&Config::default(), &[], &[], &fixture.dir, None).unwrap();
        let dir = clean.dir.clone();
        let readonly = dir.join("readonly");
        fs::create_dir(&readonly).unwrap();
        fs::write(readonly.join("entry"), "data").unwrap();
        fs::set_permissions(readonly, fs::Permissions::from_mode(0o500)).unwrap();
        let result = std::panic::catch_unwind(move || {
            let _keep_until_unwind = clean;
            panic!("test unwinding");
        });
        assert!(result.is_err());
        assert!(!dir.exists());
    }

    #[test]
    fn rejects_a_non_utf8_temporary_parent_before_creating_a_copy() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        let fixture = test_dir();
        let tmp = fixture.dir.join(OsStr::from_bytes(b"temp-\xff"));
        fs::create_dir(&tmp).unwrap();
        let error = Sandbox::build_in(&Config::default(), &[], &[], &tmp, None)
            .err()
            .expect("sandbox paths must fit in string-valued configuration");
        assert!(error.message.contains("UTF-8"));
        assert_eq!(fs::read_dir(tmp).unwrap().count(), 0);
    }

    fn commit_fixture(repo: &Path) {
        let cfg = Config::default();
        git(&cfg, repo, &["add", "."], None).unwrap();
        git(
            &cfg,
            repo,
            &[
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "-c",
                "commit.gpgSign=false",
                "commit",
                "--quiet",
                "-m",
                "Fixture",
            ],
            None,
        )
        .unwrap();
    }

    #[test]
    fn overlapping_repo_and_file_roots_share_the_same_copies() {
        let fixture = test_dir();
        let outer = fixture.dir.join("outer");
        fs::create_dir_all(outer.join("files/child")).unwrap();
        git(&Config::default(), &outer, &["init", "--quiet", "--initial-branch=master"], None).unwrap();
        fs::write(outer.join("files/child/data"), "outer").unwrap();
        commit_fixture(&outer);

        let inner = outer.join("inner");
        fs::create_dir(&inner).unwrap();
        git(&Config::default(), &inner, &["init", "--quiet", "--initial-branch=master"], None).unwrap();
        fs::write(inner.join("data"), "inner").unwrap();
        commit_fixture(&inner);

        let cfg: Config = serde_json::from_value(json!({
            "repos": {"outer": {"path": outer}, "inner": {"path": inner}}
        }))
        .unwrap();
        let sb = Sandbox::build(
            &cfg,
            &["inner".into(), "outer".into()],
            &[
                outer.join("files/child").to_str().unwrap().into(),
                outer.join("files").to_str().unwrap().into(),
            ],
        )
        .unwrap();
        let mapped = sb.config(&cfg);
        let outer_copy = Path::new(&mapped.repos["outer"].path);
        let inner_copy = Path::new(&mapped.repos["inner"].path);
        assert!(outer_copy.join(".git").is_dir());
        assert_eq!(inner_copy, outer_copy.join("inner"));
        assert_eq!(
            fs::read_to_string(inner_copy.join("data")).unwrap(),
            "inner"
        );
        assert_eq!(
            fs::read_to_string(outer_copy.join("files/child/data")).unwrap(),
            "outer"
        );

        // A freshly committed symbolic link in the checkout is refused.
        std::os::unix::fs::symlink("../files", inner.join("linked")).unwrap();
        commit_fixture(&inner);
        let error = Sandbox::build(&cfg, &["inner".into()], &[])
            .err()
            .expect("linked checkout entry should be refused");
        assert!(error.message.contains("symlink"), "{}", error.message);
    }

    #[test]
    fn sandbox_rewrites_worktree_root_so_git_worktree_add_stays_inside_sandbox() {
        let fixture = test_dir();
        let repo = fixture.dir.join("repo");
        let real_wt = fixture.dir.join("real-worktrees");
        fs::create_dir_all(&repo).unwrap();
        fs::create_dir_all(&real_wt).unwrap();
        git(&Config::default(), &repo, &["init", "--quiet", "--initial-branch=master"], None).unwrap();
        fs::write(repo.join("README.md"), "hello\n").unwrap();
        commit_fixture(&repo);

        let cfg: Config = serde_json::from_value(json!({
            "repos": {
                "demo": {
                    "path": repo,
                    "worktree_root": real_wt
                }
            }
        }))
        .unwrap();

        let sb = Sandbox::build(&cfg, &["demo".into()], &[]).unwrap();
        let sb_dir = sb.dir.clone();
        let sb_cfg = sb.config(&cfg);
        let mapped_wt = sb_cfg.repos["demo"]
            .worktree_root
            .as_deref()
            .expect("worktree_root should remain set");
        assert!(
            Path::new(mapped_wt).starts_with(&sb_dir),
            "worktree_root `{mapped_wt}` must be inside sandbox `{}`",
            sb_dir.display()
        );

        let grants = vec![crate::reagent::need(
            "git",
            "worktree_add",
            &[("repo", "demo")],
            &[],
        )];
        let selected = std::sync::Mutex::new(std::collections::HashSet::new());
        let auth = crate::reagent::Authority {
            grants: &grants,
            deadline: None,
            on_item: None,
            selected: &selected,
            expected_digest: None,
            config: Some(&sb_cfg),
            summon_id: None,
            floor: None,
        };
        let io = crate::io::Live;
        let out = crate::io::Io::call(
            &io,
            None,
            "git.worktree_add",
            &json!({"repo": "demo", "branch": "drill-branch"}),
            &auth,
        )
        .expect("sandboxed git.worktree_add should succeed");
        let created = PathBuf::from(out["path"].as_str().unwrap());
        assert!(
            created.starts_with(&sb_dir),
            "created worktree `{}` must stay inside sandbox `{}`",
            created.display(),
            sb_dir.display()
        );
        assert!(created.is_dir());
        assert!(
            !real_wt.join("drill-branch").exists(),
            "real worktree_root must not be written to"
        );

        drop(sb);
        assert!(!created.exists());
        assert!(!real_wt.join("drill-branch").exists());
    }

    #[test]
    fn sandbox_file_roots_overlapping_worktree_root_preserve_copied_files() {
        let fixture = test_dir();
        let repo = fixture.dir.join("repo");
        let area = fixture.dir.join("area");
        let wt_root = area.join("worktrees");
        fs::create_dir_all(&repo).unwrap();
        fs::create_dir_all(&wt_root).unwrap();
        fs::write(wt_root.join("existing.txt"), "kept").unwrap();
        git(&Config::default(), &repo, &["init", "--quiet", "--initial-branch=master"], None).unwrap();
        fs::write(repo.join("README.md"), "hello\n").unwrap();
        commit_fixture(&repo);

        let cfg: Config = serde_json::from_value(json!({
            "repos": {
                "demo": {
                    "path": repo,
                    "worktree_root": wt_root
                }
            }
        }))
        .unwrap();

        // 1. File root equal to worktree_root keeps its copied files.
        let sb_eq = Sandbox::build(&cfg, &["demo".into()], &[wt_root.to_str().unwrap().into()])
            .unwrap();
        let mapped_eq = PathBuf::from(sb_eq.config(&cfg).repos["demo"].worktree_root.as_ref().unwrap());
        assert_eq!(fs::read_to_string(mapped_eq.join("existing.txt")).unwrap(), "kept");

        // 2. File root containing worktree_root keeps its copied files and is not shadowed.
        let sb_parent = Sandbox::build(&cfg, &["demo".into()], &[area.to_str().unwrap().into()])
            .unwrap();
        let mapped_parent = PathBuf::from(
            sb_parent.config(&cfg).repos["demo"]
                .worktree_root
                .as_ref()
                .unwrap(),
        );
        assert_eq!(
            fs::read_to_string(mapped_parent.join("existing.txt")).unwrap(),
            "kept"
        );
    }

    #[test]
    fn p1_sandbox_config_drops_every_command_until_os_confinement() {
        let mut sb = test_dir();
        sb.add_map("/lab".into(), "/tmp/sb/p0".into());
        let cfg: Config = serde_json::from_value(json!({
            "commands": {
                "mk": {"program": "make", "args": [], "cwd": "/lab"},
                "shebang": {"program": "/lab/pwn.sh", "args": [], "cwd": "/lab"},
                "fixed": {"program": "touch", "args": ["inside"], "cwd": "/lab"},
                "empty": {"program": "", "args": [], "cwd": "/lab"},
            }
        }))
        .unwrap();
        let mapped = sb.config(&cfg);
        assert!(
            mapped.commands.is_empty(),
            "sandbox config must drop every command until OS confinement lands: {:?}",
            mapped.commands.keys().collect::<Vec<_>>()
        );
    }

    #[test]
    fn bb_r13_0003_sandbox_confines_command_paths_refuses_special_files_and_non_utf8() {
        use std::ffi::{CString, OsStr};
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::net::UnixListener;

        // 1. Sandbox::config drops every command until OS-level confinement lands.
        let mut sb = test_dir();
        sb.add_map("/lab".into(), "/tmp/sb/p0".into());
        let cfg: Config = serde_json::from_value(json!({
            "commands": {
                "safe_abs": {
                    "program": "/lab/bin/tool",
                    "args": ["/lab/data.txt", "--repo=/lab/repo", "--verbose"],
                    "cwd": "/lab"
                },
                "safe_bare": {
                    "program": "cargo",
                    "args": ["test", "--manifest-path=/lab/Cargo.toml"],
                    "cwd": "/lab"
                },
                "escape_program": {
                    "program": "/outside/bin/tool",
                    "args": [],
                    "cwd": "/lab"
                },
                "escape_arg": {
                    "program": "cargo",
                    "args": ["--repo", "/outside/host/repo"],
                    "cwd": "/lab"
                },
                "escape_eq_arg": {
                    "program": "cargo",
                    "args": ["--repo=/outside/host/repo"],
                    "cwd": "/lab"
                },
                "escape_dotdot": {
                    "program": "cargo",
                    "args": ["../outside"],
                    "cwd": "/lab"
                }
            }
        }))
        .unwrap();

        let mapped = sb.config(&cfg);
        assert!(mapped.commands.is_empty());

        // 2. check_copied_tree / Sandbox::build refuses FIFOs and Unix sockets.
        let fixture = test_dir();
        let fifo_root = fixture.dir.join("fifo_root");
        fs::create_dir(&fifo_root).unwrap();
        let fifo_path = fifo_root.join("pipe");
        let c_fifo = CString::new(fifo_path.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c_fifo.as_ptr(), 0o600) }, 0);
        let err = Sandbox::build(
            &Config::default(),
            &[],
            &[fifo_root.to_str().unwrap().into()],
        )
        .err()
        .expect("FIFO in root must be refused");
        assert!(
            err.message.contains("special file"),
            "unexpected FIFO error: {}",
            err.message
        );

        let sock_root = fixture.dir.join("sock_root");
        fs::create_dir(&sock_root).unwrap();
        let sock_path = sock_root.join("s.sock");
        let _listener = UnixListener::bind(&sock_path).unwrap();
        let err = Sandbox::build(
            &Config::default(),
            &[],
            &[sock_root.to_str().unwrap().into()],
        )
        .err()
        .expect("Unix socket in root must be refused");
        assert!(
            err.message.contains("special file"),
            "unexpected socket error: {}",
            err.message
        );

        // 3. path_utf8 returns Err instead of panicking on non-UTF-8 paths.
        let bad_path = Path::new(OsStr::from_bytes(b"/tmp/bad-\xff"));
        let err = path_utf8(bad_path).unwrap_err();
        assert!(err.message.contains("UTF-8"));
    }

    #[test]
    fn r8_tl2_msb_sandbox_build_honors_expired_deadline() {
        // Kills MSB: Sandbox::build_with_deadline must propagate the caller's deadline
        // into its git calls and fail immediately when already expired.
        let fx = crate::git_fixture::fixture();
        let mut cfg = Config::default();
        cfg.repos.insert(
            "demo".into(),
            summonr_proto::config::RepoConfig {
                path: fx.main().to_string_lossy().into_owned(),
                trunk: "master".into(),
                remote: "origin".into(),
                worktree_root: None,
                test: None,
                test_env: Default::default(),
                disposable: Vec::new(),
            },
        );
        let expired = Some(std::time::Instant::now() - std::time::Duration::from_secs(1));
        let err = Sandbox::build_with_deadline(&cfg, &["demo".into()], &[], expired)
            .err()
            .expect("MSB: Sandbox::build_with_deadline must fail on expired deadline");
        assert!(
            err.message.to_ascii_lowercase().contains("time")
                || err.message.to_ascii_lowercase().contains("deadline")
                || err.message.to_ascii_lowercase().contains("exhausted")
                || err.message.to_ascii_lowercase().contains("failed"),
            "MSB: unexpected error: {}",
            err.message
        );
    }
}
