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

fn git(cwd: &Path, args: &[&str]) -> Result<String, RpcErr> {
    let out = crate::git_reagent::command("git", true, None)
        .args(args)
        .current_dir(cwd)
        .output()
        .map_err(|e| RpcErr::invalid(format!("sandbox: cannot run git: {e}")))?;
    if !out.status.success() {
        return Err(RpcErr::invalid(format!(
            "sandbox: git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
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
    pub fn build(cfg: &Config, repos: &[String], roots: &[String]) -> Result<Sandbox, RpcErr> {
        Self::build_in(cfg, repos, roots, &std::env::temp_dir())
    }

    fn build_in(
        cfg: &Config,
        repos: &[String],
        roots: &[String],
        temp: &Path,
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
        // A sandboxed command's HOME, TMPDIR and XDG directories.
        for d in ["home", "tmp"] {
            fs::DirBuilder::new()
                .mode(0o700)
                .create(dir.join(d))
                .map_err(fs_error)?;
        }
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
            )?;
            let main = temp_parent.join(leaf);
            let main_s = path_utf8(&main)?;
            git(
                &dir,
                &[
                    "clone", "--quiet", "--origin", &r.remote, "--branch", &r.trunk, "--", bare_s,
                    main_s,
                ],
            )?;
            check_copied_tree(&main)?;
            for key in ["user.name", "user.email"] {
                if let Ok(v) = git(&real, &["config", "--get", key]) {
                    if !v.is_empty() {
                        git(&main, &["config", key, &v])?;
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

    /// Rewrite one configured program or argument token into the sandbox, or
    /// `None` (refuse the command) unless the token is exactly one confined
    /// path or a literal with no path in it.
    ///
    /// A token is an optional option prefix (`--name=`, `NAME=`, or a short
    /// option `-X` with its value joined) and one value. The value must be
    /// made only of letters, digits and `._+-/`, with no `..` component: so
    /// no second path after a separator (`:`, `,`, `=`, space), no shell
    /// text, no `~`, no `$` or `${param}`, no quoting. An absolute value is
    /// rewritten into the mapped roots or refused; a relative value is
    /// confined by the command's sandboxed working directory. A short option
    /// cluster such as `-vo/x` may hand `/x` to an option we cannot see, so
    /// a relative value after `-X` may not contain `/`.
    fn rewrite_confined_token(&self, token: &str) -> Option<String> {
        use std::path::Component;
        let plain = |v: &str| {
            v.bytes().all(|b| b.is_ascii_alphanumeric() || b"._+-/".contains(&b))
                && !Path::new(v).components().any(|c| matches!(c, Component::ParentDir))
        };
        let name_ok = |n: &str| {
            !n.is_empty() && n.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        };
        let (prefix, value, short) = if token.starts_with('/') {
            ("", token, false)
        } else if let Some(rest) = token.strip_prefix("--") {
            match rest.split_once('=') {
                Some((name, _)) if name_ok(name) => {
                    let (p, v) = token.split_at(2 + name.len() + 1);
                    (p, v, false)
                }
                Some(_) => return None,
                None => return (rest.is_empty() || name_ok(rest)).then(|| token.to_string()),
            }
        } else if token.len() > 2
            && token.as_bytes()[0] == b'-'
            && token.as_bytes()[1].is_ascii_alphanumeric()
        {
            let (p, v) = token.split_at(2);
            (p, v, true)
        } else if let Some((name, _)) = token.split_once('=') {
            if !name_ok(name) {
                return None;
            }
            let (p, v) = token.split_at(name.len() + 1);
            (p, v, false)
        } else {
            ("", token, false)
        };
        if !plain(value) {
            return None;
        }
        if value.starts_with('/') {
            let rewritten = self.rewrite_str(value);
            return (rewritten != value).then(|| format!("{prefix}{rewritten}"));
        }
        if short && value.contains('/') {
            return None;
        }
        Some(token.to_string())
    }

    /// Programs that read their arguments as code: a sandboxed command may
    /// not name one anywhere in its argv (`timeout 5 sh -c ...` too).
    const SHELLS: &'static [&'static str] = &[
        "sh", "bash", "dash", "zsh", "ksh", "mksh", "yash", "fish", "csh", "tcsh", "busybox",
        "env",
    ];

    /// The sandboxed form of one configured command, or `None` to leave it
    /// out. A rewrite of argument text cannot confine what a program does
    /// with values chosen at run time, so a command is kept only when its
    /// whole argv is fixed and confined: no parameters (in arguments or on
    /// stdin), no shell, and every token passing `rewrite_confined_token`.
    /// It runs with `HOME`, `TMPDIR` and the XDG directories inside the
    /// sandbox, and any variable it passes through must be confined too.
    fn confine_command(&self, cmd: &crate::util::CommandConfig) -> Option<crate::util::CommandConfig> {
        let cwd = self.rewrite_str(&cmd.cwd);
        if cwd == cmd.cwd || !cmd.params.is_empty() || cmd.stdin.is_some() {
            return None;
        }
        let program = self.rewrite_confined_token(&cmd.program)?;
        let args = cmd
            .args
            .iter()
            .map(|a| self.rewrite_confined_token(a))
            .collect::<Option<Vec<_>>>()?;
        let is_shell = |t: &str| {
            Path::new(t)
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| Self::SHELLS.contains(&n))
        };
        if is_shell(&program) || args.iter().any(|a| is_shell(a)) {
            return None;
        }
        let home = self.dir.join("home");
        let tmp = self.dir.join("tmp");
        let home_s = home.to_str()?.to_string();
        let tmp_s = tmp.to_str()?.to_string();
        let mut env_set = vec![
            ("HOME".to_string(), home_s.clone()),
            ("TMPDIR".to_string(), tmp_s.clone()),
            ("XDG_RUNTIME_DIR".to_string(), tmp_s),
            ("XDG_CONFIG_HOME".to_string(), format!("{home_s}/.config")),
            ("XDG_CACHE_HOME".to_string(), format!("{home_s}/.cache")),
            ("XDG_DATA_HOME".to_string(), format!("{home_s}/.local/share")),
            ("XDG_STATE_HOME".to_string(), format!("{home_s}/.local/state")),
        ];
        // A variable passed through by name keeps its value from the core's
        // environment; it must be a confined token too (rewritten into the
        // sandbox), except `PATH`, which only locates programs.
        let listed = cmd.env.iter().flatten().chain(cmd.env_optional.iter());
        for name in listed {
            if name == "PATH" || env_set.iter().any(|(k, _)| k == name) {
                continue;
            }
            if let Ok(v) = std::env::var(name) {
                let v = self.rewrite_confined_token(&v)?;
                env_set.push((name.clone(), v));
            }
        }
        let mut cmd = cmd.clone();
        cmd.cwd = cwd;
        cmd.program = program;
        cmd.args = args;
        cmd.env_set = env_set;
        Some(cmd)
    }

    /// The configuration the sandbox's core runs with: only the cloned
    /// repositories (at their copies), only commands `confine_command`
    /// keeps, everything else as configured.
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
        c.commands = cfg
            .commands
            .iter()
            .filter_map(|(n, cmd)| Some((n.clone(), self.confine_command(cmd)?)))
            .collect();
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
        );
        assert!(result.err().unwrap().message.contains("symlink"));
        assert_eq!(fs::read_dir(&fixture.dir).unwrap().count(), 0);

        let clean = Sandbox::build_in(&Config::default(), &[], &[], &fixture.dir).unwrap();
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
        let error = Sandbox::build_in(&Config::default(), &[], &[], &tmp)
            .err()
            .expect("sandbox paths must fit in string-valued configuration");
        assert!(error.message.contains("UTF-8"));
        assert_eq!(fs::read_dir(tmp).unwrap().count(), 0);
    }

    fn commit_fixture(repo: &Path) {
        git(repo, &["add", "."]).unwrap();
        git(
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
        )
        .unwrap();
    }

    #[test]
    fn overlapping_repo_and_file_roots_share_the_same_copies() {
        let fixture = test_dir();
        let outer = fixture.dir.join("outer");
        fs::create_dir_all(outer.join("files/child")).unwrap();
        git(&outer, &["init", "--quiet", "--initial-branch=master"]).unwrap();
        fs::write(outer.join("files/child/data"), "outer").unwrap();
        commit_fixture(&outer);

        let inner = outer.join("inner");
        fs::create_dir(&inner).unwrap();
        git(&inner, &["init", "--quiet", "--initial-branch=master"]).unwrap();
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
        git(&repo, &["init", "--quiet", "--initial-branch=master"]).unwrap();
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
        let io = crate::io::Gated::sandboxed(std::sync::Arc::new(crate::io::Live));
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
        git(&repo, &["init", "--quiet", "--initial-branch=master"]).unwrap();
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
    fn p1_sandbox_config_rewrites_or_drops_joined_option_host_paths() {
        let mut sb = test_dir();
        sb.add_map("/lab".into(), "/tmp/sb/p0".into());
        let cmd = |args: &[&str]| json!({"program": "tool", "args": args, "cwd": "/lab"});
        let cfg: Config = serde_json::from_value(json!({
            "commands": {
                // Bandit Bob's repro: joined short options.
                "joined_in": cmd(&["-o/lab/data.txt", "-C/lab/repo"]),
                "joined_out": cmd(&["-o/outside/host.txt"]),
                "joined_dir_out": cmd(&["-C/outside/repo"]),
                // Other prefixes that hide an absolute path.
                "colon_out": cmd(&["--out:/outside/x"]),
                "at_out": cmd(&["@/outside/args"]),
                "double_eq_out": cmd(&["--define=a=/outside/x"]),
                "url_out": cmd(&["file:///outside/x"]),
                "comma_out": cmd(&["-Wl,-rpath,/outside/lib"]),
                "cluster_out": cmd(&["-vo/outside/x"]),
                "tilde_out": cmd(&["--git-dir=~/other"]),
                "joined_dotdot": cmd(&["-o../outside"]),
                "eq_dotdot": cmd(&["--out=sub/../../outside"]),
                // Plain relative and option forms stay as they are.
                "relative_ok": cmd(&["test", "src/main.rs", "--include=src/x", "-v", "-", "--", "HEAD..main", "a=b"]),
            }
        }))
        .unwrap();
        let mapped = sb.config(&cfg);
        assert_eq!(
            mapped.commands["joined_in"].args,
            vec!["-o/tmp/sb/p0/data.txt", "-C/tmp/sb/p0/repo"]
        );
        for dropped in [
            "joined_out", "joined_dir_out", "colon_out", "at_out", "double_eq_out", "url_out",
            "comma_out", "cluster_out", "tilde_out", "joined_dotdot", "eq_dotdot",
        ] {
            assert!(
                !mapped.commands.contains_key(dropped),
                "`{dropped}` keeps a live host path in the sandbox: {:?}",
                mapped.commands.get(dropped).map(|c| &c.args)
            );
        }
        assert_eq!(
            mapped.commands["relative_ok"].args,
            vec!["test", "src/main.rs", "--include=src/x", "-v", "-", "--", "HEAD..main", "a=b"]
        );
    }


    #[test]
    fn p1_sandbox_refuses_second_paths_shells_params_and_live_env() {
        let mut sb = test_dir();
        sb.add_map("/lab".into(), "/tmp/sb/p0".into());
        let cmd = |args: &[&str]| json!({"program": "tool", "args": args, "cwd": "/lab"});
        let cfg: Config = serde_json::from_value(json!({
            "commands": {
                // A confined prefix carrying a second, live path.
                "colon_pair": cmd(&["/lab/a:/etc/passwd"]),
                "paths_eq": cmd(&["--paths=/lab/a:/outside/b"]),
                "files_comma": cmd(&["--files=/lab/a,/outside/b"]),
                "include_pair": cmd(&["-I/lab/inc:/etc"]),
                "key_eq_eq": cmd(&["key=/lab/a=/outside"]),
                "space": cmd(&["--x=/lab/a /outside"]),
                "path_env": cmd(&["PATH=/lab/bin:/usr/bin"]),
                // Shell text.
                "cd_up": cmd(&["cd .. && cd .. && touch pwned"]),
                "redirect": cmd(&["echo", "hi>../x"]),
                "tilde": cmd(&["cd", "~"]),
                "home_var": cmd(&["$HOME"]),
                "home_var_path": cmd(&["$HOME/x"]),
                "git_dir_var": cmd(&["--git-dir=$HOME/.git"]),
                // Runtime parameters.
                "param": cmd(&["${f}"]),
                "param_joined": cmd(&["--out=${f}"]),
                // A shell, named as the program or later in argv.
                "sh_prog": {"program": "sh", "args": ["-c", "true"], "cwd": "/lab"},
                "bash_abs": {"program": "/usr/bin/bash", "args": [], "cwd": "/lab"},
                "via_timeout": cmd(&["5", "sh"]),
                "via_env": {"program": "env", "args": ["touch", "x"], "cwd": "/lab"},
                // Fixed and confined: kept.
                "ok": cmd(&["-o/lab/out.txt", "--name=v", "rel/file", "a=b"]),
            }
        }))
        .unwrap();
        let mut with_params = cfg.clone();
        let mut p = cfg.commands["ok"].clone();
        p.params.insert("f".into(), Default::default());
        with_params.commands.insert("declared_param".into(), p.clone());
        p.params.clear();
        p.stdin = Some("body".into());
        with_params.commands.insert("stdin_param".into(), p);
        let mapped = sb.config(&with_params);
        for dropped in [
            "colon_pair", "paths_eq", "files_comma", "include_pair", "key_eq_eq", "space",
            "path_env", "cd_up", "redirect", "tilde", "home_var", "home_var_path", "git_dir_var",
            "param", "param_joined", "sh_prog", "bash_abs", "via_timeout", "via_env",
            "declared_param", "stdin_param",
        ] {
            assert!(
                !mapped.commands.contains_key(dropped),
                "`{dropped}` was kept in the sandbox: {:?}",
                mapped.commands.get(dropped).map(|c| &c.args)
            );
        }
        let ok = &mapped.commands["ok"];
        assert_eq!(ok.args, vec!["-o/tmp/sb/p0/out.txt", "--name=v", "rel/file", "a=b"]);
        let env: std::collections::BTreeMap<_, _> = ok.env_set.iter().cloned().collect();
        let home = sb.dir.join("home");
        assert_eq!(env.get("HOME").map(String::as_str), home.to_str());
        assert!(env["TMPDIR"].starts_with(sb.dir.to_str().unwrap()));
        assert!(env["XDG_CONFIG_HOME"].starts_with(home.to_str().unwrap()));

        // A variable passed through by name must be confined too.
        std::env::set_var("SUMMONR_SB_TEST_LIVE", "/outside/cache");
        std::env::set_var("SUMMONR_SB_TEST_LAB", "/lab/cache");
        let mut env_cfg = Config::default();
        let mut live = cfg.commands["ok"].clone();
        live.env = Some(vec!["PATH".into(), "SUMMONR_SB_TEST_LIVE".into()]);
        env_cfg.commands.insert("live_env".into(), live);
        let mut lab = cfg.commands["ok"].clone();
        lab.env_optional = vec!["SUMMONR_SB_TEST_LAB".into()];
        env_cfg.commands.insert("lab_env".into(), lab);
        let mapped = sb.config(&env_cfg);
        assert!(!mapped.commands.contains_key("live_env"));
        assert!(mapped.commands["lab_env"]
            .env_set
            .contains(&("SUMMONR_SB_TEST_LAB".into(), "/tmp/sb/p0/cache".into())));
    }

    #[test]
    fn bb_r13_0003_sandbox_confines_command_paths_refuses_special_files_and_non_utf8() {
        use std::ffi::{CString, OsStr};
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::net::UnixListener;

        // 1. Sandbox::config rewrites cmd.program and cmd.args inside mapped roots
        //    and drops commands with unconfined host paths or parent-dir traversal.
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
        assert!(mapped.commands.contains_key("safe_abs"));
        assert!(mapped.commands.contains_key("safe_bare"));
        assert!(!mapped.commands.contains_key("escape_program"));
        assert!(!mapped.commands.contains_key("escape_arg"));
        assert!(!mapped.commands.contains_key("escape_eq_arg"));
        assert!(!mapped.commands.contains_key("escape_dotdot"));

        let safe_abs = &mapped.commands["safe_abs"];
        assert_eq!(safe_abs.cwd, "/tmp/sb/p0");
        assert_eq!(safe_abs.program, "/tmp/sb/p0/bin/tool");
        assert_eq!(
            safe_abs.args,
            vec!["/tmp/sb/p0/data.txt", "--repo=/tmp/sb/p0/repo", "--verbose"]
        );
        let safe_bare = &mapped.commands["safe_bare"];
        assert_eq!(safe_bare.program, "cargo");
        assert_eq!(
            safe_bare.args,
            vec!["test", "--manifest-path=/tmp/sb/p0/Cargo.toml"]
        );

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
}
