use super::output::{count, finish_with_exit, print_seal, read_json_file, resolve_path};
use crate::grammar::Op;
use crate::rpc::{Client, RpcErr};
use crate::theme::{bold, paint, Ink};
use crate::util::{fmt_ago, now_ms};
use crate::{epitaph, finish, keys, row, rubric, s, short};
use serde_json::{json, Value};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;

/// Write `bytes` to `path` atomically with `0o600` permissions, refusing symlinks
/// (both live and dangling) and non-regular targets. When `create_new` is true,
/// also refuses to overwrite any existing file.
fn write_private_nofollow(path: &Path, bytes: &[u8], create_new: bool) -> Result<(), RpcErr> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(RpcErr::invalid(format!(
                    "refusing to write through symlink {}",
                    path.display()
                )));
            }
            if create_new {
                return Err(RpcErr::conflict(format!(
                    "{} already exists; refusing to overwrite",
                    path.display()
                )));
            }
            if !meta.is_file() {
                return Err(RpcErr::invalid(format!(
                    "{} is not a regular file",
                    path.display()
                )));
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(RpcErr::new(
                "storage_failed",
                11,
                format!("cannot stat {}: {e}", path.display()),
            ));
        }
    }

    if create_new {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(path)
            .map_err(|e| {
                if e.kind() == std::io::ErrorKind::AlreadyExists {
                    RpcErr::conflict(format!(
                        "{} already exists; refusing to overwrite",
                        path.display()
                    ))
                } else {
                    RpcErr::new(
                        "storage_failed",
                        11,
                        format!("cannot write {}: {e}", path.display()),
                    )
                }
            })?;
        f.write_all(bytes)
            .and_then(|_| f.sync_all())
            .map_err(|e| {
                let _ = std::fs::remove_file(path);
                RpcErr::new(
                    "storage_failed",
                    11,
                    format!("cannot write {}: {e}", path.display()),
                )
            })?;
        return Ok(());
    }

    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let tmp = parent.join(format!(".summonr-export-{}.tmp", crate::util::new_id("x")));
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&tmp)
        .map_err(|e| {
            RpcErr::new(
                "storage_failed",
                11,
                format!("cannot write {}: {e}", path.display()),
            )
        })?;
    if let Err(e) = f.write_all(bytes).and_then(|_| f.sync_all()) {
        drop(f);
        let _ = std::fs::remove_file(&tmp);
        return Err(RpcErr::new(
            "storage_failed",
            11,
            format!("cannot write {}: {e}", path.display()),
        ));
    }
    drop(f);
    // Re-check right before rename so a concurrent symlink swap is rejected.
    if let Ok(meta) = std::fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() || !meta.is_file() {
            let _ = std::fs::remove_file(&tmp);
            return Err(RpcErr::invalid(format!(
                "refusing to write through symlink or non-regular file {}",
                path.display()
            )));
        }
    }
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        RpcErr::new(
            "storage_failed",
            11,
            format!("cannot write {}: {e}", path.display()),
        )
    })?;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    Ok(())
}

fn compute_expires_at_ms(now: i64, raw: &str) -> Result<i64, RpcErr> {
    const MS_PER_DAY: i64 = 86_400_000;
    let days: i64 = raw
        .parse()
        .map_err(|_| RpcErr::invalid("expires_days must be an integer"))?;
    if days <= 0 {
        return Err(RpcErr::invalid("expires_days must be positive"));
    }
    let delta = days
        .checked_mul(MS_PER_DAY)
        .ok_or_else(|| RpcErr::invalid("expires_days is too large"))?;
    now.checked_add(delta)
        .ok_or_else(|| RpcErr::invalid("expires_days overflows timestamp"))
}

fn init_root_key(path: &Path) -> Result<Value, RpcErr> {
    let pub_path = path.with_extension("pub");
    if pub_path == path {
        return Err(RpcErr::invalid(format!(
            "root key path {} cannot end in `.pub` (would overwrite private key with public key)",
            path.display()
        )));
    }
    for candidate in [path, pub_path.as_path()] {
        if let Ok(meta) = std::fs::symlink_metadata(candidate) {
            if meta.file_type().is_symlink() {
                return Err(RpcErr::invalid(format!(
                    "refusing to write through symlink {}",
                    candidate.display()
                )));
            }
            return Err(RpcErr::conflict(format!(
                "{} already exists; refusing to overwrite",
                candidate.display()
            )));
        }
    }
    let kp = keys::generate();
    keys::save_new(path, &kp).map_err(|e| RpcErr::new("storage_failed", 11, e))?;
    let pub_text = kp.public().text();
    if let Err(e) = write_private_nofollow(&pub_path, format!("{pub_text}\n").as_bytes(), true) {
        let _ = std::fs::remove_file(path);
        return Err(e);
    }
    Ok(json!({
        "key_file": path.display().to_string(),
        "pub_file": pub_path.display().to_string(),
        "key": pub_text,
        "id": kp.public().id(),
    }))
}


