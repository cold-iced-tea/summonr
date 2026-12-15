//! Predicted-effects check (efference copy) around writes to a repository.
//!
//! A write may carry an `efference-forecast/1`. It is parsed strictly and
//! sealed before dispatch: its digest is signed by this core over the run,
//! step and operation, recorded in the audit log, and (for a held write)
//! stored with the petition's arguments, so the approval digest covers it.
//! After the write, `scry residual` compares what happened with the sealed
//! copy, and the result is recorded as `efference.residual`.
//!
//! The decision is deterministic: no model reads or writes any of it. A
//! residual that cannot be read as clear is unknown, never clear, in every
//! mode, and a write with no forecast is recorded as `none`. Nothing is
//! skipped silently: mode `off` records a skip for each write it would have
//! checked, and switching modes is itself audited.

use super::*;
use base64::Engine as _;
use summonr_proto::config::EfferenceMode;
use summonr_proto::efference::{Forecast, Residual};

/// Signature domain of a forecast seal.
const SEAL_DOMAIN: &[u8] = b"summonr/efference-seal/v1";
/// The key a held write's sealed forecast is stored under in its arguments.
pub(crate) const SEALED_KEY: &str = "efference_forecast";
/// The actor recorded on every efference audit entry.
const ACTOR: &str = "core:efference";

/// Where a write's forecast stands once the write has run.
pub(crate) enum ForecastState {
    /// The write carried no forecast.
    None,
    /// The sealed forecast, verified against its seal.
    Sealed(Forecast),
    /// A forecast was there but does not match its seal (or has none).
    Broken { digest: Option<String>, reason: &'static str },
}

/// Which write the residual is for.
pub(crate) struct EfferenceSite<'a> {
    pub summon: &'a str,
    pub root: &'a str,
    pub ritual: &'a str,
    pub step: &'a str,
    pub operation: &'a str,
    pub petition: Option<&'a str>,
}

fn seal_payload(summon: &str, step: &str, operation: &str, digest: &str) -> Vec<u8> {
    json!([summon, step, operation, digest]).to_string().into_bytes()
}

impl Core {
    pub(crate) fn efference_mode(&self) -> EfferenceMode {
        self.cfg.efference.mode
    }

    /// Seal `forecast` for the write `operation` at `step` of run `summon`,
    /// before it is dispatched or held. Returns the sealed object stored
    /// with a held petition.
    pub(crate) fn seal_forecast(
        &self,
        summon: &str,
        ritual: &str,
        step: &str,
        operation: &str,
        forecast: &Forecast,
    ) -> Value {
        let digest = forecast.digest();
        let sig = self
            .key
            .sign(SEAL_DOMAIN, &seal_payload(summon, step, operation, &digest));
        self.record_audit_as(
            ACTOR,
            "efference.sealed",
            summon,
            "ok",
            json!({
                "ritual": ritual,
                "step": step,
                "operation": operation,
                "forecast_digest": digest,
                "files": forecast.files.len(),
                "invariants": forecast.invariant_labels(),
            }),
        );
        json!({
            "forecast": forecast.to_value(),
            "digest": digest,
            "seal": base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(sig),
        })
    }

    /// Open the sealed forecast a held write carries, if any. A forecast that
    /// was attached or changed after it was sealed is `Broken`, never used.
    pub(crate) fn open_sealed(
        &self,
        summon: &str,
        step: &str,
        operation: &str,
        sealed: Option<&Value>,
    ) -> ForecastState {
        let Some(sealed) = sealed else {
            return ForecastState::None;
        };
        let mismatch = |digest: Option<String>| ForecastState::Broken {
            digest,
            reason: "forecast digest mismatch: the forecast is not the one sealed before dispatch",
        };
        let Some(obj) = sealed.as_object() else {
            return mismatch(None);
        };
        if obj.len() != 3 {
            return mismatch(None);
        }
        let Ok(forecast) = obj
            .get("forecast")
            .ok_or_else(String::new)
            .and_then(Forecast::from_value)
        else {
            return mismatch(None);
        };
        let digest = forecast.digest();
        let sig = obj
            .get("seal")
            .and_then(Value::as_str)
            .and_then(|s| base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(s).ok());
        let verified = obj.get("digest").and_then(Value::as_str) == Some(digest.as_str())
            && sig.is_some_and(|sig| {
                self.key.public().verify(
                    SEAL_DOMAIN,
                    &seal_payload(summon, step, operation, &digest),
                    &sig,
                )
            });
        if verified {
            ForecastState::Sealed(forecast)
        } else {
            mismatch(Some(digest))
        }
    }

    /// The git work tree a write lands in, if it writes to a repository: a
    /// `root` argument inside a work tree, or a configured `repo` by name.
    pub(crate) fn efference_target(&self, args: &Value) -> Option<std::path::PathBuf> {
        if let Some(root) = args["root"].as_str().filter(|r| r.starts_with('/')) {
            return crate::efference::repo_top(std::path::Path::new(root));
        }
        let repo = args["repo"].as_str()?;
        let cfg = self.cfg.repos.get(repo)?;
        crate::efference::repo_top(std::path::Path::new(&cfg.path))
    }

    /// The root of the run tree `summon` belongs to (itself when it has no
    /// parent, or when the chain cannot be followed).
    pub(crate) fn root_summon(&self, summon: &str) -> String {
        let db = self.db.lock().unwrap();
        let mut at = summon.to_string();
        for _ in 0..=1024 {
            let parent: Option<String> = db
                .query_row("SELECT parent FROM summons WHERE id=?1", params![at], |r| r.get(0))
                .optional()
                .ok()
                .flatten()
                .flatten();
            match parent {
                Some(p) if !p.is_empty() => at = p,
                _ => break,
            }
        }
        at
    }

