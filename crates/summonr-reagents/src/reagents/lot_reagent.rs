//! The `lot` reagent: core-provided, recorded random draws bound to the run and
//! step inputs.
//!
//! `data.*` operations remain pure and deterministic. Random selection lives
//! here as a non-pure `read` (`determinism: "random draw, recorded"`) so every
//! draw is recorded in run evidence and cassettes and reproduces identically on
//! replay.
//!
//! ## Multi-source randomness (Mowbray & Gollmann)
//!
//! Following Mowbray & Gollmann ("Electing the Doge of Venice: analysis of a
//! 13th Century protocol", IEEE CSF 2007), the draw seed combines multiple
//! independent sources with SHA-256 so the outcome remains unpredictable if any
//! single source is unpredictable:
//! 1. `os_csprng`: 32 bytes from the OS CSPRNG (`getrandom`).
//! 2. `run_id`: SHA-256 of the run's summon ID.
//! 3. `step_inputs`: SHA-256 of the canonical JSON of the step's arguments
//!    (binding the draw to the candidate pool and constraints that already
//!    exist when the draw runs).
//!
//! Additional sources can implement [`EntropySource`] and be appended to the
//! source list without changing the draw algorithm or output shape.

use crate::reagent::{self, Authority, Fail, Reagent, ToolSpec};
use crate::ritual::{self, closed_obj, Env, Ty};
use rand_core::{OsRng, RngCore};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

pub struct Lot;

pub(crate) const TOOLS: &[ToolSpec] = &[ToolSpec::read(
    "lot",
    "draw",
    "Draw `count` items without replacement using multi-source CSPRNG randomness bound to the run and inputs, optionally enforcing `distinct_by`",
)
.with_determinism("random draw, recorded")];

const DOMAIN: &[u8] = b"summonr-lot-draw-v1";
const MAX_LOT_ITEMS: usize = 10_000;
const MAX_DISTINCT_BY_LEN: usize = 4096;

/// Context available to an [`EntropySource`] when contributing to a draw seed.
pub struct DrawContext<'a> {
    pub run_id: &'a str,
    pub args: &'a Value,
    pub data_limit: usize,
}

