//! `summonr presence`: owner-presence enrolment, status, key removal, reset,
//! root policy-file helper, and intent-bound `ssh-keygen -Y sign` signing.

use crate::grammar::Op;
use crate::presence::{
    self, EnrolledKey, PolicyLoad, PolicySource, PresencePolicy, SkEd25519PublicKey,
    POLICY_PATH, PRESENCE_NAMESPACE,
};
use crate::rpc::{Client, RpcErr};
use crate::theme::{bold, paint, Ink};
use crate::{finish, row, rubric, s};
use rand_core::{OsRng, RngCore};
use serde_json::{json, Value};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

// TODO: replace with shared `cli::output::sanitize_terminal` once PR #45 merges.
pub(crate) fn sanitize_summary(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        let hidden = matches!(
            c,
            '\u{0}'..='\u{8}'
                | '\u{B}'..='\u{1F}'
                | '\u{7F}'..='\u{9F}'
                | '\u{61C}'
                | '\u{200E}'
                | '\u{200F}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2066}'..='\u{2069}'
                | '⟦'
        );
        if hidden {
            out.push_str(&format!("⟦U+{:04X}⟧", c as u32));
        } else {
            out.push(c);
        }
    }
    out
}

/// Sign `payload` with OpenSSH `ssh-keygen -Y sign -n summonr-presence-v1`.
pub(crate) fn sign_with_ssh_keygen(key_path: &Path, payload: &str) -> Result<String, RpcErr> {
    let mut child = Command::new("ssh-keygen")
        .args([
            "-Y",
            "sign",
            "-f",
            &key_path.to_string_lossy(),
            "-n",
            PRESENCE_NAMESPACE,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| {
            RpcErr::new(
                "presence_sign_failed",
                11,
                format!("cannot run `ssh-keygen -Y sign`: {e}"),
            )
        })?;
    {
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(payload.as_bytes()).map_err(|e| {
            RpcErr::new(
                "presence_sign_failed",
                11,
                format!("failed writing payload to ssh-keygen: {e}"),
            )
        })?;
    }
    let out = child.wait_with_output().map_err(|e| {
        RpcErr::new(
            "presence_sign_failed",
            11,
            format!("failed waiting for ssh-keygen: {e}"),
        )
    })?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(RpcErr::new(
            "presence_sign_failed",
            4,
            format!("`ssh-keygen -Y sign` failed: {}", stderr.trim()),
        ));
    }
    String::from_utf8(out.stdout).map_err(|_| {
        RpcErr::new(
            "presence_sign_failed",
            11,
            "ssh-keygen produced non-UTF-8 signature output",
        )
    })
}

/// Handle offline root-helper subcommands (`reset`, `write-policy`) without
/// connecting to or auto-starting a core.
pub(crate) fn presence_offline(op: &Op) -> i32 {
    match op.positionals.first().map(String::as_str) {
        Some("reset") => reset_cmd(op),
        Some("write-policy") => write_policy_cmd(op),
        _ => finish(
            Err(RpcErr::syntax("use: presence enroll | status | remove | reset")),
            op.json,
            |_| {},
        ),
    }
}

/// Handle `summonr presence <subcommand>`.
pub(crate) fn presence_command(op: &Op, client: &mut Client) -> i32 {
    let sub = op.positionals.first().map(String::as_str);
    match sub {
        None | Some("status") => status_cmd(op, client),
        Some("enroll") => enroll_cmd(op, client),
        Some("remove") => remove_cmd(op, client),
        Some("reset") => reset_cmd(op),
        Some("write-policy") => write_policy_cmd(op),
        Some(other) => finish(
            Err(RpcErr::syntax(format!(
                "unknown presence subcommand `{other}`; use: presence enroll | status | remove | reset"
            ))),
            op.json,
            |_| {},
        ),
    }
}

fn status_cmd(op: &Op, client: &mut Client) -> i32 {
    let res = client.call("presence_status", json!({}));
    finish(res, op.json, |d| {
        rubric("OWNER PRESENCE");
        row("mode", s(d, "mode"));
        row("core", s(d, "core_id"));
        row("policy", &format!("{} ({})", s(d, "policy_path"), s(d, "policy_state")));
        if let Some(err) = d["policy_error"].as_str() {
            println!("  {} {}", paint(Ink::Rubric, "error:"), sanitize_summary(err));
        }
        let keys = d["keys"].as_array().cloned().unwrap_or_default();
        if keys.is_empty() {
            println!("  {}", paint(Ink::Dim, "No keys enrolled."));
        } else {
            for k in &keys {
                let ctr = k["last_counter"]
                    .as_u64()
                    .map(|c| format!("counter={c}"))
                    .unwrap_or_else(|| "counter=none".into());
                let uv = if k["verify_required"] == true {
                    "uv=required"
                } else {
                    "uv=optional"
                };
                println!(
                    "  {}  {}  {}  {}",
                    bold(Ink::Bone, s(k, "id")),
                    paint(Ink::Dim, s(k, "application")),
                    paint(Ink::Dim, uv),
                    paint(Ink::Dim, &ctr),
                );
            }
        }
    })
}

