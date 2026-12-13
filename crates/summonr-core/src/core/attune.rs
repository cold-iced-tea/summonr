use super::{Core, Finished, Meter, Outcome};
use crate::attune::{self, ProbeErr, ProbeReq, PROBE_SUITE_VERSION};
use crate::backend::{self, ChatReq};
use crate::requests::{decode, Validate};
use crate::ritual::Mana;
use crate::rpc::RpcErr;
use crate::util::{new_id, PricingConfig};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

const MAX_PROBE_REQUESTS: u64 = 10;
const PROBE_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct AttuneProbe {
    pub(super) model: String,
    familiar: Option<String>,
}

impl Validate for AttuneProbe {}

impl Core {
    pub(super) fn attune_probe(&self, params: Value) -> Result<Value, RpcErr> {
        let who = super::principal::require_principal()?;
        let params: AttuneProbe = decode(params)?;
        if let Some(familiar) = params.familiar {
            return Err(RpcErr::new(
                "not_authorized",
                4,
                format!("familiar `{familiar}` is not authorized to attune providers"),
            ));
        }
        let (provider, _) = backend::split_model(&params.model).map_err(RpcErr::invalid)?;
        self.authorize(&who, &super::principal::Act::Attune { provider })?;
        self.attune_probe_model(&params.model, None)
    }

    pub(super) fn attune_probe_model(
        &self,
        model: &str,
        caller: Option<&str>,
    ) -> Result<Value, RpcErr> {
        self.attune_model(
            model,
            Mana {
                requests: Some(MAX_PROBE_REQUESTS),
                tokens: Some(
                    4000u64.saturating_add(self.cfg.provider_output_cap(model).unwrap_or(0)),
                ),
                ..Mana::default()
            },
            caller,
        )
    }

    pub(super) fn require_attune_provider(&self, provider: &str) -> Result<(), RpcErr> {
        let kind = match self.cfg.providers.get(provider) {
            Some(config) => config.kind.as_str(),
            None if matches!(provider, "ollama" | "openai" | "anthropic" | "mock") => provider,
            None => return Err(RpcErr::not_found(format!("unknown provider `{provider}`"))),
        };
        if !matches!(kind, "openai" | "ollama") {
            return Err(RpcErr::invalid(format!(
                "attune supports openai and ollama providers; `{provider}` uses `{kind}`"
            )));
        }
        Ok(())
    }