/// Stream canonical JSON into `emit`, aborting fail-closed if total bytes exceed `max_bytes`.
fn stream_canonical_json_bounded(
    value: &Value,
    max_bytes: usize,
    mut emit: impl FnMut(&[u8]),
) -> Result<usize, usize> {
    enum Frame<'a> {
        Val(&'a Value),
        Raw(&'static str),
        Key(&'a str),
    }

    let mut written = 0usize;
    let mut push = |bytes: &[u8]| -> Result<(), usize> {
        written = written.saturating_add(bytes.len());
        if written > max_bytes {
            return Err(written);
        }
        emit(bytes);
        Ok(())
    };

    let mut stack = vec![Frame::Val(value)];
    while let Some(frame) = stack.pop() {
        match frame {
            Frame::Raw(s) => push(s.as_bytes())?,
            Frame::Key(k) => {
                let encoded = Value::String(k.to_string()).to_string();
                push(encoded.as_bytes())?;
                push(b":")?;
            }
            Frame::Val(Value::Object(m)) => {
                push(b"{")?;
                stack.push(Frame::Raw("}"));
                let mut keys: Vec<&String> = m.keys().collect();
                keys.sort();
                for (i, k) in keys.into_iter().enumerate().rev() {
                    stack.push(Frame::Val(&m[k]));
                    stack.push(Frame::Key(k.as_str()));
                    if i > 0 {
                        stack.push(Frame::Raw(","));
                    }
                }
            }
            Frame::Val(Value::Array(a)) => {
                push(b"[")?;
                stack.push(Frame::Raw("]"));
                for (i, item) in a.iter().enumerate().rev() {
                    stack.push(Frame::Val(item));
                    if i > 0 {
                        stack.push(Frame::Raw(","));
                    }
                }
            }
            Frame::Val(other) => {
                let encoded = other.to_string();
                push(encoded.as_bytes())?;
            }
        }
    }
    Ok(written)
}

fn canonical_json_bounded(value: &Value, max_bytes: usize) -> Result<String, usize> {
    let mut out = String::new();
    stream_canonical_json_bounded(value, max_bytes, |bytes| {
        out.push_str(std::str::from_utf8(bytes).expect("canonical JSON is valid UTF-8"));
    })?;
    Ok(out)
}

/// One independent 32-byte contribution mixed into a draw's seed.
pub struct EntropyContribution {
    pub name: &'static str,
    pub bytes: [u8; 32],
}

/// Extension point for mixing additional independent entropy sources into
/// `lot.draw` (following Mowbray & Gollmann's multi-source fix).
pub trait EntropySource: Sync {
    fn contribute(&self, ctx: &DrawContext<'_>) -> Result<EntropyContribution, Fail>;
}

struct OsCsprngSource;
impl EntropySource for OsCsprngSource {
    fn contribute(&self, _: &DrawContext<'_>) -> Result<EntropyContribution, Fail> {
        let mut bytes = [0u8; 32];
        OsRng.fill_bytes(&mut bytes);
        Ok(EntropyContribution {
            name: "os_csprng",
            bytes,
        })
    }
}

struct RunIdSource;
impl EntropySource for RunIdSource {
    fn contribute(&self, ctx: &DrawContext<'_>) -> Result<EntropyContribution, Fail> {
        let mut h = Sha256::new();
        h.update(b"run_id:");
        h.update(ctx.run_id.as_bytes());
        Ok(EntropyContribution {
            name: "run_id",
            bytes: h.finalize().into(),
        })
    }
}

struct StepInputsSource;
impl EntropySource for StepInputsSource {
    fn contribute(&self, ctx: &DrawContext<'_>) -> Result<EntropyContribution, Fail> {
        let mut h = Sha256::new();
        h.update(b"step_inputs:");
        stream_canonical_json_bounded(ctx.args, ctx.data_limit, |chunk| h.update(chunk)).map_err(
            |bytes| {
                Fail::Invalid(crate::stdlib::data_limit_error(
                    "the step inputs of lot.draw",
                    bytes,
                    ctx.data_limit,
                ))
            },
        )?;
        Ok(EntropyContribution {
            name: "step_inputs",
            bytes: h.finalize().into(),
        })
    }
}

static DEFAULT_SOURCES: &[&dyn EntropySource] = &[&OsCsprngSource, &RunIdSource, &StepInputsSource];

fn combine_sources(
    contributions: &[EntropyContribution],
) -> Result<([u8; 32], Vec<&'static str>), Fail> {
    if contributions.is_empty() {
        return Err(Fail::Invalid(
            "lot.draw requires at least one entropy source".into(),
        ));
    }
    let mut h = Sha256::new();
    h.update(DOMAIN);
    let mut names = Vec::with_capacity(contributions.len());
    for c in contributions {
        h.update((c.name.len() as u64).to_be_bytes());
        h.update(c.name.as_bytes());
        h.update(c.bytes);
        names.push(c.name);
    }
    Ok((h.finalize().into(), names))
}

use crate::util::hex as hex_encode;

/// Deterministic counter-mode SHA-256 stream derived from the 32-byte seed,
/// with rejection sampling for exact uniformity.
struct SeedStream {
    seed: [u8; 32],
    counter: u64,
    buf: [u8; 32],
    pos: usize,
}

impl SeedStream {
    fn new(seed: [u8; 32]) -> Self {
        Self {
            seed,
            counter: 0,
            buf: [0u8; 32],
            pos: 32,
        }
    }

    fn next_u64(&mut self) -> u64 {
        if self.pos + 8 > 32 {
            let mut h = Sha256::new();
            h.update(self.seed);
            h.update(self.counter.to_be_bytes());
            self.buf = h.finalize().into();
            self.counter = self.counter.wrapping_add(1);
            self.pos = 0;
        }
        let chunk: [u8; 8] = self.buf[self.pos..self.pos + 8].try_into().unwrap();
        self.pos += 8;
        u64::from_be_bytes(chunk)
    }

    /// Uniform integer in `0..bound` without modulo bias.
    fn gen_range(&mut self, bound: usize) -> usize {
        debug_assert!(bound > 0);
        let b = bound as u64;
        let zone = u64::MAX - (u64::MAX % b);
        loop {
            let v = self.next_u64();
            if v < zone {
                return (v % b) as usize;
            }
        }
    }
}

pub(crate) use crate::ritual::validate_distinct_by;

struct ItemEnv(Value);
impl Env for ItemEnv {
    fn lookup(&self, path: &[String]) -> Result<Value, String> {
        ritual::descend(&self.0, path, path)
    }
}

#[cfg(test)]
pub(crate) fn draw_with_sources(
    args: &Value,
    run_id: &str,
    sources: &[&dyn EntropySource],
) -> Result<Value, Fail> {
    draw_with_limit(args, run_id, sources, crate::stdlib::DEFAULT_DATA_BYTES)
}

/// Draw with `limit` (the owner's `limits.data_bytes`) bounding each
/// `distinct_by` key, the cumulative serialized bytes of all evaluated keys,
/// and the canonicalized step inputs hashed into the draw seed.
///
/// When `distinct_by` is specified, sampling is two-stage group-uniform:
/// `count` distinct key groups are chosen uniformly without replacement, and
/// then one member is chosen uniformly at random from each selected group
/// (independent of group size).
pub(crate) fn draw_with_limit(
    args: &Value,
    run_id: &str,
    sources: &[&dyn EntropySource],
    limit: usize,
) -> Result<Value, Fail> {
    let obj = args
        .as_object()
        .ok_or_else(|| Fail::Invalid("lot.draw arguments must be an object".into()))?;
    for key in obj.keys() {
        if !matches!(key.as_str(), "from" | "count" | "distinct_by") {
            return Err(Fail::Invalid(format!(
                "lot.draw received unknown argument `{key}`"
            )));
        }
    }
    let from = args["from"]
        .as_array()
        .ok_or_else(|| Fail::Invalid("lot.draw requires `from` to be a non-empty array".into()))?;
    if from.is_empty() {
        return Err(Fail::Invalid(
            "lot.draw requires `from` to be a non-empty array".into(),
        ));
    }
    if from.len() > MAX_LOT_ITEMS {
        return Err(Fail::Invalid(format!(
            "lot.draw `from` has {} items, exceeding maximum {MAX_LOT_ITEMS}",
            from.len()
        )));
    }
    let count_u64 = args["count"]
        .as_u64()
        .ok_or_else(|| Fail::Invalid("lot.draw requires `count` to be a positive integer".into()))?;
    let count = usize::try_from(count_u64)
        .map_err(|_| Fail::Invalid(format!("lot.draw `count` ({count_u64}) exceeds maximum {MAX_LOT_ITEMS}")))?;
    if count == 0 {
        return Err(Fail::Invalid("lot.draw `count` must be at least 1".into()));
    }
    if count > MAX_LOT_ITEMS {
        return Err(Fail::Invalid(format!(
            "lot.draw `count` ({count}) exceeds maximum {MAX_LOT_ITEMS}"
        )));
    }
    if count > from.len() {
        return Err(Fail::Invalid(format!(
            "lot.draw cannot draw {count} item(s) from a pool of {}",
            from.len()
        )));
    }

    let distinct_expr = match args.get("distinct_by") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => {
            if s.is_empty() || s.len() > MAX_DISTINCT_BY_LEN {
                return Err(Fail::Invalid(format!(
                    "lot.draw `distinct_by` length must be 1..={MAX_DISTINCT_BY_LEN} bytes"
                )));
            }
            Some((s.as_str(), validate_distinct_by(s).map_err(Fail::Invalid)?))
        }
        Some(_) => {
            return Err(Fail::Invalid(
                "lot.draw `distinct_by` must be an expression string".into(),
            ))
        }
    };

    if sources.is_empty() {
        return Err(Fail::Invalid(
            "lot.draw requires at least one entropy source".into(),
        ));
    }

    // Build distinct_by groups before drawing entropy so invalid/over-limit
    // key expressions fail closed immediately with their specific diagnostic.
    let prepared_groups: Option<Vec<Vec<usize>>> = match distinct_expr {
        None => None,
        Some((expr_src, expr)) => {
            let mut groups: BTreeMap<String, Vec<usize>> = BTreeMap::new();
            let mut key_bytes = 0usize;
            for (idx, item) in from.iter().enumerate() {
                let env = ItemEnv(json!({"item": item, "index": idx}));
                let key_val = ritual::eval_with_limit(&expr, &env, limit).map_err(|e| {
                    Fail::Invalid(format!(
                        "lot.draw `distinct_by` failed on item {idx}: {e}"
                    ))
                })?;
                let remaining = limit.saturating_sub(key_bytes);
                let key = canonical_json_bounded(&key_val, remaining).map_err(|over| {
                    Fail::Invalid(crate::stdlib::data_limit_error(
                        &format!("the distinct keys of lot.draw `distinct_by` (`{expr_src}`)"),
                        key_bytes.saturating_add(over),
                        limit,
                    ))
                })?;
                key_bytes = key_bytes.saturating_add(key.len());
                if key_bytes > limit {
                    return Err(Fail::Invalid(crate::stdlib::data_limit_error(
                        &format!("the distinct keys of lot.draw `distinct_by` (`{expr_src}`)"),
                        key_bytes,
                        limit,
                    )));
                }
                groups.entry(key).or_default().push(idx);
            }
            if groups.len() < count {
                return Err(Fail::Invalid(format!(
                    "lot.draw cannot draw {count} item(s) distinct by `{expr_src}`: only {} distinct group(s) exist in pool of {}",
                    groups.len(),
                    from.len()
                )));
            }
            Some(groups.into_values().collect())
        }
    };

    let ctx = DrawContext {
        run_id,
        args,
        data_limit: limit,
    };
    let mut contributions = Vec::with_capacity(sources.len());
    for src in sources {
        contributions.push(src.contribute(&ctx)?);
    }
    let (seed, source_names) = combine_sources(&contributions)?;
    let mut stream = SeedStream::new(seed);

    let drawn: Vec<Value> = match prepared_groups {
        None => {
            let mut idxs: Vec<usize> = (0..from.len()).collect();
            for i in 0..count {
                let j = i + stream.gen_range(idxs.len() - i);
                idxs.swap(i, j);
            }
            idxs.into_iter().take(count).map(|i| from[i].clone()).collect()
        }
        Some(mut group_lists) => {
            for i in 0..count {
                let j = i + stream.gen_range(group_lists.len() - i);
                group_lists.swap(i, j);
            }
            let mut picked = Vec::with_capacity(count);
            for members in group_lists.into_iter().take(count) {
                let pick = members[stream.gen_range(members.len())];
                picked.push(from[pick].clone());
            }
            picked
        }
    };

    Ok(json!({
        "drawn": drawn,
        "seed": hex_encode(&seed),
        "sources": source_names,
    }))
}

impl Reagent for Lot {
    fn name(&self) -> &'static str {
        "lot"
    }
    fn tools(&self) -> &'static [ToolSpec] {
        TOOLS
    }
    fn output_type(
        &self,
        tool: &str,
        _: Option<&BTreeMap<String, Value>>,
        arg_types: &BTreeMap<String, Ty>,
    ) -> Option<Ty> {
        (tool == "draw").then(|| {
            let drawn_ty = match arg_types.get("from") {
                Some(Ty::List(elem)) => Ty::List(elem.clone()),
                _ => Ty::List(Box::new(Ty::Any)),
            };
            closed_obj([
                ("drawn", drawn_ty),
                ("seed", Ty::Str),
                ("sources", Ty::List(Box::new(Ty::Str))),
            ])
        })
    }
    fn schema(&self, name: &str) -> Option<Value> {
        (name == "draw").then(|| {
            reagent::object_schema(
                &[
                    ("from", json!({"type": "array", "minItems": 1, "maxItems": 10000})),
                    ("count", json!({"type": "integer", "minimum": 1, "maximum": 10000})),
                    ("distinct_by", json!({"type": "string", "minLength": 1, "maxLength": 4096})),
                ],
                &["from", "count"],
            )
        })
    }
    fn authorize(
        &self,
        _: Option<&str>,
        name: &str,
        _: &Value,
        _: &Authority,
    ) -> Result<(), Fail> {
        // `lot.draw` reads nothing outside the run, so it needs no grant.
        if name == "draw" {
            Ok(())
        } else {
            Err(Fail::Failed(format!("reagent `lot` has no tool `{name}`")))
        }
    }
    fn call(
        &self,
        root: Option<&str>,
        name: &str,
        args: &Value,
        auth: &Authority,
    ) -> Result<Value, Fail> {
        self.authorize(root, name, args, auth)?;
        match name {
            "draw" => {
                let limit = auth
                    .config
                    .map_or(crate::stdlib::DEFAULT_DATA_BYTES, crate::util::Config::data_bytes);
                draw_with_limit(args, auth.summon_id.unwrap_or("direct"), DEFAULT_SOURCES, limit)
            }
            other => Err(Fail::Failed(format!("reagent `lot` has no tool `{other}`"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn distinct_by_keys_are_capped_by_the_owner_data_limit() {
        let big = "k".repeat(30_000);
        let from: Vec<Value> = (0..10).map(|i| json!({"s": format!("{i}{big}")})).collect();
        let args = json!({"from": from, "count": 2, "distinct_by": "[item.s, item.s]"});
        // Each key is about 60 KB; ten distinct keys exceed a 64 KiB limit in total.
        let err = draw_with_limit(&args, "sm-1", DEFAULT_SOURCES, 65_536).unwrap_err();
        let msg = format!("{err:?}");
        assert!(msg.contains("distinct keys of lot.draw `distinct_by`") && msg.contains("limits.data_bytes"), "{msg}");
        // The owner's larger limit is the one applied.
        draw_with_limit(&args, "sm-1", DEFAULT_SOURCES, 1 << 20).unwrap();
        // A single key past the limit is refused while it is built.
        let wide = json!({"from": from, "count": 2, "distinct_by": "[item.s, item.s, item.s]"});
        let msg = format!("{:?}", draw_with_limit(&wide, "sm-1", DEFAULT_SOURCES, 65_536).unwrap_err());
        assert!(msg.contains("list built with `[...]`"), "{msg}");
    }

    fn pool() -> Value {
        json!([
            {"model": "mock/qwen-a", "family": "qwen"},
            {"model": "mock/qwen-b", "family": "qwen"},
            {"model": "mock/gemma-a", "family": "gemma"},
            {"model": "mock/llama-a", "family": "llama"},
            {"model": "mock/mistral-a", "family": "mistral"},
            {"model": "mock/phi-a", "family": "phi"},
        ])
    }

    #[test]
    fn draw_returns_shape_enforces_distinct_by_and_fails_when_impossible() {
        let args = json!({
            "from": pool(),
            "count": 5,
            "distinct_by": "item.family"
        });
        let out = draw_with_sources(&args, "sm-1", DEFAULT_SOURCES).unwrap();
        let drawn = out["drawn"].as_array().unwrap();
        assert_eq!(drawn.len(), 5);
        assert_eq!(out["seed"].as_str().unwrap().len(), 64);
        assert_eq!(out["sources"], json!(["os_csprng", "run_id", "step_inputs"]));

        // No two drawn judges share a family.
        let families: HashSet<&str> = drawn
            .iter()
            .map(|j| j["family"].as_str().unwrap())
            .collect();
        assert_eq!(families.len(), 5, "families must all be distinct: {drawn:?}");

        // Impossible constraint: only 5 distinct families exist, cannot draw 6.
        let impossible = json!({
            "from": pool(),
            "count": 6,
            "distinct_by": "item.family"
        });
        let err = draw_with_sources(&impossible, "sm-1", DEFAULT_SOURCES).unwrap_err();
        assert!(
            err.message().contains("only 5 distinct group(s)"),
            "{}",
            err.message()
        );

        // Drawing more than pool length fails clearly.
        let too_many = json!({"from": ["a", "b"], "count": 3});
        let err2 = draw_with_sources(&too_many, "sm-1", DEFAULT_SOURCES).unwrap_err();
        assert!(err2.message().contains("pool of 2"), "{}", err2.message());
    }

    #[test]
    fn two_live_draws_have_distinct_seeds() {
        let args = json!({"from": pool(), "count": 4, "distinct_by": "item.family"});
        let a = draw_with_sources(&args, "sm-a", DEFAULT_SOURCES).unwrap();
        let b = draw_with_sources(&args, "sm-a", DEFAULT_SOURCES).unwrap();
        assert_ne!(a["seed"], b["seed"], "OS CSPRNG must produce distinct seeds");
    }

    #[test]
    fn extra_entropy_source_changes_seed() {
        struct FixedSource;
        impl EntropySource for FixedSource {
            fn contribute(&self, _: &DrawContext<'_>) -> Result<EntropyContribution, Fail> {
                Ok(EntropyContribution {
                    name: "fixed_test",
                    bytes: [7u8; 32],
                })
            }
        }
        let args = json!({"from": ["a", "b", "c"], "count": 2});
        let base_sources: &[&dyn EntropySource] = &[&RunIdSource, &StepInputsSource];
        let ext_sources: &[&dyn EntropySource] = &[&RunIdSource, &StepInputsSource, &FixedSource];
        let r1 = draw_with_sources(&args, "sm-x", base_sources).unwrap();
        let r2 = draw_with_sources(&args, "sm-x", ext_sources).unwrap();
        assert_ne!(r1["seed"], r2["seed"]);
        assert_eq!(r2["sources"], json!(["run_id", "step_inputs", "fixed_test"]));
    }

    #[test]
    fn whet_r31_seed_stream_uses_fourth_u64_before_rehashing() {
        // Kills foil-summonr-12839336 (L136: self.pos + 8 > 32 -> >= 32)
        let seed = [0x5au8; 32];
        let mut h = Sha256::new();
        h.update(seed);
        h.update(0u64.to_be_bytes());
        let block0: [u8; 32] = h.finalize().into();
        let expected_fourth = u64::from_be_bytes(block0[24..32].try_into().unwrap());

        let mut stream = SeedStream::new(seed);
        let _ = stream.next_u64();
        let _ = stream.next_u64();
        let _ = stream.next_u64();
        let fourth = stream.next_u64();
        assert_eq!(fourth, expected_fourth);
        assert_eq!(stream.counter, 1, "block 0 must serve all 4 u64 chunks before incrementing counter");
    }

    #[test]
    fn r23_0006_distinct_by_duplicate_keys_step_inputs_caps_and_empty_sources() {
        // 1. Repeated identical large keys must still trip limits.data_bytes.
        let big = "k".repeat(30_000);
        let from: Vec<Value> = (0..5).map(|_| json!({"s": big})).collect();
        let args = json!({"from": from, "count": 1, "distinct_by": "item.s"});
        let err = draw_with_limit(&args, "sm-dup", DEFAULT_SOURCES, 65_536).unwrap_err();
        let msg = format!("{err:?}");
        assert!(msg.contains("distinct keys of lot.draw"), "{msg}");

        // 2. StepInputsSource caps serialized args size without unbounded allocation.
        let huge_args = json!({"from": ["x".repeat(5000)], "count": 1});
        let err = draw_with_limit(&huge_args, "sm-huge", DEFAULT_SOURCES, 1024).unwrap_err();
        assert!(format!("{err:?}").contains("step inputs of lot.draw"));

        // 3. Enforce maxItems / maximum (10000) and reject unknown args keys.
        let unknown = json!({"from": ["a"], "count": 1, "extra": true});
        assert!(draw_with_sources(&unknown, "sm-u", DEFAULT_SOURCES).is_err());

        let too_many_items: Vec<Value> = (0..=MAX_LOT_ITEMS).map(|i| json!(i)).collect();
        let over_cap = json!({"from": too_many_items, "count": 1});
        assert!(draw_with_sources(&over_cap, "sm-cap", DEFAULT_SOURCES).is_err());

        let over_count = json!({"from": ["a"], "count": (MAX_LOT_ITEMS as u64) + 1});
        assert!(draw_with_sources(&over_count, "sm-cnt", DEFAULT_SOURCES).is_err());

        // 4. combine_sources and draw_with_limit must fail closed on empty sources.
        assert!(combine_sources(&[]).is_err());
        assert!(draw_with_sources(&json!({"from": ["a"], "count": 1}), "sm-e", &[]).is_err());
    }

    #[test]
    fn whet_r33_seed_stream_gen_range_rejects_exact_zone_boundary() {
        // Kills foil-summonr-cce30976 (L244: if v < zone -> if v <= zone)
        let bound: usize = 7;
        let b = bound as u64;
        let zone = u64::MAX - (u64::MAX % b);
        let mut buf = [0u8; 32];
        buf[0..8].copy_from_slice(&zone.to_be_bytes());
        buf[8..16].copy_from_slice(&1u64.to_be_bytes());
        let mut stream = SeedStream {
            seed: [0u8; 32],
            counter: 0,
            buf,
            pos: 0,
        };
        assert_eq!(
            stream.gen_range(bound),
            1,
            "v == zone must be rejected in favor of the next sample"
        );
    }

    #[test]
    fn whet_r36_stream_canonical_json_exact_bound_and_first_key_comma() {
        // Kills foil-summonr-9cfe57d1 (L66: if written > max_bytes -> if written >= max_bytes)
        // Kills foil-summonr-718651e3 (L90: if i > 0 -> if i >= 0)
        let rendered = canonical_json_bounded(&json!({"a": 1}), 7)
            .expect("exact max_bytes must succeed and omit leading comma");
        assert_eq!(rendered, r#"{"a":1}"#);
    }
}
