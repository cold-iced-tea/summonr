//! Operation records: step records, effects and images for finished operations.

use super::*;

impl Run {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn record_operation_ok(
        &mut self,
        sid: &str,
        op: &str,
        tool: &str,
        effect: &str,
        args: &Value,
        preview_args: &Value,
        op_secret: Taint,
        check: Option<&reagent::Check>,
        would_hold: bool,
        fence_key: Option<&str>,
        out: Value,
        evidence: Evidence,
        scope: &mut Scope,
    ) -> Result<Value, Fail> {
        let simulated = matches!(evidence, Evidence::Simulated { .. });
        let safe_evidence = if op_secret.is_secret() {
            redact_evidence(evidence)
        } else {
            evidence
        };
        if let Some(fk) = fence_key {
            if !simulated {
                self.core.fence_complete(fk, &out, &safe_evidence);
            }
        }
        let is_cmd = op.starts_with("cmd.") && tool != "list";
        let shown = if op_secret.is_secret() {
            REDACTED_SENTINEL.to_string()
        } else {
            match (&out, tool) {
                (Value::Array(a), _) => format!("{} items", a.len()),
                _ if is_cmd => format!(
                    "exit {}, {} chars",
                    out["code"],
                    out["stdout"].as_str().map(|t| t.chars().count()).unwrap_or(0)
                ),
                (_, "read") => format!(
                    "{} chars",
                    out["text"].as_str().map(|t| t.chars().count()).unwrap_or(0)
                ),
                _ => brief(&out),
            }
        };
        let mut observation = None;
        if !simulated && effect != "pure" && (args["path"].is_string() || op.starts_with("file.")) {
            let path = std::path::Path::new(args["root"].as_str().unwrap_or(""))
                .join(args["path"].as_str().unwrap_or("."));
            let path = path
                .components()
                .collect::<std::path::PathBuf>()
                .to_string_lossy()
                .into_owned();
            let mut ledger = self.read_evidence.lock().unwrap();
            if effect == "read" {
                let digest = crate::cassette::read_digest(op, &out);
                observation = Some((path.clone(), digest.clone()));
                let require_identity = op.starts_with("file.") && digest.is_some();
                let pin = if require_identity {
                    crate::file_reagent::open_path_pin(&path)
                } else {
                    None
                };
                ledger.observe_with_pin(path, sid, digest, pin, require_identity);
            } else if op.starts_with("file.") {
                ledger.mutate(&path, sid, op, &out);
            }
        }
        let state = if simulated { "simulated" } else { "applied" };
        let text = format!("{op} {} → {shown}", brief(preview_args));
        if effect == "pure" {
            let mut ev = serde_json::to_value(&safe_evidence).expect("evidence serializes");
            if let Some(o) = ev.get_mut("observed") {
                *o = if op_secret.is_secret() {
                    Value::String(REDACTED_SENTINEL.into())
                } else {
                    digest_large(o)
                };
            }
            let mut data = json!({"step": sid, "operation": op, "arguments": digest_large(preview_args), "effect": effect, "state": state, "evidence": ev});
            if op == "data.arg_grounded" && !op_secret.is_secret() {
                data["arguments"] = args.clone();
                data["output"] = out.clone();
            }
            self.emit_light("op", text, data);
            return Ok(out);
        }
        let logged_evidence = serde_json::to_value(&safe_evidence).expect("evidence serializes");
        let mut data = json!({"step": sid, "operation": op, "arguments": preview_args, "effect": effect, "state": state, "evidence": logged_evidence});
        if let Some((path, digest)) = observation {
            data["read_path"] = json!(path);
            data["read_digest"] = if op_secret.is_secret() {
                json!(REDACTED_SENTINEL)
            } else {
                json!(digest.as_deref().unwrap_or("unpinned"))
            };
        }
        if would_hold {
            data["would_hold"] = json!(true);
        }
        if is_cmd && !simulated {
            data["code"] = out["code"].clone();
            data["stderr_tail"] = json!(crate::trial_reagent::tail_within(
                out["stderr"].as_str().unwrap_or(""),
                15,
                crate::trial_reagent::TAIL_BYTES,
            ));
        }
        self.emit("op", text, data);
        if !matches!(effect, "read" | "pure") {
            if simulated {
                if check.is_some() {
                    self.emit(
                        "check",
                        format!("{sid} check skipped: simulated"),
                        json!({"step": sid, "state": "simulated"}),
                    );
                }
            } else if check.is_some() {
                let check_text = if op_secret.is_secret() {
                    format!("{sid} verified: {REDACTED_SENTINEL}")
                } else {
                    format!(
                        "{sid} verified: {} observed {}",
                        safe_evidence.observation().map(|(by, _)| by).unwrap_or(""),
                        safe_evidence
                            .observation()
                            .map(|(_, v)| brief(v))
                            .unwrap_or_default()
                    )
                };
                self.emit("check", check_text, logged_evidence);
            }
            let record = if simulated {
                EffectRecord::Simulated {
                    step: sid.into(),
                    operation: op.into(),
                    evidence: safe_evidence,
                    would_hold,
                }
            } else {
                EffectRecord::Applied {
                    step: sid.into(),
                    operation: op.into(),
                    evidence: safe_evidence,
                }
            };
            scope.frames.last_mut().unwrap().effects.push(record);
        }
        Ok(out)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn record_operation_err(
        &mut self,
        sid: &str,
        op: &str,
        effect: &str,
        args: &Value,
        fence_key: Option<&str>,
        f: Fail,
        scope: &mut Scope,
    ) -> Result<Value, Fail> {
        if let Some(fk) = fence_key {
            if matches!(f, Fail::Invalid(_) | Fail::Denied(_)) {
                self.core.fence_clear(fk);
            } else {
                self.core.fence_fail(fk, &f.message());
            }
        }
        let kind = if matches!(f, Fail::Unverified(_)) {
            "check.failed"
        } else {
            "op.refused"
        };
        let f = match f {
            Fail::Invalid(msg) if op.starts_with("data.") && !msg.starts_with(&format!("step {sid}:")) => {
                Fail::Invalid(format!("step {sid}: {msg}"))
            }
            other => other,
        };
        self.emit(
            kind,
            format!("{op} {}: {}", brief(args), f.message()),
            json!({"step": sid, "operation": op, "arguments": args, "effect": effect}),
        );
        if matches!(f, Fail::Unverified(_)) {
            scope
                .frames
                .last_mut()
                .unwrap()
                .effects
                .push(EffectRecord::Unverified {
                    step: sid.into(),
                    operation: op.into(),
                    error: f.message(),
                });
        }
        Err(f)
    }

    /// Resolve a model step's `images` to verified bytes, adding an image
    /// part to `manifest` for each. A handle counts only if `sight` issued it
    /// in this run, the run's grants still cover its file, and the file still
    /// holds the bytes it was issued for.
    pub(super) fn step_images(
        &self,
        sid: &str,
        images: Option<&ritual::Images>,
        scope: &Scope,
        manifest: &mut Vec<Value>,
    ) -> Result<Vec<backend::ImagePart>, Fail> {
        use crate::reagents::sight_reagent::{issue_key, load_verified, sniff};
        let Some(images) = images else {
            return Ok(Vec::new());
        };
        let render = |r: &String| {
            ritual::render_value(&Value::String(r.clone()), scope)
                .map_err(|e| Fail::Failed(format!("step {sid} images: {e}")))
        };
        let handles: Vec<Value> = match images {
            ritual::Images::One(r) => match render(r)? {
                Value::Array(list) => list,
                one => vec![one],
            },
            ritual::Images::Many(rs) => rs.iter().map(render).collect::<Result<_, _>>()?,
        };
        if handles.iter().any(|h| h.get("kind").and_then(Value::as_str) != Some("image")) {
            return Err(Fail::Invalid(format!(
                "step {sid}: images entry is not an image handle"
            )));
        }
        let (max_bytes, max_per_step) = self.core.cfg.sight_limits();
        if handles.len() > max_per_step {
            return Err(Fail::Invalid(format!(
                "step {sid}: {} images; at most {max_per_step} are allowed per step",
                handles.len()
            )));
        }
        {
            let selected = self.selected.lock().unwrap();
            if !handles
                .iter()
                .all(|h| issue_key(h).is_some_and(|k| selected.contains(&k)))
            {
                return Err(Fail::Denied(format!(
                    "step {sid}: image was not read by sight in this run"
                )));
            }
        }
        let mut parts = Vec::with_capacity(handles.len());
        for h in &handles {
            // `issue_key` succeeded, so these are strings.
            let root = h["root"].as_str().unwrap_or_default();
            let path = h["path"].as_str().unwrap_or_default();
            // A handle recorded over the limit is refused without reading it:
            // the limit is a property of the step, not of a changed file.
            let recorded = h.get("bytes").and_then(Value::as_u64).ok_or_else(|| {
                Fail::Invalid(format!("step {sid}: images entry is not an image handle"))
            })?;
            if recorded > max_bytes {
                return Err(Fail::Invalid(format!(
                    "step {sid}: image `{path}` is {recorded} bytes, over the {max_bytes}-byte limit for model steps"
                )));
            }
            let grants = self.guard_reagent_rbac(sid, "sight.read_image", "read")?;
            let auth = self.authority(&grants);
            reagent::authorize(
                self.core.cfg.mail_root.as_deref(),
                "sight.read_image",
                &json!({"root": root, "path": path}),
                &auth,
            )
            .map_err(|e| {
                let why = match e {
                    Fail::Denied(m) | Fail::Invalid(m) | Fail::Failed(m) => m,
                    other => other.message(),
                };
                Fail::Denied(format!(
                    "step {sid}: image `{path}` is not readable under this run's grants: {why}"
                ))
            })?;
            let in_step = |m: String| format!("step {sid}: {m}");
            // Never `Exhausted`: a changed or grown file is a stale image.
            let bytes = load_verified(h, max_bytes).map_err(|e| match e {
                Fail::Invalid(m) => Fail::Invalid(in_step(m)),
                Fail::Denied(m) => Fail::Denied(in_step(m)),
                other => Fail::Failed(in_step(other.message())),
            })?;
            let (mime, width, height) = sniff(&bytes).map_err(|e| Fail::Invalid(in_step(e.message())))?;
            let sha256 = h["sha256"].as_str().unwrap_or_default().to_string();
            manifest.push(json!({
                "part": "image", "sha256": sha256, "path": path, "mime": mime,
                "width": width, "height": height, "bytes": bytes.len(),
            }));
            parts.push(backend::ImagePart { sha256, mime: mime.into(), bytes });
        }
        Ok(parts)
    }
}