pub(crate) fn epitaph_command(op: &Op, client: &mut Client) -> i32 {
    let p = &op.positionals;
    let resolve = |client: &mut Client, run| super::invoke::resolve_run(client, run);
    match (p.first().map(String::as_str), p.len()) {
        (Some("prove"), 2) => finish(
            resolve(client, &p[1]).and_then(|run| client.call("epitaph_prove", json!({"run": run}))),
            op.json,
            |d| {
                rubric(&format!("MERKLE PROOF · {}", s(d, "run")));
                row("seq", &format!("#{} of {}", d["seq"], d["count"]));
                row("leaf", s(d, "leaf_hash"));
                row("merkle_root", s(d, "merkle_root"));
                row("steps", &format!("{}", d["proof"].as_array().map(Vec::len).unwrap_or(0)));
            },
        ),
        (Some("export"), 4) => {
            let (Ok(from), Ok(to)) = (p[1].parse::<i64>(), p[2].parse::<i64>()) else {
                return finish(Err(RpcErr::syntax("use: epitaph export FROM TO FILE")), op.json, |_| {});
            };
            let res = client.call("epitaph_export", json!({"from": from, "to": to})).and_then(|d| {
                let body = serde_json::to_string_pretty(&d).unwrap();
                write_private_nofollow(Path::new(&p[3]), body.as_bytes(), false)?;
                Ok(json!({"file": p[3], "count": d["epitaphs"].as_array().map(Vec::len)}))
            });
            finish(res, op.json, |d| println!("Wrote {} to {}.", count(d["count"].as_u64().unwrap_or(0), "epitaph", "epitaphs"), s(d, "file")))
        }
        (Some(run), 3) if p[1] == "reveal" => finish(
            resolve(client, run).and_then(|run| client.call("epitaph_reveal", json!({"run": run, "part": p[2]}))),
            op.json,
            |d| println!("{}", serde_json::to_string_pretty(d).unwrap()),
        ),
        (Some(run), 1) => finish(resolve(client, run).and_then(|run| client.call("epitaph_get", json!({"run": run}))), op.json, |d| {
            let body: Value = serde_json::from_str(s(d, "body")).unwrap_or_default();
            let link: Value = serde_json::from_str(s(d, "link")).unwrap_or_default();
            rubric(&format!(
                "EPITAPH · {} v{} · {}",
                s(&body["ritual"], "name"),
                body["ritual"]["version"],
                s(&body, "outcome")
            ));
            let by = match s(&body, "caller") {
                "" => "the owner".to_string(),
                other => other.to_string(),
            };
            row("run", &format!("{}   by {by}", s(&body, "run")));
            row("chain", &format!("#{}   after {}", d["seq"], short(s(&link, "prev"))));
            let events = body["fingerprints"]["events"]["count"].as_u64().unwrap_or(0);
            let children = body["children"].as_array().map(Vec::len).unwrap_or(0);
            row("contents", &format!("inputs, result and {}. {}. Fingerprints only.", count(events, "event", "events"), count(children as u64, "child run", "child runs")));
            let key = keys::PublicKey::parse(s(d, "core_key")).map(|k| k.id()).unwrap_or_default();
            let mark = if d["verifies"] == true { paint(Ink::Verdigris, "✓ verifies") } else { paint(Ink::Rubric, "✕ does not verify") };
            row("signed by", &format!("{}   {mark}", short(&key)));
            print_seal(s(d, "hash"), "              ");
        }),
        _ => finish(
            Err(RpcErr::syntax("use: epitaph RUN | epitaph RUN reveal PART | epitaph prove RUN | epitaph verify FILE | epitaph export FROM TO FILE")),
            op.json,
            |_| {},
        ),
    }
}

pub(crate) fn chain_command(op: &Op, client: &mut Client) -> i32 {
    let marking = match op.positionals.as_slice() {
        [] => false,
        [m] if m == "mark" => true,
        _ => return finish(Err(RpcErr::syntax("use: chain | chain mark")), op.json, |_| {}),
    };
    finish(client.call("chain_head", json!({})), op.json, |d| {
        if d["seq"] == 0 {
            println!("{}", paint(Ink::Dim, "The chain is empty: no run has ended since epitaphs began."));
            return;
        }
        if marking {
            println!("{}  {}", s(d, "mark"), paint(Ink::Dim, &crate::util::now_iso()));
            println!("{}", paint(Ink::Dim, "  Paste this anywhere other people can see it: an email, a chat, a notebook."));
            return;
        }
        rubric("CHAIN · this core");
        row("head", &format!("#{}", d["seq"]));
        row("hash", &keys::grouped(s(d, "hash")));
        print_seal(s(d, "hash"), "              ");
    })
}

pub(crate) fn witness_command(op: &Op, client: &mut Client) -> i32 {
    let p = &op.positionals;
    match (p.first().map(String::as_str), p.len()) {
        (Some("accept"), 2) => match &op.key {
            Some(k) => finish(client.call("witness_accept", json!({"name": p[1], "key": k})), op.json, |d| {
                rubric(&format!("WARD · {}", s(d, "name")));
                show_fingerprint(s(d, "id"));
                println!("{}", paint(Ink::Gold, COMPARE));
            }),
            None => finish(Err::<Value, _>(crate::syntax_at(1, "give the ward core's key: witness accept NAME key ed25519:…")), op.json, |_| {}),
        },
        (Some("list"), 1) => finish(client.call("witness_list", json!({})), op.json, |d| {
            let list = d.as_array().cloned().unwrap_or_default();
            if list.is_empty() {
                println!("{}", paint(Ink::Dim, "This core witnesses no one. To admit a core, run `summonr witness accept NAME key K`."));
            }
            for w in list {
                let held = if w["seq"] == 0 { "not yet witnessed".to_string() } else { format!("witnessed through #{} {}", w["seq"], fmt_ago(w["time"].as_i64().unwrap_or(0))) };
                let forks = match w["forks"].as_i64().unwrap_or(0) {
                    0 => String::new(),
                    n => paint(Ink::Rubric, &format!("  {}: this ward offered a rewritten history", count(n as u64, "fork", "forks"))),
                };
                println!("  {} {}{forks}", bold(Ink::Bone, s(&w, "name")), paint(Ink::Dim, &held));
            }
        }),
        (Some("drop"), 2) => finish(client.call("witness_drop", json!({"name": p[1]})), op.json, |d| println!("ward {} dropped", s(d, "name"))),
        (Some("tsa"), 2) => finish(client.call("witness_tsa", json!({"url": p[1]})), op.json, |d| {
            println!("{} {} timestamped head #{}", paint(Ink::Verdigris, "✓"), s(d, "url"), d["seq"]);
        }),
        (Some("compare"), n) if n >= 1 => {
            let peers: Vec<&str> = p[1..].iter().map(String::as_str).collect();
            let args = if peers.is_empty() {
                json!({"live": op.live})
            } else {
                json!({"peers": peers, "live": op.live})
            };
            let res = client.call("witness_compare", args);
            match res {
                Err(e) => finish(Err(e), op.json, |_| {}),
                Ok(d) => {
                    let no_witnesses = d["witnesses"].as_u64() == Some(0);
                    let ok = d["ok"] == true;
                    if no_witnesses {
                        if op.json {
                            let err = RpcErr::new("no_witnesses", 13, "no witnesses to compare").with(d);
                            let code = finish(Err(err), true, |_| {});
                            if code != 0 { code } else { 13 }
                        } else {
                            println!("{} no witnesses to compare", paint(Ink::Gold, "?"));
                            13
                        }
                    } else if ok {
                        finish(Ok(d), op.json, |_| {
                            println!("{} witnesses agree (no split views detected)", paint(Ink::Verdigris, "✓"));
                        })
                    } else if op.json {
                        let (err_code, msg) = witness_compare_error(&d);
                        let err = RpcErr::new(err_code, 15, msg).with(d);
                        let code = finish(Err(err), true, |_| {});
                        if code != 0 { code } else { 15 }
                    } else {
                        println!(
                            "{} witness comparison failed (split_view={}, truncated={}, invalid={})",
                            paint(Ink::Rubric, "✕"),
                            d["split_view"],
                            d["truncated"],
                            d["invalid"],
                        );
                        for c in d["conflicts"].as_array().into_iter().flatten() {
                            match c["reason"].as_str() {
                                Some("local_behind") => println!(
                                    "  local chain behind witness {} (local #{}, witnessed #{})",
                                    s(c, "b"),
                                    c["local_seq"],
                                    c["witnessed_seq"],
                                ),
                                Some("local_missing") => println!(
                                    "  local chain missing epitaph #{} witnessed by {} (local head #{})",
                                    c["witnessed_seq"],
                                    s(c, "b"),
                                    c["local_seq"],
                                ),
                                _ => println!(
                                    "  #{} {} ({}) vs {} ({})",
                                    c["seq"],
                                    c["a"],
                                    c["hash_a"],
                                    c["b"],
                                    c["hash_b"],
                                ),
                            }
                        }
                        15
                    }
                }
            }
        }
        (Some(peer), 1) => finish(client.call("witness_to", json!({"peer": peer})), op.json, |d| {
            println!("{} {} witnessed head #{}", paint(Ink::Verdigris, "✓"), s(d, "peer"), d["seq"]);
        }),
        _ => finish(
            Err::<Value, _>(RpcErr::syntax("use: witness PEER | witness accept NAME key K | witness list | witness drop NAME | witness tsa URL | witness compare [PEER...] [--live]")),
            op.json,
            |_| {},
        ),
    }
}