    pub(super) fn attune_model(
        &self,
        model: &str,
        mut mana: Mana,
        caller: Option<&str>,
    ) -> Result<Value, RpcErr> {
        self.storage_health()?;
        mana.requests = Some(mana.requests.unwrap_or(MAX_PROBE_REQUESTS).min(MAX_PROBE_REQUESTS));
        let meter = Meter::new(&mana);
        meter.check_limits().map_err(|e| RpcErr::invalid(e.message()))?;
        let (provider, model_name) = backend::split_model(model).map_err(RpcErr::invalid)?;
        self.require_attune_provider(provider)?;
        let config = self.cfg.providers.get(provider);
        let pricing = self.cfg.price_for(model);
        if mana.cost.is_some() && pricing.is_none() {
            return Err(RpcErr::invalid(format!(
                "model `{model}` has no entry in config.yaml `pricing:` and this run has a cost limit"
            )));
        }
        let mut declared = config.and_then(|config| config.resolved_attunement(model_name));
        let configured_context = config.and_then(|config| config.configured_context_window(model_name));
        if let Some((ctx, _)) = configured_context {
            if let Some(nz) = std::num::NonZeroU64::new(ctx) {
                let level = declared.get_or_insert_with(Default::default);
                if level.context.is_none() {
                    level.context = Some(nz);
                }
            }
        }
        let is_ollama = config.map_or(provider == "ollama", |c| c.kind == "ollama");
        let model_override = config
            .and_then(|config| config.attunement.as_ref())
            .is_some_and(|attunement| attunement.models.contains_key(model_name));
        let declared_cap = self.cfg.provider_output_cap(model);
        let base_url = self.cfg.backend_url_for(model);

        let _probe = match self.attuning.try_lock() {
            Ok(probe) => probe,
            // This mutex only controls admission and carries no mutable state.
            Err(std::sync::TryLockError::Poisoned(error)) => error.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => {
                return Err(RpcErr::new("busy", 5, "an attunement probe is already running"));
            }
        };
        let id = new_id("s");
        let cancel = Arc::new(AtomicBool::new(false));
        {
            let _admission = self.admission.lock().unwrap();
            self.admit()?;
            self.active
                .lock()
                .unwrap()
                .insert(id.clone(), cancel.clone());
        }
        let _cancel = crate::cancel::enter(cancel.clone());
        let hash = attune::suite_hash();
        self.insert_summon(
            &id,
            None,
            "attune",
            PROBE_SUITE_VERSION,
            &hash,
            Some(model),
            &json!({}),
            &mana,
            None,
        );
        if let Some(caller) = caller {
            self.persisted(self.db.lock().unwrap().execute(
                "UPDATE summons SET familiar=?2 WHERE id=?1",
                rusqlite::params![id, caller],
            ));
        }
        self.emit(
            &id,
            "summon.start",
            "attunement probe started",
            json!({
                "hash": hash,
                "model": model,
                "inputs": {},
                "actor": caller.map_or_else(super::audit::current_actor, str::to_owned),
            }),
        );
        let run = ProbeRun {
            core: self,
            id: &id,
            model,
            model_name,
            base_url: &base_url,
            provider_cap: declared_cap,
            pricing,
            meter,
        };
        let observed_context = if is_ollama && !cancel.load(Ordering::SeqCst) {
            backend::probe_ollama_context_window(&base_url, model_name)
        } else {
            None
        };
        let report = attune::probe_with_context(
            declared.as_ref(),
            declared_cap,
            observed_context,
            &mut |req| run.send(req),
        );
        let engine = if report.unreachable || cancel.load(Ordering::SeqCst) {
            json!({"backend": provider, "model": model_name, "digest": "unknown",
                "attunement": backend::attunement_evidence(declared)})
        } else {
            backend::probe_fingerprint(&base_url, model)
        };
        let probe_exit = report.exit_code();
        let (exit_code, outcome, error) = if cancel.load(Ordering::SeqCst) {
            (
                11,
                Outcome::Cancelled,
                Some("attunement probe was cancelled"),
            )
        } else {
            let (outcome, error) = match probe_exit {
                8 => (Outcome::Failed, Some("provider is unreachable")),
                10 => (
                    Outcome::Exhausted,
                    Some("probe could not continue within mana"),
                ),
                _ => (Outcome::Returned, None),
            };
            (probe_exit, outcome, error)
        };
        let suggestion = if model_override {
            report.model_suggestion(model_name)
        } else {
            report.suggestion
        };
        let context_window = observed_context.or_else(|| configured_context.map(|(n, _)| n));
        let result = json!({
            "summon": id, "provider": provider, "model": model, "engine": engine,
            "context_window": context_window,
            "capabilities": report.capabilities, "suggestion": suggestion,
            "cost": run.usage(), "exit_code": exit_code,
        });
        self.emit(
            &id,
            "attune.report",
            "attunement probe report",
            result.clone(),
        );
        self.finish_summon(
            &id,
            &Finished {
                outcome,
                result: result.clone(),
                error: error.map(str::to_owned),
            },
            json!([]),
        );
        self.active.lock().unwrap().remove(&id);
        self.storage_health()?;
        Ok(result)
    }
}

struct ProbeRun<'a> {
    core: &'a Core,
    id: &'a str,
    model: &'a str,
    model_name: &'a str,
    base_url: &'a str,
    provider_cap: Option<u64>,
    pricing: Option<PricingConfig>,
    meter: Meter,
}

#[derive(serde::Serialize)]
struct Usage {
    requests: u64,
    tokens: u64,
    cost_microusd: Option<u64>,
}