fn enroll_cmd(op: &Op, client: &mut Client) -> i32 {
    let res = (|| -> Result<Value, RpcErr> {
        let pub_path_str = op.key.as_deref().ok_or_else(|| {
            RpcErr::syntax("`presence enroll` needs a public key: `presence enroll --key PATH.pub`")
        })?;
        let pub_path = Path::new(pub_path_str);
        let pub_line = std::fs::read_to_string(pub_path).map_err(|e| {
            RpcErr::invalid(format!("cannot read public key `{}`: {e}", pub_path.display()))
        })?;
        let pk = SkEd25519PublicKey::parse_openssh_line(&pub_line).map_err(RpcErr::invalid)?;
        let enrolled = EnrolledKey::from_pubkey(&pk, false, true, None);

        let priv_path = op
            .presence
            .as_deref()
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                let stripped = pub_path_str.strip_suffix(".pub").unwrap_or(pub_path_str);
                PathBuf::from(stripped)
            });

        let ident = client.call("identity", json!({}))?;
        let core_id = ident["id"]
            .as_str()
            .ok_or_else(|| RpcErr::invalid("core identity missing `id`"))?
            .to_string();

        // Prove a fresh touch right now with the candidate key.
        let mut raw_nonce = [0u8; 16];
        OsRng.fill_bytes(&mut raw_nonce);
        let probe = crate::util::canonical_json(&json!({
            "v": 1,
            "act": "presence_enroll",
            "core_id": core_id,
            "key_id": enrolled.id,
            "nonce": crate::util::hex(&raw_nonce),
        }));
        if !op.json {
            eprintln!(
                "Touch your security key to verify enrolment of {} ({})...",
                enrolled.id, enrolled.application
            );
        }
        let sig = sign_with_ssh_keygen(&priv_path, &probe)?;
        let verified = presence::verify_with_key(&sig, probe.as_bytes(), PRESENCE_NAMESPACE, &enrolled)
            .map_err(|e| RpcErr::new("not_authorized", 4, format!("enrolment signature failed: {e}")))?;

        let abs_pub = std::fs::canonicalize(pub_path).unwrap_or_else(|_| pub_path.to_path_buf());
        let sudo_cmd = format!(
            "sudo -k && sudo summonr presence write-policy --key {} --name {}",
            abs_pub.display(),
            core_id
        );
        Ok(json!({
            "key_id": enrolled.id,
            "application": enrolled.application,
            "core_id": core_id,
            "verified_counter": verified.counter,
            "policy_path": POLICY_PATH,
            "sudo_command": sudo_cmd,
        }))
    })();
    finish(res, op.json, |d| {
        println!(
            "{} verified touch for key {} (counter {})",
            paint(Ink::Verdigris, "✓"),
            bold(Ink::Bone, s(d, "key_id")),
            d["verified_counter"],
        );
        println!("Install the root-owned policy file by running:\n");
        println!("  {}", s(d, "sudo_command"));
    })
}

fn remove_cmd(op: &Op, client: &mut Client) -> i32 {
    let res = (|| -> Result<Value, RpcErr> {
        let key_id = op.positionals.get(1).ok_or_else(|| {
            RpcErr::syntax("`presence remove` needs a key ID: `presence remove KEY_ID`")
        })?;
        let out = client.call("presence_remove", json!({"key_id": key_id}))?;
        let sudo_cmd = format!(
            "sudo -k && sudo summonr presence write-policy --name remove:{key_id}"
        );
        Ok(json!({
            "removed": out["removed"],
            "remaining_keys": out["remaining_keys"],
            "updated_policy": out["updated_policy"],
            "sudo_command": sudo_cmd,
        }))
    })();
    finish(res, op.json, |d| {
        println!(
            "{} authorized removal of key {} ({} remaining)",
            paint(Ink::Verdigris, "✓"),
            bold(Ink::Bone, s(d, "removed")),
            d["remaining_keys"],
        );
        println!("Apply the updated root-owned policy file by running:\n");
        println!("  {}", s(d, "sudo_command"));
    })
}