fn witness_compare_error(d: &Value) -> (&'static str, String) {
    if let Some(c) = d["conflicts"]
        .as_array()
        .and_then(|arr| arr.iter().find(|c| matches!(c["reason"].as_str(), Some("local_behind" | "local_missing"))))
    {
        let peer = s(c, "b");
        let local_seq = c["local_seq"].as_i64().unwrap_or(0);
        let witnessed_seq = c["witnessed_seq"].as_i64().unwrap_or(0);
        let msg = if c["reason"] == "local_behind" {
            format!("local chain head #{local_seq} is behind witness `{peer}` (#{witnessed_seq})")
        } else {
            format!("local chain is missing epitaph #{witnessed_seq} witnessed by `{peer}` (local head #{local_seq})")
        };
        return ("chain_truncated", msg);
    }
    if d["split_view"] == true {
        return ("split_view", "witness split view detected".into());
    }
    ("witness_invalid", "witness signature verification failed".into())
}

/// The key a file must verify against: `key K`, or this core's own key or a
/// pinned peer's, never one the file merely claims.
pub(crate) fn trusted_key(op: &Op, client: &mut Client, claimed: &str) -> Result<keys::PublicKey, RpcErr> {
    if let Some(k) = &op.key {
        return keys::PublicKey::parse(k).map_err(RpcErr::invalid);
    }
    let me = client.call("identity", json!({}))?;
    let peers = client.call("peer_list", json!({}))?;
    let pinned = std::iter::once(me["key"].clone()).chain(peers.as_array().into_iter().flatten().map(|p| p["key"].clone()));
    if pinned.into_iter().any(|k| k.as_str() == Some(claimed)) {
        return keys::PublicKey::parse(claimed).map_err(RpcErr::invalid);
    }
    Err(RpcErr::invalid("this file is from a core you haven't pinned; give its key: verify FILE key ed25519:…"))
}

