//! Capability-sandboxed WebAssembly (WASI) reagent host.
//!
//! Each configured `wasm_reagents.<name>` entry pins a `.wasm` binary by its
//! SHA-256 hash (`sha256`), validates the WebAssembly binary magic header
//! (`\0asm\x01\0\0\0`) before every invocation, clears the child environment
//! completely (`env_clear()`), runs in its own process group with a hard
//! wall-clock timeout and bounded stdout cap, and exchanges JSON over WASI
//! stdin/stdout (`{"tool": "...", "arguments": {...}}`).

use crate::reagent::Fail;
use crate::reagents::proc;
use crate::util::{sha256_hex, WasmReagentConfig};
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::PathBuf;
use std::time::{Duration, Instant};

const WASM_MAGIC_V1: &[u8; 8] = b"\0asm\x01\0\0\0";
const MAX_WASM_MODULE_BYTES: usize = 64 * 1024 * 1024;

fn is_wasmtime_runtime(runtime: &str) -> bool {
    runtime == "wasmtime" || runtime.ends_with("/wasmtime")
}

/// RAII handle holding a private, immutable copy of a verified Wasm module so
/// the runtime executes the exact bytes that passed SHA-256 verification.
struct PinnedModule {
    dir: PathBuf,
    path: PathBuf,
}

impl PinnedModule {
    fn create(bytes: &[u8]) -> Result<Self, String> {
        let dir = std::env::temp_dir().join(format!(
            "summonr-wasm-pin-{}",
            crate::util::new_id("mod")
        ));
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&dir)
            .map_err(|e| format!("cannot create pinned wasm dir: {e}"))?;
        let path = dir.join("module.wasm");
        let write_res = (|| -> Result<(), String> {
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)
                .map_err(|e| format!("cannot create pinned wasm file: {e}"))?;
            f.write_all(bytes)
                .map_err(|e| format!("cannot write pinned wasm file: {e}"))?;
            f.sync_all()
                .map_err(|e| format!("cannot sync pinned wasm file: {e}"))?;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o400))
                .map_err(|e| format!("cannot seal pinned wasm file: {e}"))?;
            Ok(())
        })();
        if let Err(e) = write_res {
            let _ = std::fs::remove_dir_all(&dir);
            return Err(e);
        }
        Ok(Self { dir, path })
    }
}