    /// In `escalate` mode, the residual that holds this run tree's next
    /// write: the latest flagged or unknown residual recorded for `root`.
    pub(crate) fn efference_escalation(&self, root: &str) -> Option<Value> {
        if self.efference_mode() != EfferenceMode::Escalate {
            return None;
        }
        let db = self.db.lock().unwrap();
        let rows: Vec<String> = db
            .prepare(
                "SELECT detail FROM audit_log WHERE action='efference.residual' AND target=?1 AND outcome IN ('flagged','unknown') ORDER BY seq DESC LIMIT 64",
            )
            .and_then(|mut st| {
                st.query_map(params![root], |r| r.get(0))?
                    .collect::<rusqlite::Result<Vec<String>>>()
            })
            .unwrap_or_default();
        rows.into_iter()
            .filter_map(|raw| serde_json::from_str::<Value>(&raw).ok())
            .find(|d| d["mode"] == "escalate")
    }

    /// Record the residual of a write that has run. Returns what is shown on
    /// the petition or run, or `None` when the write is out of scope (no
    /// forecast and not a write to a repository).
    pub(crate) fn efference_after(
        &self,
        site: &EfferenceSite<'_>,
        state: ForecastState,
        args: &Value,
    ) -> Option<Value> {
        let repo = self.efference_target(args);
        if repo.is_none() && matches!(state, ForecastState::None) {
            return None;
        }
        let mode = self.efference_mode();
        let started = std::time::Instant::now();
        let mut detail = json!({
            "summon": site.summon,
            "ritual": site.ritual,
            "step": site.step,
            "operation": site.operation,
            "petition": site.petition,
            "mode": mode.as_str(),
        });
        let (action, outcome) = match (mode, state) {
            (EfferenceMode::Off, state) => {
                detail["efference"] = json!("skipped");
                detail["reason"] = json!("efference.mode is off");
                if let ForecastState::Sealed(f) = &state {
                    detail["forecast_digest"] = json!(f.digest());
                }
                ("efference.skipped", "skipped")
            }
            (_, ForecastState::None) => {
                detail["efference"] = json!("none");
                ("efference.residual", "none")
            }
            (_, ForecastState::Broken { digest, reason }) => {
                detail["efference"] = json!("unknown");
                detail["forecast_digest"] = json!(digest);
                detail["exit_code"] = json!(summonr_proto::efference::EXIT_UNKNOWN);
                detail["reason"] = json!(reason);
                ("efference.residual", "unknown")
            }
            (_, ForecastState::Sealed(forecast)) => {
                detail["forecast_digest"] = json!(forecast.digest());
                let residual = match &repo {
                    Some(repo) => crate::efference::run_residual(
                        &crate::efference::scry_program(self.cfg.efference.scry.as_deref()),
                        repo,
                        &forecast,
                        &self.paths.state.join("efference"),
                        std::time::Duration::from_millis(self.cfg.efference.timeout_ms()),
                    ),
                    None => Residual::unknown(None, "the write's target is not in a git repository"),
                };
                let verdict = residual.verdict;
                detail["efference"] = json!(verdict.as_str());
                detail["exit_code"] = json!(residual.exit_code);
                detail["surprise"] = json!(residual.surprise);
                if residual.surprise_more > 0 {
                    detail["surprise_more"] = json!(residual.surprise_more);
                }
                detail["slack"] = json!(residual.slack);
                detail["vacuous"] = json!(residual.vacuous);
                detail["invariants"] = json!(residual.invariants);
                // Whole microseconds: a stored result must re-serialize
                // exactly for its epitaph to verify.
                detail["scry_us"] = json!(residual.total_ms.map(|ms| (ms * 1000.0).round() as u64));
                if let Some(r) = residual.reason {
                    detail["reason"] = json!(r);
                }
                ("efference.residual", verdict.as_str())
            }
        };
        detail["hook_us"] = json!(u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX));
        let escalate = mode == EfferenceMode::Escalate
            && matches!(outcome, "flagged" | "unknown");
        detail["escalate"] = json!(escalate);
        self.record_audit_as(ACTOR, action, site.root, outcome, detail.clone());
        Some(detail)
    }

    /// Audit a change of `efference.mode` at startup, so switching the check
    /// off is never silent. A store with no record started at `observe`.
    pub(super) fn record_efference_mode_on_boot(&self) {
        let now = self.efference_mode().as_str();
        let last: Option<String> = self
            .db
            .lock()
            .unwrap()
            .query_row(
                "SELECT detail FROM audit_log WHERE action='efference.mode' ORDER BY seq DESC LIMIT 1",
                [],
                |r| r.get::<_, String>(0),
            )
            .optional()
            .ok()
            .flatten()
            .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
            .and_then(|d| d["to"].as_str().map(str::to_string));
        let was = last.as_deref().unwrap_or(EfferenceMode::Observe.as_str());
        if was != now {
            self.record_audit_as(
                "core:boot",
                "efference.mode",
                "efference.mode",
                now,
                json!({"from": was, "to": now}),
            );
        }
    }
}

/// Take a held write's sealed forecast out of its dispatch arguments.
pub(crate) fn take_sealed(args: &mut Value) -> Option<Value> {
    args.as_object_mut()?.remove(SEALED_KEY)
}