pub(crate) fn verify_command(op: &Op, client: &mut Client) -> i32 {
    let p = &op.positionals;
    let failed = |why: String, json: bool| -> i32 {
        finish(Err::<Value, _>(RpcErr::new("verification_failed", 15, why)), json, |_| {})
    };
    // This core's own chain, optionally checking a mark.
    if p.is_empty() || (p.len() == 1 && p[0].starts_with("summonr-mark:")) {
        let mut args = json!({});
        if let Some(m) = p.first() {
            args["mark"] = json!(m);
        }
        if let Some(ca) = &op.tsa_ca {
            args["tsa_ca"] = json!(ca);
        }
        let res = client.call("chain_verify", args);
        return finish_with_exit(
            res,
            op.json,
            |d| if d["ok"] == true { 0 } else { 15 },
            |d| {
                match &d["problem"] {
                    Value::Null if d["ok"] != true => println!("{} Verification failed. Unexplained missing records: {}", paint(Ink::Rubric, "✕"), d["unexplained_missing"]),
                    Value::Null => println!("{} Verified {}.", paint(Ink::Verdigris, "✓"), count(d["checked"].as_u64().unwrap_or(0), "epitaph", "epitaphs")),
                    pr => println!("{} epitaph {}: {}", paint(Ink::Rubric, "✕"), pr["seq"], s(pr, "reason")),
                }
                for run in d["not_checkable"].as_array().into_iter().flatten() {
                    println!("  {} {}: its elegy is gone, so its contents can't be re-checked", paint(Ink::Gold, "?"), run.as_str().unwrap_or(""));
                }
                match (&d["mark"]["added_since"], d["mark"]["error"].as_str()) {
                    (Value::Number(n), _) => println!("{} The chain still contains this mark. {} added since.", paint(Ink::Verdigris, "✓"), count(n.as_u64().unwrap_or(0), "epitaph", "epitaphs")),
                    (_, Some(e)) => println!("{} {e}", paint(Ink::Rubric, "✕")),
                    _ => {}
                }
                for w in d["witnesses"].as_array().into_iter().flatten() {
                    println!("  witness {}: last countersigned #{} {}", s(w, "peer"), w["seq"], fmt_ago(w["time"].as_i64().unwrap_or(0)));
                    if w["valid"] == false {
                        println!("    {} countersignature does not verify under the pinned witness key", paint(Ink::Rubric, "✕"));
                    }
                    if w["matches"] == false {
                        println!("    {} it countersigned a different epitaph #{}: this history was rewritten after it was witnessed", paint(Ink::Rubric, "✕"), w["seq"]);
                    }
                }
                for t in d["timestamps"].as_array().into_iter().flatten() {
                    println!("  timestamp #{} from {}: {}", t["seq"], s(t, "url"), s(t, "verdict"));
                    if t["matches"] == false {
                        println!("    {} it timestamped a different epitaph #{}: this history was rewritten after it was timestamped", paint(Ink::Rubric, "✕"), t["seq"]);
                    }
                }
            },
        );
    }
    // A file: an export (optionally with a mark) or a reveal.
    if !std::path::Path::new(&p[0]).exists() && (p[0].starts_with("s-") || p[0].starts_with("p-")) {
        return finish(
            Err::<Value, _>(RpcErr::invalid(format!(
                "`{}` looks like a run or petition ID; `verify` checks a receipt file or chain mark (`summonr-mark:…`). Run `summonr verify` with no arguments to verify the full chain, or `summonr receipt {}` to inspect a run's receipt.",
                p[0], p[0]
            ))),
            op.json,
            |_| {},
        );
    }
    let file: Value = match read_json_file(&p[0], false) {
        Ok(v) => v,
        Err(e) => return finish(Err::<Value, _>(e), op.json, |_| {}),
    };
    if file["kind"] == "pact-thread" {
        let path = resolve_path(&p[0]);
        let res = client.call("pact_verify", json!({"file": path, "key": op.key}));
        return finish_with_exit(
            res,
            op.json,
            |d| if d["ok"] == true { 0 } else { 15 },
            |d| {
                if d["ok"] == true {
                    println!("{} Pact thread verified: {}, {}, {} checked.", paint(Ink::Verdigris, "✓"), count(d["entries"].as_u64().unwrap_or(0), "entry", "entries"), count(d["calls"].as_u64().unwrap_or(0), "call", "calls"), count(d["epitaphs_checked"].as_u64().unwrap_or(0), "delivery epitaph", "delivery epitaphs"));
                } else if let Some(f) = d["forks"].as_array().filter(|f| !f.is_empty()) {
                    println!("{} {}: a core signed two different entries on the same previous entry — signed evidence that it equivocated", paint(Ink::Rubric, "✕"), count(f.len() as u64, "fork", "forks"));
                } else {
                    println!("{} entry {}: {}", paint(Ink::Rubric, "✕"), d["problem"]["entry"], s(&d["problem"], "reason"));
                }
            },
        );
    }
    if file.get("reveal").is_some() {
        let e = &file["epitaph"];
        let key = match trusted_key(op, client, s(e, "core_key")) {
            Ok(k) => k,
            Err(err) => return finish(Err::<Value, _>(err), op.json, |_| {}),
        };
        let checked = epitaph::check_link(s(e, "link"), s(e, "sig"), &key)
            .and_then(|l| epitaph::check_body(&l, s(e, "body")))
            .and_then(|b| epitaph::verify_reveal(&b, &file["reveal"]));
        return match checked {
            Ok(()) => finish(Ok(json!({"ok": true})), op.json, |_| {
                println!("{} {} of {} matches its epitaph", paint(Ink::Verdigris, "✓"), s(&file["reveal"], "part"), s(&file["reveal"], "run"));
            }),
            Err(why) => failed(why, op.json),
        };
    }
    let key = match trusted_key(op, client, s(&file, "core_key")) {
        Ok(k) => k,
        Err(err) => return finish(Err::<Value, _>(err), op.json, |_| {}),
    };
    match epitaph::verify_export(&file, &key) {
        Err((seq, why)) => failed(format!("epitaph {seq}: {why}"), op.json),
        Ok(last) => match p.get(1) {
            None => finish(Ok(json!({"ok": true, "last": last})), op.json, |_| {
                println!("{} the exported chain verifies through #{last}", paint(Ink::Verdigris, "✓"));
            }),
            Some(m) => match epitaph::parse_mark(m).ok_or("not a chain mark".to_string()).and_then(|mk| epitaph::verify_mark_with_key(&file, &mk, &key)) {
                Ok(n) => finish(Ok(json!({"ok": true, "added_since": n})), op.json, |_| {
                    println!("{} The chain still contains this mark. {} added since.", paint(Ink::Verdigris, "✓"), count(n as u64, "epitaph", "epitaphs"));
                }),
                Err(why) => failed(why, op.json),
            },
        },
    }
}

/// The full fingerprint for comparing by eye, with its seal on a terminal.
pub(crate) fn show_fingerprint(id: &str) {
    row("fingerprint", &keys::grouped(id));
    print_seal(id, "              ");
}

const COMPARE: &str = "Compare this fingerprint with the other device before relying on it.";