impl Drop for PinnedModule {
    fn drop(&mut self) {
        let _ = std::fs::set_permissions(&self.path, std::fs::Permissions::from_mode(0o600));
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn read_and_verify_module_bounded(
    cfg: &WasmReagentConfig,
    max_bytes: usize,
) -> Result<Vec<u8>, String> {
    let expected = cfg.sha256.trim().to_ascii_lowercase();
    if expected.len() != 64 || !expected.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("wasm_reagent `sha256` must be a 64-character lowercase hex digest".into());
    }
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(&cfg.module)
        .map_err(|e| format!("cannot open wasm module `{}`: {e}", cfg.module))?;
    let meta = file
        .metadata()
        .map_err(|e| format!("cannot stat wasm module `{}`: {e}", cfg.module))?;
    if !meta.is_file() {
        return Err(format!(
            "wasm module `{}` must be a regular file",
            cfg.module
        ));
    }
    if meta.len() > max_bytes as u64 {
        return Err(format!(
            "wasm module `{}` exceeds {} byte limit ({} bytes)",
            cfg.module,
            max_bytes,
            meta.len()
        ));
    }
    let mut bytes = Vec::with_capacity((meta.len() as usize).min(max_bytes));
    file.take(max_bytes as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("cannot read wasm module `{}`: {e}", cfg.module))?;
    if bytes.len() > max_bytes {
        return Err(format!(
            "wasm module `{}` exceeds {} byte limit",
            cfg.module, max_bytes
        ));
    }
    if bytes.len() < WASM_MAGIC_V1.len() || &bytes[..8] != WASM_MAGIC_V1 {
        return Err(format!(
            "module `{}` is not a valid WebAssembly binary (missing \\0asm v1 header)",
            cfg.module
        ));
    }
    let actual = sha256_hex(&bytes);
    if actual != expected {
        return Err(format!(
            "wasm module `{}` SHA-256 mismatch: pinned {expected}, found {actual}",
            cfg.module
        ));
    }
    Ok(bytes)
}

/// Verify that `cfg.module` is a bounded regular file, begins with the
/// WebAssembly v1 magic header, and matches its pinned `cfg.sha256` digest.
#[cfg(test)]
pub(crate) fn verify_module(cfg: &WasmReagentConfig) -> Result<(), String> {
    read_and_verify_module_bounded(cfg, MAX_WASM_MODULE_BYTES).map(|_| ())
}

fn build_runtime_args(
    cfg: &WasmReagentConfig,
    runtime: &str,
    module_arg: &str,
) -> Result<Vec<String>, String> {
    let mut args_owned: Vec<String> = Vec::new();
    if is_wasmtime_runtime(runtime) {
        args_owned.push("run".into());
        for dir in &cfg.preopen_dirs {
            if dir.starts_with('-') {
                return Err(format!(
                    "invalid wasm preopen_dirs entry `{dir}`: must not start with `-`"
                ));
            }
            args_owned.push("--dir".into());
            args_owned.push(dir.clone());
        }
        if let Some(fuel) = cfg.fuel {
            args_owned.push("-W".into());
            args_owned.push("consume-fuel=y".into());
            args_owned.push("--fuel".into());
            args_owned.push(fuel.to_string());
        }
        if let Some(mb) = cfg.max_memory_mb {
            if mb == 0 {
                return Err("wasm_reagent `max_memory_mb` must be at least 1".into());
            }
            let bytes = mb.saturating_mul(1024 * 1024);
            // Cap linear memory growth strictly at `bytes` by reserving `bytes`,
            // disallowing extra growth reservation, and forbidding memory relocation.
            args_owned.push("-W".into());
            args_owned.push(format!("memory-reservation={bytes}"));
            args_owned.push("-W".into());
            args_owned.push("memory-reservation-for-growth=0".into());
            args_owned.push("-W".into());
            args_owned.push("memory-may-move=n".into());
        }
        args_owned.push("--".into());
        args_owned.push(module_arg.to_string());
    } else {
        if !cfg.preopen_dirs.is_empty() || cfg.fuel.is_some() || cfg.max_memory_mb.is_some() {
            return Err(format!(
                "custom wasm runtime `{runtime}` cannot enforce wasmtime-specific sandbox constraints (`preopen_dirs`, `fuel`, `max_memory_mb`); use `wasmtime` or clear unsupported constraints"
            ));
        }
        // Separate options from the module path so a path starting with `-`
        // cannot be parsed as a runtime flag.
        args_owned.push("--".into());
        args_owned.push(module_arg.to_string());
    }
    Ok(args_owned)
}

/// Invoke one tool inside a pinned, capability-sandboxed WASI module.
pub(crate) fn call_tool(
    cfg: &WasmReagentConfig,
    tool: &str,
    args: &Value,
    deadline_remaining: Option<Duration>,
) -> Result<Value, String> {
    let verified_bytes = read_and_verify_module_bounded(cfg, MAX_WASM_MODULE_BYTES)?;
    let pinned = PinnedModule::create(&verified_bytes)?;

    let cfg_timeout = Duration::from_millis(cfg.timeout_ms.unwrap_or(10_000).max(100));
    let timeout = match deadline_remaining {
        Some(rem) => rem.min(cfg_timeout),
        None => cfg_timeout,
    };
    let max_out = cfg.max_output_bytes.unwrap_or(262_144).max(1024);

    let runtime = cfg
        .runtime
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("wasmtime");

    let pinned_path_str = pinned.path.to_string_lossy().into_owned();
    let args_owned = build_runtime_args(cfg, runtime, &pinned_path_str)?;
    let arg_refs: Vec<&str> = args_owned.iter().map(String::as_str).collect();
    let req_payload = json!({"tool": tool, "arguments": args}).to_string();
    // stderr gets the same cap as stdout, never more than 16 KiB. Passing
    // either cap kills the runner immediately via `OutputPolicy::FailOver`.
    let max_err = max_out.min(16_384);

    // Completely scrub host environment (`EnvPolicy::Empty`) and detach into a
    // new session via `setsid()` (`detach_session: true`) so the WASI runner has
    // neither host secrets nor a controlling `/dev/tty`.
    let out = proc::run_process(&proc::ProcSpec {
        prog: runtime,
        args: &arg_refs,
        cwd: None,
        deadline: Some(Instant::now() + timeout),
        env: proc::EnvPolicy::Empty,
        extra_env: &[],
        no_prompts: false,
        stdin: Some(req_payload.as_bytes()),
        output: proc::OutputPolicy::FailOver { stdout: max_out, stderr: max_err },
        detach_session: true,
        cfg: None,
    })
    .map_err(|e| match e {
        Fail::Exhausted(_) => format!(
            "wasm reagent timed out after {}ms (process group killed)",
            timeout.as_millis()
        ),
        Fail::Cancelled => "wasm reagent stopped: the run was cancelled (process group killed)".into(),
        Fail::Failed(msg) => format!("wasm reagent {msg}"),
        other => format!("wasm reagent {}", other.message()),
    })?;

    if !out.status.success() {
        let err_s = String::from_utf8_lossy(&out.stderr);
        return Err(format!(
            "wasm reagent exited with {}: {}",
            out.status,
            err_s.trim()
        ));
    }

    let out_str = String::from_utf8(out.stdout)
        .map_err(|_| "wasm reagent stdout was not valid UTF-8".to_string())?;
    serde_json::from_str::<Value>(out_str.trim())
        .map_err(|e| format!("wasm reagent stdout was not valid JSON: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::WasmToolConfig;
    use std::collections::BTreeMap;

    fn make_wasm_cfg(
        module_path: &std::path::Path,
        sha256: String,
        runtime: String,
    ) -> WasmReagentConfig {
        let mut tools = BTreeMap::new();
        tools.insert(
            "calc".into(),
            WasmToolConfig {
                effect: "pure".into(),
                description: "test calc".into(),
                targets: None,
            },
        );
        let is_wt = is_wasmtime_runtime(&runtime);
        WasmReagentConfig {
            module: module_path.display().to_string(),
            sha256,
            runtime: Some(runtime),
            tools,
            preopen_dirs: vec![],
            max_memory_mb: if is_wt { Some(64) } else { None },
            fuel: if is_wt { Some(100_000) } else { None },
            timeout_ms: Some(3_000),
            max_output_bytes: Some(65_536),
        }
    }

    #[test]
    fn rejects_invalid_magic_and_sha256_mismatch() {
        let dir = summonr_test_support::TempDir::new("summonr-wasm-test");
        std::fs::create_dir_all(&dir).unwrap();

        let bad_magic = dir.join("not.wasm");
        std::fs::write(&bad_magic, b"not-wasm-bytes").unwrap();
        let cfg_bad = make_wasm_cfg(&bad_magic, sha256_hex(b"not-wasm-bytes"), "true".into());
        assert!(verify_module(&cfg_bad).unwrap_err().contains("not a valid WebAssembly"));

        let good_wasm = dir.join("ok.wasm");
        std::fs::write(&good_wasm, WASM_MAGIC_V1).unwrap();
        let cfg_wrong_hash = make_wasm_cfg(&good_wasm, "0".repeat(64), "true".into());
        assert!(verify_module(&cfg_wrong_hash).unwrap_err().contains("SHA-256 mismatch"));

    }

    #[test]
    fn verified_module_runs_with_scrubbed_env_and_json_stdio() {
        let dir = summonr_test_support::TempDir::new("summonr-wasm-run");
        std::fs::create_dir_all(&dir).unwrap();

        let wasm_file = dir.join("calc.wasm");
        std::fs::write(&wasm_file, WASM_MAGIC_V1).unwrap();
        let digest = sha256_hex(WASM_MAGIC_V1);

        // Stub WASI runner script that echoes the request and verifies OPENAI_API_KEY is absent.
        let runner = dir.join("fake-wasi.sh");
        crate::util::write_executable(
            &runner,
            "#!/bin/sh\nif [ -n \"$OPENAI_API_KEY\" ]; then echo 'leaked env' >&2; exit 2; fi\ncat\n",
        );

        let cfg = make_wasm_cfg(&wasm_file, digest, runner.display().to_string());
        let out = call_tool(&cfg, "calc", &json!({"x": 42}), None).unwrap();
        assert_eq!(out["tool"], "calc");
        assert_eq!(out["arguments"]["x"], 42);

    }

    #[test]
    fn rejects_dash_preopen_dir_and_handles_early_exit_cleanly() {
        let dir = summonr_test_support::TempDir::new("summonr-wasm-hard");
        std::fs::create_dir_all(&dir).unwrap();

        let wasm_file = dir.join("calc.wasm");
        std::fs::write(&wasm_file, WASM_MAGIC_V1).unwrap();
        let digest = sha256_hex(WASM_MAGIC_V1);

        // Option-injection check on preopen_dirs when runtime is wasmtime.
        let mut cfg_bad_dir = make_wasm_cfg(&wasm_file, digest.clone(), "wasmtime".into());
        cfg_bad_dir.preopen_dirs = vec!["--allow-precompiled".into()];
        let err = call_tool(&cfg_bad_dir, "calc", &json!({}), None).unwrap_err();
        assert!(err.contains("must not start with `-`"), "unexpected err: {err}");

        // Early-exiting runner (closes stdin immediately without reading): must report
        // exit status & stderr cleanly without leaking a zombie or failing on BrokenPipe.
        let early = dir.join("early-exit.sh");
        crate::util::write_executable(&early, "#!/bin/sh\necho 'boom' >&2\nexit 7\n");
        let cfg_early = make_wasm_cfg(&wasm_file, digest, early.display().to_string());
        let err2 = call_tool(&cfg_early, "calc", &json!({"big": "x".repeat(4096)}), None).unwrap_err();
        assert!(err2.contains("boom"), "expected stderr message, got: {err2}");

    }

    #[test]
    fn too_much_stderr_is_an_error_not_a_silent_success() {
        let dir = summonr_test_support::TempDir::new("summonr-wasm-stderr");
        std::fs::create_dir_all(&dir).unwrap();
        let wasm_file = dir.join("calc.wasm");
        std::fs::write(&wasm_file, WASM_MAGIC_V1).unwrap();
        let digest = sha256_hex(WASM_MAGIC_V1);

        // Writes 20,000 bytes to stderr, then a valid answer, and exits 0.
        let noisy = dir.join("noisy.sh");
        crate::util::write_executable(&noisy, "#!/bin/sh\ncat >/dev/null\nhead -c 20000 /dev/zero | tr '\\0' x >&2\necho '{\"ok\":true}'\n");
        let mut cfg = make_wasm_cfg(&wasm_file, digest.clone(), noisy.display().to_string());
        cfg.max_output_bytes = Some(1024);
        let err = call_tool(&cfg, "calc", &json!({}), None).unwrap_err();
        assert!(err.contains("stderr") && err.contains("1024"), "unexpected: {err}");

        // A runner that never stops writing to stderr is stopped as soon as it
        // passes the cap, not left blocked on a full pipe until the timeout.
        let flood = dir.join("flood.sh");
        crate::util::write_executable(&flood, "#!/bin/sh\nwhile :; do echo xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx >&2; done\n");
        let mut cfg = make_wasm_cfg(&wasm_file, digest.clone(), flood.display().to_string());
        cfg.max_output_bytes = Some(1024);
        let started = Instant::now();
        let err = call_tool(&cfg, "calc", &json!({}), None).unwrap_err();
        assert!(err.contains("stderr") && !err.contains("timed out"), "unexpected: {err}");
        assert!(started.elapsed() < Duration::from_millis(2_000), "took {:?}", started.elapsed());

        // The same holds for stdout.
        let big = dir.join("big.sh");
        crate::util::write_executable(&big, "#!/bin/sh\nwhile :; do echo xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx; done\n");
        let mut cfg = make_wasm_cfg(&wasm_file, digest, big.display().to_string());
        cfg.max_output_bytes = Some(1024);
        let err = call_tool(&cfg, "calc", &json!({}), None).unwrap_err();
        assert!(err.contains("stdout") && !err.contains("timed out"), "unexpected: {err}");

    }

    #[test]
    fn large_stdin_payload_honors_timeout_without_deadlock() {
        let dir = summonr_test_support::TempDir::new("summonr-wasm-big-stdin");
        std::fs::create_dir_all(&dir).unwrap();
        let wasm_file = dir.join("calc.wasm");
        std::fs::write(&wasm_file, WASM_MAGIC_V1).unwrap();
        let digest = sha256_hex(WASM_MAGIC_V1);

        // Runner never reads stdin and sleeps 30s.
        let stall = dir.join("stall.sh");
        crate::util::write_executable(&stall, "#!/bin/sh\nsleep 30\n");
        let mut cfg = make_wasm_cfg(&wasm_file, digest, stall.display().to_string());
        cfg.timeout_ms = Some(200);

        let started = Instant::now();
        let err = call_tool(
            &cfg,
            "calc",
            &json!({"blob": "x".repeat(128 * 1024)}),
            Some(Duration::from_millis(200)),
        )
        .unwrap_err();
        assert!(err.contains("timed out"), "unexpected: {err}");
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "deadlocked on large stdin: took {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn normal_exit_kills_background_descendants_and_does_not_hang_join() {
        let dir = summonr_test_support::TempDir::new("summonr-wasm-bg");
        std::fs::create_dir_all(&dir).unwrap();
        let wasm_file = dir.join("calc.wasm");
        std::fs::write(&wasm_file, WASM_MAGIC_V1).unwrap();
        let digest = sha256_hex(WASM_MAGIC_V1);
        let pidfile = dir.join("bg.pid");

        // Spawns a background sleep inheriting stdout/stderr, writes its PID, prints JSON, and exits 0.
        let bg = dir.join("bg.sh");
        crate::util::write_executable(
            &bg,
            &format!(
                "#!/bin/sh\ncat >/dev/null\nsleep 30 &\necho $! > \"{}\"\necho '{{\"ok\":true}}'\nexit 0\n",
                pidfile.display()
            ),
        );
        let mut cfg = make_wasm_cfg(&wasm_file, digest, bg.display().to_string());
        cfg.timeout_ms = Some(500);

        let started = Instant::now();
        let out = call_tool(&cfg, "calc", &json!({}), Some(Duration::from_millis(500))).unwrap();
        assert_eq!(out, json!({"ok": true}));
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "hung waiting for background child: took {:?}",
            started.elapsed()
        );

        let bg_pid: libc::pid_t = std::fs::read_to_string(&pidfile)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        // Give the OS a moment to reap SIGKILLed descendant, then verify it is dead (or zombie).
        let mut alive = true;
        for _ in 0..20 {
            let dead = unsafe { libc::kill(bg_pid, 0) } != 0;
            let zombie = std::fs::read_to_string(format!("/proc/{bg_pid}/status"))
                .is_ok_and(|s| s.contains("State:\tZ"));
            if dead || zombie {
                alive = false;
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!alive, "background child {bg_pid} survived normal runner exit");
    }

    #[test]
    fn wasm_runner_detaches_session_and_clears_all_env() {
        let dir = summonr_test_support::TempDir::new("summonr-wasm-setsid");
        std::fs::create_dir_all(&dir).unwrap();
        let wasm_file = dir.join("calc.wasm");
        std::fs::write(&wasm_file, WASM_MAGIC_V1).unwrap();
        let digest = sha256_hex(WASM_MAGIC_V1);

        let probe = dir.join("probe.sh");
        crate::util::write_executable(
            &probe,
            "#!/bin/sh\nread -r line < /proc/$$/stat\nrest=${line##*) }\nset -- $rest\nprintf '{\"pid\":%s,\"sid\":%s,\"home\":\"%s\",\"prompt\":\"%s\",\"ssh\":\"%s\"}\\n' \"$$\" \"$4\" \"$HOME\" \"$GIT_TERMINAL_PROMPT\" \"$SSH_ASKPASS_REQUIRE\"\n",
        );
        let cfg = make_wasm_cfg(&wasm_file, digest, probe.display().to_string());
        let out = call_tool(&cfg, "calc", &json!({}), None).unwrap();
        let child_pid = out["pid"].as_i64().unwrap() as libc::pid_t;
        let child_sid = out["sid"].as_i64().unwrap() as libc::pid_t;
        let parent_sid = unsafe { libc::getsid(0) };
        assert_eq!(child_pid, child_sid, "wasm runner must be session leader via setsid()");
        assert_ne!(child_sid, parent_sid, "wasm runner must detach from parent session");
        assert_eq!(out["home"], "", "EnvPolicy::Empty must not pass HOME");
        assert_eq!(out["prompt"], "", "EnvPolicy::Empty must not pass GIT_TERMINAL_PROMPT");
        assert_eq!(out["ssh"], "", "EnvPolicy::Empty must not pass SSH_ASKPASS_REQUIRE");
    }

    #[test]
    fn wasm_security_bounds_toctou_memory_cap_and_custom_runtime_fail_closed() {
        let dir = summonr_test_support::TempDir::new("summonr-wasm-sec");
        std::fs::create_dir_all(&dir).unwrap();

        // 1. FIFO rejected immediately without hanging.
        let fifo = dir.join("mod.fifo");
        let fifo_c = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo_c.as_ptr(), 0o600) }, 0);
        let cfg_fifo = make_wasm_cfg(&fifo, "0".repeat(64), "wasmtime".into());
        let err_fifo = verify_module(&cfg_fifo).expect_err("FIFO must be rejected");
        assert!(err_fifo.contains("regular file"), "unexpected err: {err_fifo}");

        // 2. Oversized module rejected by bounded reader.
        let wasm_file = dir.join("mod.wasm");
        let mut payload = WASM_MAGIC_V1.to_vec();
        payload.extend_from_slice(&[0u8; 64]);
        std::fs::write(&wasm_file, &payload).unwrap();
        let digest = sha256_hex(&payload);
        let cfg_wt = make_wasm_cfg(&wasm_file, digest.clone(), "wasmtime".into());
        let err_size = read_and_verify_module_bounded(&cfg_wt, 16)
            .expect_err("module exceeding byte cap must be rejected");
        assert!(err_size.contains("exceeds 16 byte limit"), "unexpected err: {err_size}");

        // 3. Wasmtime memory cap enforces hard linear-memory ceiling (no growth / no move).
        let wt_args = build_runtime_args(&cfg_wt, "wasmtime", "/pinned/module.wasm").unwrap();
        let cap = 64u64 * 1024 * 1024;
        assert!(wt_args.contains(&format!("memory-reservation={cap}")));
        assert!(wt_args.contains(&"memory-reservation-for-growth=0".to_string()));
        assert!(wt_args.contains(&"memory-may-move=n".to_string()));
        assert_eq!(wt_args[wt_args.len() - 2], "--");
        assert_eq!(wt_args[wt_args.len() - 1], "/pinned/module.wasm");

        let mut cfg_zero_mem = cfg_wt.clone();
        cfg_zero_mem.max_memory_mb = Some(0);
        assert!(
            build_runtime_args(&cfg_zero_mem, "wasmtime", "/pinned/module.wasm").is_err(),
            "max_memory_mb=0 must be rejected"
        );

        // 4. Non-wasmtime runtimes (including suffix-spoofed `evil-wasmtime`) fail closed
        // when wasmtime-only sandbox constraints are set, and pass `-- <module>` otherwise.
        assert!(!is_wasmtime_runtime("evil-wasmtime"));
        assert!(is_wasmtime_runtime("wasmtime"));
        assert!(is_wasmtime_runtime("/usr/bin/wasmtime"));

        let mut cfg_custom = make_wasm_cfg(&wasm_file, digest.clone(), "/usr/bin/custom-wasi".into());
        cfg_custom.fuel = Some(1000);
        assert!(build_runtime_args(&cfg_custom, "/usr/bin/custom-wasi", "/p.wasm").is_err());
        cfg_custom.fuel = None;
        cfg_custom.max_memory_mb = Some(16);
        assert!(build_runtime_args(&cfg_custom, "/usr/bin/custom-wasi", "/p.wasm").is_err());
        cfg_custom.max_memory_mb = None;
        cfg_custom.preopen_dirs = vec!["/work".into()];
        assert!(build_runtime_args(&cfg_custom, "/usr/bin/custom-wasi", "/p.wasm").is_err());
        cfg_custom.preopen_dirs.clear();
        let custom_args =
            build_runtime_args(&cfg_custom, "/usr/bin/custom-wasi", "-weird.wasm").unwrap();
        assert_eq!(custom_args, vec!["--", "-weird.wasm"]);

        // 5. call_tool passes a pinned immutable copy (not cfg.module) and cleans it up.
        let runner = dir.join("check-pinned.sh");
        crate::util::write_executable(
            &runner,
            "#!/bin/sh\ncat >/dev/null\nprintf '{\"arg1\":\"%s\",\"arg2\":\"%s\"}\\n' \"$1\" \"$2\"\n",
        );
        let cfg_pin = make_wasm_cfg(&wasm_file, digest, runner.display().to_string());
        let out = call_tool(&cfg_pin, "calc", &json!({}), None).unwrap();
        assert_eq!(out["arg1"], "--");
        let passed_path = out["arg2"].as_str().unwrap();
        assert_ne!(
            passed_path,
            wasm_file.display().to_string(),
            "runner must execute pinned copy, not mutable cfg.module path"
        );
        assert!(
            !std::path::Path::new(passed_path).exists(),
            "pinned temp module must be cleaned up after call_tool"
        );
    }
}