fn reset_cmd(op: &Op) -> i32 {
    let res = (|| -> Result<Value, RpcErr> {
        if unsafe { libc::geteuid() } != 0 {
            return Ok(json!({
                "reset": false,
                "policy_path": POLICY_PATH,
                "sudo_command": "sudo -k && sudo summonr presence reset",
            }));
        }
        clear_sudo_timestamp();
        let path = Path::new(POLICY_PATH);
        if path.exists() {
            std::fs::remove_file(path).map_err(|e| {
                RpcErr::new(
                    "storage_failed",
                    11,
                    format!("cannot remove `{POLICY_PATH}`: {e}"),
                )
            })?;
        }
        Ok(json!({
            "reset": true,
            "policy_path": POLICY_PATH,
        }))
    })();
    finish(res, op.json, |d| {
        if d["reset"] == true {
            println!("{} removed {}", paint(Ink::Verdigris, "✓"), POLICY_PATH);
        } else {
            println!("Resetting owner presence requires root. Run:\n");
            println!("  {}", s(d, "sudo_command"));
        }
    })
}

fn write_policy_cmd(op: &Op) -> i32 {
    let res = (|| -> Result<Value, RpcErr> {
        if unsafe { libc::geteuid() } != 0 {
            return Err(RpcErr::new(
                "not_authorized",
                4,
                "`presence write-policy` must be run as root via `sudo -k && sudo summonr presence write-policy ...`",
            ));
        }
        clear_sudo_timestamp();
        let policy_path = Path::new(POLICY_PATH);
        let source = PolicySource::system();

        if let Some(rm) = op.name.as_deref().and_then(|n| n.strip_prefix("remove:")) {
            let PolicyLoad::Valid(mut policy) = presence::load_policy(&source) else {
                return Err(RpcErr::not_found(format!(
                    "no valid policy file at `{POLICY_PATH}`"
                )));
            };
            let before = policy.keys.len();
            policy.keys.retain(|k| k.id != rm);
            if policy.keys.len() == before {
                return Err(RpcErr::not_found(format!("key `{rm}` not in policy")));
            }
            presence::write_policy_atomic(policy_path, &policy).map_err(RpcErr::invalid)?;
            return Ok(json!({"policy_path": POLICY_PATH, "removed": rm, "keys": policy.keys.len()}));
        }

        let pub_path = op
            .key
            .as_deref()
            .ok_or_else(|| RpcErr::syntax("`presence write-policy` needs `--key PATH.pub`"))?;
        let core_id = op
            .name
            .as_deref()
            .ok_or_else(|| RpcErr::syntax("`presence write-policy` needs `--name CORE_ID`"))?;
        let pub_line = std::fs::read_to_string(pub_path)
            .map_err(|e| RpcErr::invalid(format!("cannot read `{pub_path}`: {e}")))?;
        let pk = SkEd25519PublicKey::parse_openssh_line(&pub_line).map_err(RpcErr::invalid)?;
        let enrolled = EnrolledKey::from_pubkey(&pk, false, true, None);

        let mut policy = match presence::load_policy(&source) {
            PolicyLoad::Valid(p) => p,
            PolicyLoad::Absent => PresencePolicy {
                version: 1,
                core_ids: vec![core_id.to_string()],
                keys: Vec::new(),
            },
            PolicyLoad::Invalid(e) => {
                return Err(RpcErr::invalid(format!(
                    "existing `{POLICY_PATH}` is invalid ({e}); remove or reset it first"
                )));
            }
        };
        if !policy.core_ids.iter().any(|c| c == core_id) {
            policy.core_ids.push(core_id.to_string());
        }
        if !policy.keys.iter().any(|k| k.id == enrolled.id) {
            policy.keys.push(enrolled.clone());
        }
        presence::write_policy_atomic(policy_path, &policy).map_err(RpcErr::invalid)?;
        Ok(json!({
            "policy_path": POLICY_PATH,
            "key_id": enrolled.id,
            "core_id": core_id,
            "keys": policy.keys.len(),
        }))
    })();
    finish(res, op.json, |d| {
        println!(
            "{} wrote {} ({} key(s))",
            paint(Ink::Verdigris, "✓"),
            s(d, "policy_path"),
            d["keys"],
        );
    })
}

/// Drop cached sudo credentials so a subsequent sudo call requires a fresh password.
fn clear_sudo_timestamp() {
    if std::env::var_os("SUDO_USER").is_some() {
        let _ = Command::new("sudo").arg("-k").status();
    }
}