pub(crate) fn familiar_command(op: &Op, client: &mut Client) -> i32 {
    let p = &op.positionals;
    let name = p.get(1).cloned().unwrap_or_default();
    let res = match (p.first().map(String::as_str), p.len()) {
        (None | Some("list"), 0 | 1) => {
            return finish(client.call("familiar_list", json!({})), op.json, |d| {
                let list = d.as_array().cloned().unwrap_or_default();
                if list.is_empty() {
                    println!("{}", paint(Ink::Dim, "No familiars. To create one, run `summonr familiar new NAME`."));
                }
                for x in list {
                    let state = if x["revoked"].is_null() { "" } else { " (revoked)" };
                    println!("  {} {}{}", bold(Ink::Bone, s(&x, "name")), paint(Ink::Dim, s(&x, "kind")), paint(Ink::Rubric, state));
                    println!("      {}", paint(Ink::Dim, &keys::grouped(s(&x, "id"))));
                    print_seal(s(&x, "id"), "      ");
                    println!("      allowed: {}", x["allowed"].as_array().map(|a| a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", ")).filter(|s| !s.is_empty()).unwrap_or_else(|| "nothing".into()));
                }
            });
        }
        (Some("new"), 2) => client.call("familiar_new", json!({"name": name})),
        (Some("add"), 2) => match &op.key {
            Some(k) => client.call("familiar_add", json!({"name": name, "key": k})),
            None => Err(crate::syntax_at(1, "give the public key: familiar add NAME key ed25519:…")),
        },
        (Some("register-grant"), 2) => read_json_file(&p[1], true).and_then(|grant| {
            let mut args = json!({"grant": grant});
            if let Some(k) = &op.key {
                args["root_key"] = json!(k);
            }
            client.call("familiar_register_grant", args)
        }),
        (Some(verb @ ("allow" | "disallow" | "withdraw")), n)
            if n >= 3 || (n == 2 && (op.pact.is_some() || op.attune.is_some())) =>
        {
            let mut params = json!({
                "name": name, "rituals": &p[2..], "pacts": op.pact.iter().collect::<Vec<_>>(),
            });
            if let Some(provider) = &op.attune {
                params["providers"] = json!([provider]);
            }
            client.call(if verb == "allow" { "familiar_allow" } else { "familiar_disallow" }, params)
        }
        (Some("revoke"), 2) => client.call("familiar_revoke", json!({"name": name})),
        _ => Err(RpcErr::syntax(
            "use: familiar [list] | new NAME | add NAME key K | allow NAME RITUAL... | withdraw NAME RITUAL... | allow NAME attuning PROVIDER | withdraw NAME attuning PROVIDER | revoke NAME",
        )),
    };
    let verb = p.first().cloned().unwrap_or_default();
    finish(res, op.json, |d| match verb.as_str() {
        "new" => {
            rubric(&format!("FAMILIAR · {}", s(d, "name")));
            row("key", s(d, "key"));
            show_fingerprint(s(d, "id"));
            row("key file", s(d, "key_file"));
            println!("{}", paint(Ink::Dim, "It may call nothing yet: summonr familiar allow NAME RITUAL..."));
        }
        "add" => {
            rubric(&format!("FAMILIAR · {} (remote)", s(d, "name")));
            show_fingerprint(s(d, "id"));
            println!("{}", paint(Ink::Gold, COMPARE));
        }
        "register-grant" => {
            rubric(&format!("FAMILIAR · {} (delegated)", s(d, "name")));
            row("root", s(d, "root_key_id"));
            row("allowed", &d["allowed"].to_string());
        }
        "allow" | "disallow" | "withdraw" => println!("{} may call: {}", s(d, "name"), d["allowed"]),
        _ => println!("{} revoked; its next request will be refused.", s(d, "name")),
    })
}

pub(crate) fn peer_command(op: &Op, client: &mut Client) -> i32 {
    let p = &op.positionals;
    let name = p.get(1).cloned().unwrap_or_default();
    let res = match (p.first().map(String::as_str), p.len()) {
        (None | Some("list"), 0 | 1) => {
            return finish(client.call("peer_list", json!({})), op.json, |d| {
                let list = d.as_array().cloned().unwrap_or_default();
                if list.is_empty() {
                    println!("{}", paint(Ink::Dim, "No peers pinned."));
                }
                for x in list {
                    println!("  {} {}", bold(Ink::Bone, s(&x, "name")), s(&x, "url"));
                    println!("      {}", paint(Ink::Dim, &keys::grouped(s(&x, "id"))));
                }
            });
        }
        (Some("add"), 2) => match (&op.url, &op.key) {
            (Some(u), Some(k)) => client.call("peer_add", json!({"name": name, "url": u, "key": k})),
            _ => Err(crate::syntax_at(1, "give both: peer add NAME url URL key ed25519:…")),
        },
        (Some("remove"), 2) => client.call("peer_remove", json!({"name": name})),
        _ => Err(RpcErr::syntax("use: peer [list] | add NAME url URL key K | remove NAME")),
    };
    let adding = p.first().map(String::as_str) == Some("add");
    finish(res, op.json, |d| {
        if adding {
            rubric(&format!("PEER · {} at {}", s(d, "name"), s(d, "url")));
            show_fingerprint(s(d, "id"));
            println!("{}", paint(Ink::Gold, COMPARE));
        } else {
            println!("peer {} removed", s(d, "name"));
        }
    })
}


pub(crate) fn epitaph_verify_command(op: &Op) -> i32 {
    let res = (|| -> Result<Value, RpcErr> {
        let path = op
            .positionals
            .get(1)
            .ok_or_else(|| crate::syntax_at(1, "use: epitaph verify FILE (or `-` for stdin)"))?;
        let data = read_json_file(path, true)?;
        let leaf_hash = data["leaf_hash"]
            .as_str()
            .ok_or_else(|| RpcErr::invalid("proof JSON missing `leaf_hash`"))?;
        let root = data["merkle_root"]
            .as_str()
            .ok_or_else(|| RpcErr::invalid("proof JSON missing `merkle_root`"))?;
        let proof: Vec<epitaph::MerkleStep> = serde_json::from_value(data["proof"].clone())
            .map_err(|e| RpcErr::invalid(format!("invalid `proof` array: {e}")))?;
        let ok = epitaph::verify_merkle_proof(leaf_hash, root, &proof);
        if !ok {
            return Err(RpcErr::new(
                "verification_failed",
                15,
                "Merkle inclusion proof does not match merkle_root",
            )
            .with(json!({"ok": false, "leaf_hash": leaf_hash, "merkle_root": root})));
        }
        Ok(json!({
            "ok": true,
            "run": data["run"],
            "seq": data["seq"],
            "leaf_hash": leaf_hash,
            "merkle_root": root,
            "steps": proof.len(),
        }))
    })();
    finish(res, op.json, |d| {
        println!(
            "{} Merkle proof verified for {} (#{}, {})",
            paint(Ink::Verdigris, "✓"),
            s(d, "run"),
            d["seq"],
            count(d["steps"].as_u64().unwrap_or(0), "step", "steps")
        );
    })
}