impl ProbeRun<'_> {
    fn usage(&self) -> Usage {
        Usage {
            requests: self.meter.requests.load(Ordering::SeqCst),
            tokens: self.meter.tokens.load(Ordering::SeqCst),
            cost_microusd: self
                .meter
                .cost_known
                .load(Ordering::SeqCst)
                .then(|| self.meter.cost_microusd.load(Ordering::SeqCst)),
        }
    }

    fn persist_usage(&self) {
        let usage = self.usage();
        self.core
            .usage(self.id, usage.requests, usage.tokens, usage.cost_microusd);
    }

    fn refuse(&self, message: &str) -> ProbeErr {
        self.core.emit(
            self.id,
            "model.refused",
            message,
            json!({"model": self.model}),
        );
        ProbeErr::Exhausted
    }

    fn send(&self, probe: &ProbeReq) -> Result<String, ProbeErr> {
        if crate::cancel::requested() {
            return Err(ProbeErr::Exhausted);
        }
        if let Err(error) = self.meter.check() {
            return Err(self.refuse(&error.message()));
        }
        let remaining = self.meter.max_tokens.map_or(u64::MAX, |limit| {
            limit.saturating_sub(self.meter.tokens.load(Ordering::SeqCst))
        });
        let is_cap_probe = probe.schema.is_none() && probe.seed.is_none();
        let mut settings = BTreeMap::from([("temperature".to_owned(), json!(probe.temperature))]);
        if let Some(seed) = probe.seed {
            settings.insert("seed".into(), json!(seed));
        }
        let max_output_tokens = Some(probe.max_tokens.min(remaining));
        let cap =
            backend::model_generation_cap(&self.core.cfg, self.model, &settings, max_output_tokens)
                .map_err(ProbeErr::Failed)?;
        if is_cap_probe {
            if remaining < probe.max_tokens {
                return Err(
                    self.refuse("insufficient token mana to probe the declared output cap")
                );
            }
            if cap.is_some_and(|cap| cap.tokens < probe.max_tokens) {
                let message = "declared cap exceeds the protocol generation limit";
                self.core.emit(
                    self.id,
                    "model.refused",
                    message,
                    json!({"model": self.model}),
                );
                return Err(ProbeErr::Failed(message.into()));
            }
        }

        let timeout = self
            .meter
            .deadline
            .map(|deadline| {
                deadline
                    .saturating_duration_since(Instant::now())
                    .min(PROBE_TIMEOUT)
            })
            .unwrap_or(PROBE_TIMEOUT);
        let req = ChatReq {
            model: self.model_name,
            system: "",
            user: &probe.user,
            schema: probe.schema.as_ref(),
            schema_order: None,
            settings: &settings,
            timeout: Some(timeout),
            max_output_tokens,
            provider_output_tokens: self.provider_cap,
            context_window: None,
            images: &[],
            resident: self.core.cfg.is_resident(self.model),
        };
        self.meter.requests.fetch_add(1, Ordering::SeqCst);
        self.persist_usage();
        self.core.emit(self.id, "model.attempt", "attunement inference admitted", json!({
            "model": self.model, "trial": self.usage().requests,
            "user": probe.user, "schema": probe.schema, "schema_in_prompt": probe.schema_in_prompt,
            "settings": settings, "generation_cap": cap.map(|cap| cap.tokens),
        }));
        if self.core.storage_health().is_err() || crate::cancel::requested() {
            return Err(ProbeErr::Exhausted);
        }

        let response = backend::probe_chat(self.base_url, self.model, req, probe.schema_in_prompt)
            .map_err(|message| {
                let error = if message.starts_with("backend unreachable at ")
                    && !message.contains("timed out")
                    && !message.contains("timeout")
                {
                    ProbeErr::Unreachable(message)
                } else {
                    ProbeErr::Failed(message)
                };
                self.core.emit(
                    self.id,
                    "model.error",
                    error.message(),
                    json!({"model": self.model}),
                );
                if crate::cancel::requested() || self.meter.check_usage().is_err() {
                    ProbeErr::Exhausted
                } else {
                    error
                }
            })?;
        let tokens = response
            .prompt_tokens
            .saturating_add(response.output_tokens);
        let priced = crate::exec::model_turn_cost(self.pricing.as_ref(), &response);
        let (turn_cost, cost_source) = priced.as_ref().copied().unwrap_or((None, "unknown"));
        self.meter.record_inference(tokens, turn_cost);
        self.persist_usage();
        self.core.emit(self.id, "model", "attunement inference completed", json!({
            "model": self.model, "trial": self.usage().requests, "payload": response.payload,
            "response": response.content, "schema_carried": response.schema_carried,
            "done_reason": response.done_reason, "total_ms": response.total_ms,
            "usage": {
                "prompt_tokens": response.prompt_tokens, "output_tokens": response.output_tokens,
                "confidence": response.token_confidence, "cost_microusd": turn_cost,
                "cost_source": cost_source, "provider_cost_microusd": response.provider_cost_microusd,
            },
        }));
        if let Err(message) = priced {
            return Err(self.refuse(&message));
        }
        if response.token_confidence == "unknown" {
            return Err(
                self.refuse("backend did not report token usage; cannot check probe mana")
            );
        }
        if let Err(error) = self.meter.check_usage() {
            return Err(self.refuse(&error.message()));
        }
        if !is_cap_probe && response.done_reason.as_deref() == Some("length") {
            return Err(ProbeErr::Failed("probe response was truncated".into()));
        }
        Ok(response.content)
    }
}

#[cfg(test)]
#[test]
fn only_one_attunement_probe_can_be_in_flight() {
    use crate::core::test_home::Home;
    use std::net::TcpListener;

    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let h = Home::new(&format!("ollama_url: http://{}\n", server.local_addr().unwrap()));
    let m = Mana { requests: Some(1), time: Some("2s".into()), ..Default::default() };
    let c = h.core.clone();
    let first = std::thread::spawn(move || c.attune_model("ollama/probe", m, None));
    let (connection, _) = server.accept().unwrap();
    let other = h.core.attune_model("ollama/probe", Mana {
        requests: Some(1), time: Some("50ms".into()), ..Default::default()
    }, None);
    drop(connection);
    drop(server);
    first.join().unwrap().unwrap();
    assert_eq!(other.unwrap_err().code, "busy");
}