pub(crate) fn key_command(op: &Op) -> i32 {
    let p = &op.positionals;
    let res = match (p.first().map(String::as_str), p.len()) {
        (Some("new"), 2) => (|| -> Result<Value, RpcErr> {
            let path = Path::new(&p[1]);
            if let Ok(meta) = std::fs::symlink_metadata(path) {
                if meta.file_type().is_symlink() {
                    return Err(RpcErr::invalid(format!(
                        "refusing to write through symlink {}",
                        path.display()
                    )));
                }
                return Err(RpcErr::conflict(format!(
                    "{} already exists; refusing to overwrite",
                    path.display()
                )));
            }
            let kp = keys::generate();
            keys::save_new(path, &kp)
                .map_err(|e| RpcErr::new("storage_failed", 11, e))?;
            let pub_text = kp.public().text();
            let id = kp.public().id();
            Ok(json!({
                "key_file": p[1],
                "key": pub_text,
                "id": id,
                "fingerprint": keys::grouped(&id),
            }))
        })(),
        (Some("init-root"), 2) => init_root_key(Path::new(&p[1])),
        (Some("sign-grant"), 4) => (|| -> Result<Value, RpcErr> {
            let root_kp = keys::load(Path::new(&p[1]))
                .map_err(|e| RpcErr::invalid(format!("cannot load root key {}: {e}", p[1])))?;
            let familiar_name = p[2].clone();
            let familiar_pub = keys::PublicKey::parse(&p[3]).map_err(RpcErr::invalid)?;
            let split_list = |key: &str| -> Vec<String> {
                op.args
                    .get(key)
                    .map(|v| {
                        v.split(',')
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(String::from)
                            .collect()
                    })
                    .unwrap_or_default()
            };
            let rituals = split_list("rituals");
            let pacts = split_list("pacts");
            let now = now_ms();
            let expires_at_ms = match op.args.get("expires_days") {
                Some(raw) => Some(compute_expires_at_ms(now, raw)?),
                None => None,
            };
            let grant = keys::FamiliarGrant::sign(
                &root_kp,
                familiar_name,
                &familiar_pub,
                rituals,
                pacts,
                now,
                expires_at_ms,
            );
            let val = serde_json::to_value(&grant).map_err(|e| RpcErr::invalid(e.to_string()))?;
            if let Some(out) = op.args.get("out") {
                let body = serde_json::to_string_pretty(&val).unwrap();
                write_private_nofollow(Path::new(out), body.as_bytes(), false)?;
            }
            Ok(val)
        })(),
        _ => Err(RpcErr::syntax(
            "use: key new FILE | key init-root FILE | key sign-grant ROOT_KEY FAMILIAR PUBKEY [given rituals=a,b pacts=p expires_days=30 out=grant.json]",
        )),
    };
    finish(res, op.json, |d| {
        if d.get("fingerprint").is_some() {
            rubric("KEY");
            row("key file", s(d, "key_file"));
            row("public key", s(d, "key"));
            row("fingerprint", s(d, "fingerprint"));
        } else if d.get("key_file").is_some() {
            rubric("ROOT KEY");
            row("key file", s(d, "key_file"));
            row("pub file", s(d, "pub_file"));
            row("public key", s(d, "key"));
            row("id", s(d, "id"));
        } else {
            println!("{}", serde_json::to_string_pretty(d).unwrap_or_default());
        }
    })
}

pub(crate) fn dataset_command(op: &Op, client: &mut Client) -> i32 {
    if !op.fingerprints_only {
        crate::note_warning(
            "this dataset may contain file, mail and web contents the rituals read. Review it before sharing it.".into(),
            op.json,
        );
    }
    let file = std::path::Path::new(&op.positionals[0]);
    let result = std::path::absolute(file)
        .map_err(|e| RpcErr::invalid(format!("cannot resolve output path: {e}")))
        .and_then(|file| client.call("dataset_export", json!({
            "file":file, "ritual":op.dataset_ritual, "since":op.since,
            "until":op.dataset_until, "outcome":op.dataset_outcome,
            "replace":op.replace, "fingerprints_only":op.fingerprints_only,
            "r_core":op.r_core,
        })));
    finish(result, op.json, |d| {
        println!("Exported {} to {}.", count(d["lines"].as_u64().unwrap_or(0), "record", "records"), s(d, "file"));
    })
}

pub(crate) fn audit_command(op: &Op, client: &mut Client) -> i32 {
    let p = &op.positionals;
    let arg = |i: usize| p.get(i).cloned().unwrap_or_default();
    let sub = p.first().map(String::as_str).unwrap_or("list");
    if sub == "prune" {
        crate::note_warning("Export first with summonr dataset export if you want this data.".into(), op.json);
    }
    let res = match (sub, p.len()) {
        ("list", 0 | 1) => client.call("audit_list", json!({})),
        ("verify", 1) => client.call("audit_verify", json!({})),
        ("export", 1 | 2) => {
            let from_ms = op.args.get("from").and_then(|v| v.parse::<i64>().ok());
            let to_ms = op.args.get("to").and_then(|v| v.parse::<i64>().ok());
            let file = if p.len() == 2 { Some(resolve_path(&arg(1))) } else { None };
            client.call(
                "audit_export",
                json!({
                    "file": file,
                    "format": op.format,
                    "from_ms": from_ms,
                    "to_ms": to_ms,
                }),
            )
        }
        ("verify-bundle", 2) => {
            let key_res = match &op.key {
                Some(k) => keys::PublicKey::parse(k).map_err(RpcErr::invalid),
                None => client.call("identity", json!({})).and_then(|me| {
                    keys::PublicKey::parse(me["key"].as_str().unwrap_or("")).map_err(RpcErr::invalid)
                }),
            };
            key_res.and_then(|pk| summonr_core::core::audit::verify_evidence_bundle(&resolve_path(&arg(1)), &pk))
        }
        ("prune", 1) => match op.args.get("days") {
            Some(days) => days.parse::<u64>()
                .map_err(|_| RpcErr::invalid("retention days must be a non-negative integer"))
                .and_then(|days| client.call("audit_prune", json!({"days": days, "dry_run": op.dry_run}))),
            None => Err(crate::syntax_at(1, "give retention days: audit prune given days=30 [--dry-run]")),
        },
        _ => Err(RpcErr::syntax(
            "use: audit [list | verify | export [FILE] [--format json|ndjson] [given from=MS to=MS] | verify-bundle FILE [key K] | prune given days=N [--dry-run]]",
        )),
    };
    finish_with_exit(
        res,
        op.json,
        |d| if sub == "verify" && d["ok"] != true { 15 } else { 0 },
        |d| match sub {
            "verify" => {
                if d["ok"] == true {
                    println!(
                        "{} audit_log verified ({}, head {})",
                        paint(Ink::Verdigris, "✓"),
                        count(d["checked"].as_u64().unwrap_or(0), "entry", "entries"),
                        short(s(d, "head"))
                    );
                } else {
                    println!(
                        "{} audit_log FAILED at seq {}: {}",
                        paint(Ink::Rubric, "✕"),
                        d["problem"]["seq"],
                        s(&d["problem"], "reason")
                    );
                }
            }
            "verify-bundle" => {
                println!(
                    "{} evidence bundle verified ({}, {}, merkle {})",
                    paint(Ink::Verdigris, "✓"),
                    count(d["audit_entries"].as_u64().unwrap_or(0), "audit entry", "audit entries"),
                    count(d["epitaphs"].as_u64().unwrap_or(0), "epitaph", "epitaphs"),
                    short(s(d, "epitaph_merkle_root"))
                );
            }
            "export" => {
                if let Some(nd) = d["ndjson"].as_str() {
                    print!("{nd}");
                } else if d["file"].is_string() {
                    println!(
                        "Exported evidence bundle to {} ({}, {}, hash {})",
                        bold(Ink::Bone, s(d, "file")),
                        count(d["audit_entries"].as_u64().unwrap_or(0), "audit entry", "audit entries"),
                        count(d["epitaphs"].as_u64().unwrap_or(0), "epitaph", "epitaphs"),
                        short(s(d, "bundle_hash"))
                    );
                } else {
                    println!("{}", serde_json::to_string_pretty(d).unwrap_or_default());
                }
            }
            "prune" => {
                if d["dry_run"] == true {
                    println!("Dry run: would prune {}.", count(d["would_prune"].as_u64().unwrap_or(0), "ended summon", "ended summons"));
                } else {
                    println!("Pruned {}. Epitaph chain preserved.", count(d["pruned"].as_u64().unwrap_or(0), "ended summon", "ended summons"));
                }
            }
            _ => {
                let items = d.as_array().cloned().unwrap_or_default();
                if items.is_empty() {
                    println!("{}", paint(Ink::Dim, "No audit entries."));
                }
                for e in items {
                    println!(
                        "  #{} {} {} {} ({}) [{}] {}",
                        e["seq"],
                        bold(Ink::Bone, s(&e, "action")),
                        s(&e, "target"),
                        paint(Ink::Dim, s(&e, "actor")),
                        s(&e, "outcome"),
                        short(s(&e, "hash")),
                        fmt_ago(e["ts"].as_i64().unwrap_or(0))
                    );
                }
            }
        },
    )
}

pub(crate) fn operator_command(op: &Op, client: &mut Client) -> i32 {
    let p = &op.positionals;
    let arg = |i: usize| p.get(i).cloned().unwrap_or_default();
    let usage = "use: operator list | new NAME --template T [--parent P] | add NAME --template T --key K [--parent P] | revoke NAME\n  templates: admin, author, policy_author, agent_runner, security_admin, reviewer, auditor, summoner, member";
    let res = match (p.first().map(String::as_str), p.len()) {
        (None | Some("list"), 0 | 1) => client.call("operator_list", json!({})),
        (Some("new"), 2) => match &op.template {
            Some(tpl) => {
                let mut req = json!({"name": arg(1), "template": tpl});
                if let Some(parent) = &op.parent {
                    req["parent"] = json!(parent);
                }
                client.call("operator_new", req)
            }
            None => Err(crate::syntax_at(
                1,
                "give a template: operator new NAME --template T [--parent P]",
            )),
        },
        (Some("add"), 2) => match (&op.template, &op.key) {
            (Some(tpl), Some(k)) => {
                let mut req = json!({"name": arg(1), "template": tpl, "key": k});
                if let Some(parent) = &op.parent {
                    req["parent"] = json!(parent);
                }
                client.call("operator_add", req)
            }
            (None, _) => Err(crate::syntax_at(
                1,
                "give a template: operator add NAME --template T --key ed25519:…",
            )),
            (_, None) => Err(crate::syntax_at(
                1,
                "give the operator's public key: operator add NAME --template T --key ed25519:…",
            )),
        },
        (Some("revoke"), 2) => client.call("operator_revoke", json!({"name": arg(1)})),
        _ => Err(RpcErr::syntax(usage)),
    };
    let verb = p.first().cloned().unwrap_or_else(|| "list".into());
    finish(res, op.json, |d| match verb.as_str() {
        "list" => {
            let items = d.as_array().cloned().unwrap_or_default();
            if items.is_empty() {
                println!(
                    "{}",
                    paint(
                        Ink::Dim,
                        "No operators registered. To create one, run `summonr operator new alice --template author`."
                    )
                );
            }
            for o in items {
                let state = if o["revoked"].is_i64() {
                    paint(Ink::Rubric, "revoked")
                } else {
                    paint(Ink::Verdigris, "active")
                };
                println!(
                    "  {} [{}] {} {}",
                    bold(Ink::Bone, s(&o, "name")),
                    paint(Ink::Gold, s(&o, "template")),
                    state,
                    paint(Ink::Dim, &short(s(&o, "id")))
                );
            }
        }
        "new" => {
            rubric(&format!("OPERATOR · {} ({})", s(d, "name"), s(d, "template")));
            row("parent", s(d, "parent"));
            row("key file", s(d, "key_file"));
            row("public key", s(d, "key"));
            row("id", s(d, "id"));
        }
        _ => println!("{}", serde_json::to_string_pretty(d).unwrap_or_default()),
    })
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ScopeFileDoc {
    #[serde(default)]
    rituals: Option<Vec<String>>,
    #[serde(default)]
    grants: Option<Vec<summonr_authority::scope::GrantPattern>>,
    #[serde(default)]
    rpc: Option<Vec<String>>,
    #[serde(default)]
    pacts: Option<Vec<String>>,
    #[serde(default)]
    providers: Option<Vec<String>>,
    #[serde(default)]
    paths: Option<Vec<String>>,
    #[serde(default)]
    op_effect: Option<String>,
    #[serde(default)]
    scope: Option<summonr_authority::scope::Scope>,
    #[serde(default)]
    local_scope: Option<summonr_authority::scope::LocalScope>,
}

pub(crate) fn scope_command(op: &Op, client: &mut Client) -> i32 {
    let p = &op.positionals;
    let usage = "use: scope show PRINCIPAL [--effective] | scope set PRINCIPAL FILE";
    let res = match (p.first().map(String::as_str), p.len()) {
        (Some("show"), 2) => client.call(
            "scope_show",
            json!({"principal": p[1], "effective": op.effective}),
        ),
        (Some("set"), 3) => (|| -> Result<Value, RpcErr> {
            let raw = super::output::read_regular_file_to_string(
                &p[2],
                super::output::MAX_CLI_FILE_BYTES,
            )?;
            let doc: ScopeFileDoc = serde_yaml::from_str(&raw)
                .map_err(|e| RpcErr::invalid(format!("invalid scope file {}: {e}", p[2])))?;
            let scope = if let Some(s) = doc.scope {
                Some(s)
            } else if doc.rituals.is_some() || doc.grants.is_some() || doc.rpc.is_some() {
                Some(summonr_authority::scope::Scope {
                    rituals: doc.rituals.unwrap_or_default(),
                    grants: doc.grants.unwrap_or_default(),
                    rpc: doc.rpc.unwrap_or_default(),
                })
            } else {
                None
            };
            let local_scope = if let Some(l) = doc.local_scope {
                Some(l)
            } else if doc.pacts.is_some()
                || doc.providers.is_some()
                || doc.paths.is_some()
                || doc.op_effect.is_some()
            {
                Some(summonr_authority::scope::LocalScope {
                    pacts: doc.pacts.unwrap_or_default(),
                    providers: doc.providers.unwrap_or_default(),
                    paths: doc.paths.unwrap_or_default(),
                    op_effect: doc.op_effect,
                })
            } else {
                None
            };
            let mut req = json!({"principal": p[1]});
            if let Some(s) = scope {
                req["scope"] = serde_json::to_value(s).map_err(|e| RpcErr::invalid(e.to_string()))?;
            }
            if let Some(l) = local_scope {
                req["local_scope"] =
                    serde_json::to_value(l).map_err(|e| RpcErr::invalid(e.to_string()))?;
            }
            client.call("scope_set", req)
        })(),
        _ => Err(RpcErr::syntax(usage)),
    };
    finish(res, op.json, |d| {
        println!("{}", serde_json::to_string_pretty(d).unwrap_or_default());
    })
}

pub(crate) fn owner_command(op: &Op, paths: &crate::util::Paths, client: &mut Client) -> i32 {
    let p = &op.positionals;
    let usage = "use: owner key init [--key ed25519:…]";
    let res = match (
        p.first().map(String::as_str),
        p.get(1).map(String::as_str),
        p.len(),
    ) {
        (Some("key"), Some("init"), 2) => {
            if let Some(k) = &op.key {
                client.call("owner_key_init", json!({"key": k}))
            } else {
                let key_file = paths.config.join("owner.key");
                if key_file.exists() {
                    Err(RpcErr::conflict(format!(
                        "{} already exists; pass `--key` with its public key or move it first",
                        key_file.display()
                    )))
                } else {
                    let kp = keys::generate();
                    let pubkey = kp.public();
                    match keys::save_new(&key_file, &kp) {
                        Err(e) => Err(RpcErr::new("storage_failed", 11, e)),
                        Ok(()) => match client.call("owner_key_init", json!({"key": pubkey.text()}))
                        {
                            Ok(mut v) => {
                                v["key_file"] = json!(key_file);
                                Ok(v)
                            }
                            Err(e) => {
                                let _ = std::fs::remove_file(&key_file);
                                Err(e)
                            }
                        },
                    }
                }
            }
        }
        _ => Err(RpcErr::syntax(usage)),
    };
    finish(res, op.json, |d| {
        rubric("OWNER KEY");
        if d["key_file"].is_string() {
            row("key file", s(d, "key_file"));
        }
        row("public key", s(d, "key"));
        show_fingerprint(s(d, "id"));
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn init_root_key_refuses_pub_collision_and_preserves_existing_files() {
        let dir = summonr_test_support::TempDir::new("summonr-trust-init-root");
        let colliding = dir.join("root.pub");
        let err = init_root_key(&colliding).unwrap_err();
        assert_eq!(err.exit, 2);
        assert!(err.message.contains(".pub"), "{}", err.message);
        assert!(!colliding.exists(), "colliding .pub path must not be created");

        // Valid path succeeds and creates distinct private and public files with 0600 mode.
        let key_path = dir.join("root.key");
        let out = init_root_key(&key_path).unwrap();
        let pub_path = dir.join("root.pub");
        assert_eq!(out["key_file"], key_path.display().to_string());
        assert_eq!(out["pub_file"], pub_path.display().to_string());
        assert!(keys::load(&key_path).is_ok());
        assert!(std::fs::read_to_string(&pub_path)
            .unwrap()
            .starts_with("ed25519:"));
        assert_eq!(
            std::fs::symlink_metadata(&pub_path).unwrap().permissions().mode() & 0o777,
            0o600
        );

        // Re-running on existing key or existing .pub must fail with conflict (exit 5).
        let dup = init_root_key(&key_path).unwrap_err();
        assert_eq!(dup.exit, 5);
    }

    #[test]
    fn compute_expires_at_ms_rejects_overflow_without_panicking() {
        let now = 1_700_000_000_000_i64;
        assert_eq!(
            compute_expires_at_ms(now, "1").unwrap(),
            now + 86_400_000
        );
        assert_eq!(compute_expires_at_ms(now, "0").unwrap_err().exit, 2);
        assert_eq!(compute_expires_at_ms(now, "-5").unwrap_err().exit, 2);
        // Would overflow `days * 86_400_000`.
        assert_eq!(
            compute_expires_at_ms(now, "106751991168").unwrap_err().exit,
            2
        );
        // Would overflow `now + delta`.
        assert_eq!(
            compute_expires_at_ms(i64::MAX - 10, "1").unwrap_err().exit,
            2
        );
    }

    #[test]
    fn write_private_nofollow_refuses_symlinks_and_sets_private_mode() {
        let dir = summonr_test_support::TempDir::new("summonr-trust-export");
        let victim = dir.join("victim.txt");
        std::fs::write(&victim, "untouched").unwrap();
        let live_link = dir.join("export-live.json");
        std::os::unix::fs::symlink(&victim, &live_link).unwrap();
        let dangling_link = dir.join("export-dangling.json");
        std::os::unix::fs::symlink(dir.join("missing.txt"), &dangling_link).unwrap();

        let err1 = write_private_nofollow(&live_link, b"evil", false).unwrap_err();
        assert_eq!(err1.exit, 2);
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "untouched");

        let err2 = write_private_nofollow(&dangling_link, b"evil", false).unwrap_err();
        assert_eq!(err2.exit, 2);
        assert!(!dir.join("missing.txt").exists());

        let normal = dir.join("grant.json");
        write_private_nofollow(&normal, b"{\"ok\":true}", false).unwrap();
        assert_eq!(std::fs::read_to_string(&normal).unwrap(), "{\"ok\":true}");
        assert_eq!(
            std::fs::symlink_metadata(&normal).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}
