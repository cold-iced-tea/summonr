//! Pitch #6 — Anathem Concent Clock-Rate Isolation (`cloister`, `apert`, `orth`, `vow`).
//!
//! Plain Engineering Twins:
//! - `cloister`: stability-tier code boundary in `.scry-wards.toml` (outer daily-churn
//!   tier vs inner slow-clock kernel/crypto/codec/`SCHEMA_VERSION` tiers)
//! - `apert`: owner-opened change window in Rust (`summonr` auto-holds inward cloister
//!   writes outside an open `apert`, batches `offering`s, and verifies every `vow`
//!   before closing `apert`)
//! - `orth`: strict bijective wire boundary (`marain` + `leyline` rejecting loose prose,
//!   duplicate attributes, or unpinned payloads crossing cloister walls)
//! - `vow`: cross-cycle structural/behavioral invariant verified `clear` by `scry pierce`
//!   before `apert` closes
//!
//! Persistence: zero-migration atomic JSON sidecar `state/apert.json` (`0o700` dir,
//! `0o600` file, `PID + AtomicU64` + `create_new(true)`, symlink refusal).

use crate::immunity::{CantripCandidate, PierceVerdict, PierceVerifier, ScryPierceCli};
use crate::rpc::RpcErr;
use crate::sidecar::{
    read_json_file, redact_s7_text, refuse_symlink, validate_record_id, write_atomic_root_json,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

/// Default `apert` window duration: 1 hour (in ms).
pub const DEFAULT_APERT_DURATION_MS: i64 = 60 * 60 * 1000;
/// Maximum `apert` window duration: 24 hours (in ms).
pub const MAX_APERT_DURATION_MS: i64 = 24 * 60 * 60 * 1000;
/// Maximum number of queued batched offerings retained in `state/apert.json`.
pub const MAX_BATCHED_OFFERINGS: usize = 128;
/// Maximum `.scry-wards.toml` size read into memory (128 KiB).
pub const MAX_WARDS_TOML_BYTES: u64 = 128 * 1024;

/// A single queued inward write held outside an open `apert` window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BatchedOffering {
    pub offering_id: String,
    pub petition_id: String,
    pub operation: String,
    pub cloisters: Vec<String>,
    pub target_paths: Vec<String>,
    pub queued_at: i64,
}

/// Deterministic verification result for a single required `vow`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VowCheckResult {
    pub vow_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    pub verdict: String,
    pub passed: bool,
    pub mana_spent: u64,
}

/// Deterministic summary of a single-pass batched `apert close` check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApertCloseReport {
    pub apert_id: String,
    pub sealed: bool,
    pub close_passes: u64,
    pub mana_spent: u64,
    pub deterministic_vow_checks_first: bool,
    pub batched_sealed_count: usize,
    pub vow_results: Vec<VowCheckResult>,
    pub failing_vows: Vec<String>,
    pub checked_at: i64,
}

/// Deterministic `apert` state machine (`Closed` default vs `Open`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ApertState {
    #[default]
    Closed,
    Open {
        apert_id: String,
        cloisters: Vec<String>,
        opened_by: String,
        opened_at: i64,
        expires_at: i64,
        #[serde(default)]
        batched_offerings: Vec<BatchedOffering>,
        #[serde(default)]
        required_vows: Vec<String>,
    },
}

/// Persisted sidecar document at `state/apert.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApertFile {
    pub format: String,
    pub state: ApertState,
    #[serde(default)]
    pub batched_offerings: Vec<BatchedOffering>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_closed_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_close_report: Option<ApertCloseReport>,
}

impl Default for ApertFile {
    fn default() -> Self {
        Self {
            format: "summonr-apert/1".to_string(),
            state: ApertState::Closed,
            batched_offerings: Vec::new(),
            last_closed_at: None,
            last_close_report: None,
        }
    }
}

impl ApertFile {
    /// Returns `true` iff `apert` is currently `Open`, NOT expired (`now_ms < expires_at`),
    /// and explicitly covers `cloister`. Expired windows fail closed (`false`).
    pub fn is_open_for(&self, cloister: &str, now_ms: i64) -> bool {
        match &self.state {
            ApertState::Closed => false,
            ApertState::Open {
                cloisters,
                expires_at,
                ..
            } => {
                if now_ms >= *expires_at {
                    return false;
                }
                cloisters.iter().any(|c| c.eq_ignore_ascii_case(cloister))
            }
        }
    }

    /// Returns `true` if `state` is `Open` and not yet expired.
    pub fn is_effectively_open(&self, now_ms: i64) -> bool {
        match &self.state {
            ApertState::Closed => false,
            ApertState::Open { expires_at, .. } => now_ms < *expires_at,
        }
    }

    /// Returns `true` if `state` is `Open` but `now_ms >= expires_at`.
    pub fn is_expired(&self, now_ms: i64) -> bool {
        match &self.state {
            ApertState::Closed => false,
            ApertState::Open { expires_at, .. } => now_ms >= *expires_at,
        }
    }

    /// Queue a held inward cloister write as a batched `offering` (bounded).
    pub fn queue_offering(&mut self, offering: BatchedOffering) {
        self.batched_offerings.push(offering.clone());
        if self.batched_offerings.len() > MAX_BATCHED_OFFERINGS {
            let drain = self.batched_offerings.len() - MAX_BATCHED_OFFERINGS;
            self.batched_offerings.drain(0..drain);
        }
        if let ApertState::Open {
            batched_offerings, ..
        } = &mut self.state
        {
            batched_offerings.push(offering);
            if batched_offerings.len() > MAX_BATCHED_OFFERINGS {
                let drain = batched_offerings.len() - MAX_BATCHED_OFFERINGS;
                batched_offerings.drain(0..drain);
            }
        }
    }
}

/// Stability-tier cloister boundary declaration (from `.scry-wards.toml` or safe defaults).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloisterSpec {
    pub name: String,
    pub tier: String,
    #[serde(default)]
    pub clock_rank: u32,
    pub paths: Vec<String>,
    pub inward_requires_apert: bool,
    #[serde(default)]
    pub vows: Vec<String>,
}

/// Cross-cycle structural/behavioral invariant checked by `scry pierce`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VowSpec {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// Loaded cloister & vow policy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloisterPolicy {
    pub cloisters: Vec<CloisterSpec>,
    pub vows: Vec<VowSpec>,
    pub policy_source: String,
}

impl CloisterPolicy {
    /// Safe built-in defaults protecting slow-clock inner kernel/authority/schema/crypto/policy
    /// paths whenever `.scry-wards.toml` is absent or omits `[[cloister]]`.
    pub fn default_policy() -> Self {
        Self {
            cloisters: vec![
                CloisterSpec {
                    name: "inner-authority".to_string(),
                    tier: "millenarian".to_string(),
                    clock_rank: 3,
                    paths: vec![
                        "crates/summonr-authority".to_string(),
                        "crates/summonr-core/src/store.rs".to_string(),
                        "crates/summonr-core/src/epitaph.rs".to_string(),
                        "crates/summonr-core/src/keys.rs".to_string(),
                        "crates/summonr-core/src/tls.rs".to_string(),
                        "marain/src/codec.rs".to_string(),
                        ".scry-wards.toml".to_string(),
                    ],
                    inward_requires_apert: true,
                    vows: vec!["cloister-boundary".to_string()],
                },
            ],
            vows: vec![VowSpec {
                id: "cloister-boundary".to_string(),
                target: None,
                description: Some(
                    "Cross-cycle cloister boundary equivalence verified clear by scry pierce"
                        .to_string(),
                ),
            }],
            policy_source: "builtin-defaults".to_string(),
        }
    }

    /// Return all `inward_requires_apert` cloister names crossed by `target_paths`.
    pub fn matched_inward_cloisters(&self, target_paths: &[String]) -> Vec<String> {
        let mut matched = BTreeSet::new();
        for raw in target_paths {
            let norm = normalize_cloister_path(raw);
            if norm.is_empty() {
                continue;
            }
            for c in &self.cloisters {
                if !c.inward_requires_apert {
                    continue;
                }
                if c.paths.iter().any(|pat| path_matches_cloister(&norm, pat)) {
                    matched.insert(c.name.clone());
                }
            }
        }
        matched.into_iter().collect()
    }

    /// Collect all required vow IDs for a list of cloister names.
    pub fn required_vows_for(&self, cloister_names: &[String]) -> Vec<String> {
        let mut out = BTreeSet::new();
        for name in cloister_names {
            if let Some(c) = self
                .cloisters
                .iter()
                .find(|c| c.name.eq_ignore_ascii_case(name))
            {
                for v in &c.vows {
                    out.insert(v.clone());
                }
            }
        }
        if out.is_empty() {
            // Fail closed: an open apert always requires at least one verified vow
            // before sealing.
            out.insert("cloister-boundary".to_string());
        }
        out.into_iter().collect()
    }

    pub fn vow_spec(&self, vow_id: &str) -> VowSpec {
        self.vows
            .iter()
            .find(|v| v.id == vow_id)
            .cloned()
            .unwrap_or_else(|| VowSpec {
                id: vow_id.to_string(),
                target: None,
                description: None,
            })
    }
}

/// Load `.scry-wards.toml` from `repo_root` if present, strictly failing closed
/// if the file is symlinked, non-regular, oversized, unreadable, or malformed.
/// Always unions built-in kernel/authority/policy cloisters with repo cloisters
/// so repo config can never drop or weaken built-in protections.
pub fn load_cloister_policy_checked(repo_root: Option<&Path>) -> Result<CloisterPolicy, RpcErr> {
    let mut merged = CloisterPolicy::default_policy();
    let Some(root) = repo_root else {
        return Ok(merged);
    };
    refuse_symlink(root)?;
    let wards_path = root.join(".scry-wards.toml");
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    let file = match opts.open(&wards_path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(merged),
        #[cfg(unix)]
        Err(e) if e.raw_os_error() == Some(libc::ELOOP) => {
            return Err(RpcErr::invalid(format!(
                "refusing symlinked .scry-wards.toml at {}",
                wards_path.display()
            )));
        }
        Err(e) => {
            return Err(RpcErr::invalid(format!(
                "cannot open .scry-wards.toml at {}: {e}",
                wards_path.display()
            )));
        }
    };
    let meta = file.metadata().map_err(|e| {
        RpcErr::invalid(format!(
            "cannot inspect {}: {e}",
            wards_path.display()
        ))
    })?;
    if !meta.file_type().is_file() {
        return Err(RpcErr::invalid(format!(
            ".scry-wards.toml is not a regular file at {}",
            wards_path.display()
        )));
    }
    if meta.len() > MAX_WARDS_TOML_BYTES {
        return Err(RpcErr::invalid(format!(
            ".scry-wards.toml exceeds {MAX_WARDS_TOML_BYTES} bytes at {}",
            wards_path.display()
        )));
    }
    let mut buf = Vec::new();
    file.take(MAX_WARDS_TOML_BYTES + 1)
        .read_to_end(&mut buf)
        .map_err(|e| {
            RpcErr::invalid(format!(
                "cannot read .scry-wards.toml at {}: {e}",
                wards_path.display()
            ))
        })?;
    if buf.len() as u64 > MAX_WARDS_TOML_BYTES {
        return Err(RpcErr::invalid(format!(
            ".scry-wards.toml exceeds {MAX_WARDS_TOML_BYTES} bytes at {}",
            wards_path.display()
        )));
    }
    let text = String::from_utf8(buf).map_err(|e| {
        RpcErr::invalid(format!(
            ".scry-wards.toml is not valid UTF-8 at {}: {e}",
            wards_path.display()
        ))
    })?;
    let parsed = parse_scry_wards_toml_strict(&text).map_err(|why| {
        RpcErr::invalid(format!(
            "malformed .scry-wards.toml at {}: {why}",
            wards_path.display()
        ))
    })?;

    // Always union built-in cloisters with repo cloisters (never drop or weaken built-ins).
    union_policy(&mut merged, parsed);
    merged.policy_source = format!("builtin-defaults+{}", wards_path.display());
    Ok(merged)
}

/// Union `parsed`'s cloisters and vows into `merged`, never dropping or
/// weakening anything `merged` already has.
fn union_policy(merged: &mut CloisterPolicy, parsed: CloisterPolicy) {
    for rc in parsed.cloisters {
        if let Some(existing) = merged
            .cloisters
            .iter_mut()
            .find(|c| c.name.eq_ignore_ascii_case(&rc.name))
        {
            for p in rc.paths {
                if !existing.paths.contains(&p) {
                    existing.paths.push(p);
                }
            }
            for v in rc.vows {
                if !existing.vows.contains(&v) {
                    existing.vows.push(v);
                }
            }
            existing.inward_requires_apert =
                existing.inward_requires_apert || rc.inward_requires_apert;
        } else {
            merged.cloisters.push(rc);
        }
    }
    for rv in parsed.vows {
        if let Some(existing) = merged.vows.iter_mut().find(|v| v.id == rv.id) {
            if existing.target.is_none() {
                existing.target = rv.target;
            }
            if existing.description.is_none() {
                existing.description = rv.description;
            }
        } else {
            merged.vows.push(rv);
        }
    }
}

/// The built-in cloisters unioned with every given repository's
/// `.scry-wards.toml`. Any repository whose wards file is unreadable or
/// malformed fails the whole load (fail closed).
pub fn load_cloister_policy_union(repo_roots: &[PathBuf]) -> Result<CloisterPolicy, RpcErr> {
    let mut merged = CloisterPolicy::default_policy();
    let mut sources = vec!["builtin-defaults".to_string()];
    for root in repo_roots {
        let repo = load_cloister_policy_checked(Some(root))?;
        if repo.policy_source != CloisterPolicy::default_policy().policy_source {
            sources.push(root.join(".scry-wards.toml").display().to_string());
        }
        union_policy(&mut merged, repo);
    }
    merged.policy_source = sources.join("+");
    Ok(merged)
}

/// Load `.scry-wards.toml` from `repo_root` if present (refusing symlinks and
/// oversized/malformed files), always unioning built-in kernel/authority/policy
/// cloisters with repo cloisters.
pub fn load_cloister_policy(repo_root: Option<&Path>) -> CloisterPolicy {
    load_cloister_policy_checked(repo_root).unwrap_or_else(|_| CloisterPolicy::default_policy())
}

/// Deterministic zero-dependency parser for `.scry-wards.toml` `[[cloister]]` and `[[vow]]` tables.
pub fn parse_scry_wards_toml(text: &str) -> CloisterPolicy {
    parse_scry_wards_toml_strict(text).unwrap_or_else(|_| CloisterPolicy {
        cloisters: Vec::new(),
        vows: Vec::new(),
        policy_source: ".scry-wards.toml".to_string(),
    })
}

/// Strict zero-dependency parser for `.scry-wards.toml` that fails closed on
/// syntax errors, unbalanced brackets/quotes, or malformed cloister/vow tables.
pub fn parse_scry_wards_toml_strict(text: &str) -> Result<CloisterPolicy, String> {
    enum Section {
        None,
        Cloister(BTreeMap<String, String>),
        Vow(BTreeMap<String, String>),
    }

    let mut cloisters = Vec::new();
    let mut vows = Vec::new();
    let mut current = Section::None;

    let flush = |sec: Section,
                 cloisters: &mut Vec<CloisterSpec>,
                 vows: &mut Vec<VowSpec>|
     -> Result<(), String> {
        match sec {
            Section::None => Ok(()),
            Section::Cloister(map) => {
                let name = map
                    .get("name")
                    .or_else(|| map.get("id"))
                    .map(|s| unquote_toml_str_strict(s))
                    .transpose()?
                    .unwrap_or_default();
                if name.is_empty() {
                    return Err("[[cloister]] entry missing non-empty name".into());
                }
                let tier = map
                    .get("tier")
                    .map(|s| unquote_toml_str_strict(s))
                    .transpose()?
                    .unwrap_or_else(|| "centenarian".to_string());
                let clock_rank = match map.get("clock_rank") {
                    Some(s) => s
                        .trim()
                        .parse::<u32>()
                        .map_err(|_| format!("invalid clock_rank `{s}` in cloister `{name}`"))?,
                    None => match tier.as_str() {
                        "outer" => 0,
                        "decennarian" => 1,
                        "millenarian" => 3,
                        _ => 2,
                    },
                };
                let inward_requires_apert = match map.get("inward_requires_apert") {
                    Some(s) => match s.trim() {
                        "true" => true,
                        "false" => false,
                        other => {
                            return Err(format!(
                                "invalid inward_requires_apert `{other}` in cloister `{name}`"
                            ));
                        }
                    },
                    None => tier != "outer",
                };
                let paths = match map.get("paths") {
                    Some(s) => {
                        let t = s.trim();
                        if !t.starts_with('[') || !t.ends_with(']') {
                            return Err(format!(
                                "invalid paths array in cloister `{name}`"
                            ));
                        }
                        parse_toml_string_array_strict(t)?
                    }
                    None => Vec::new(),
                };
                let vow_ids = match map.get("vows") {
                    Some(s) => {
                        let t = s.trim();
                        if !t.starts_with('[') || !t.ends_with(']') {
                            return Err(format!(
                                "invalid vows array in cloister `{name}`"
                            ));
                        }
                        parse_toml_string_array_strict(t)?
                    }
                    None => Vec::new(),
                };
                cloisters.push(CloisterSpec {
                    name,
                    tier,
                    clock_rank,
                    paths,
                    inward_requires_apert,
                    vows: vow_ids,
                });
                Ok(())
            }
            Section::Vow(map) => {
                let id = map
                    .get("id")
                    .or_else(|| map.get("name"))
                    .map(|s| unquote_toml_str_strict(s))
                    .transpose()?
                    .unwrap_or_default();
                if id.is_empty() {
                    return Err("[[vow]] entry missing non-empty id".into());
                }
                let target = map
                    .get("target")
                    .or_else(|| map.get("pierce_target"))
                    .or_else(|| map.get("path"))
                    .map(|s| unquote_toml_str_strict(s))
                    .transpose()?
                    .filter(|s| !s.is_empty());
                let description = map
                    .get("description")
                    .map(|s| unquote_toml_str_strict(s))
                    .transpose()?
                    .filter(|s| !s.is_empty());
                vows.push(VowSpec {
                    id,
                    target,
                    description,
                });
                Ok(())
            }
        }
    };

    // Join multiline arrays (e.g. `paths = [\n "a",\n "b"\n]`) before line parsing.
    let mut logical_lines = Vec::new();
    let mut accum = String::new();
    let mut bracket_depth: i32 = 0;
    for raw_line in text.lines() {
        let stripped = strip_toml_comment(raw_line).trim();
        if stripped.is_empty() && bracket_depth == 0 {
            continue;
        }
        if !accum.is_empty() {
            accum.push(' ');
        }
        accum.push_str(stripped);
        let mut in_quote = false;
        let mut quote_ch = '\0';
        let mut escaped = false;
        for ch in stripped.chars() {
            if in_quote {
                if escaped {
                    escaped = false;
                } else if quote_ch == '"' && ch == '\\' {
                    escaped = true;
                } else if ch == quote_ch {
                    in_quote = false;
                }
            } else if ch == '"' || ch == '\'' {
                in_quote = true;
                quote_ch = ch;
            } else if ch == '[' {
                bracket_depth += 1;
            } else if ch == ']' {
                bracket_depth -= 1;
                if bracket_depth < 0 {
                    return Err("unbalanced closing bracket `]`".into());
                }
            }
        }
        if in_quote {
            return Err(format!("unterminated string literal on line `{stripped}`"));
        }
        if bracket_depth == 0 {
            logical_lines.push(std::mem::take(&mut accum));
        }
    }
    if bracket_depth != 0 {
        return Err("unterminated array `[` in .scry-wards.toml".into());
    }
    if !accum.is_empty() {
        logical_lines.push(accum);
    }

    for line in logical_lines {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed == "[[cloister]]" {
            flush(current, &mut cloisters, &mut vows)?;
            current = Section::Cloister(BTreeMap::new());
            continue;
        }
        if trimmed == "[[vow]]" {
            flush(current, &mut cloisters, &mut vows)?;
            current = Section::Vow(BTreeMap::new());
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            let inner = trimmed.trim_matches(|c| c == '[' || c == ']').trim();
            if inner.is_empty() {
                return Err(format!("empty section header `{trimmed}`"));
            }
            flush(current, &mut cloisters, &mut vows)?;
            current = Section::None;
            continue;
        }
        if let Some((k, v)) = trimmed.split_once('=') {
            let key = k.trim().to_string();
            let val = v.trim().to_string();
            if key.is_empty()
                || val.is_empty()
                || !key
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'.')
            {
                return Err(format!("malformed key-value assignment `{trimmed}`"));
            }
            match &mut current {
                Section::Cloister(m) | Section::Vow(m) => {
                    m.insert(key, val);
                }
                Section::None => {}
            }
        } else {
            return Err(format!("unexpected malformed line `{trimmed}`"));
        }
    }
    flush(current, &mut cloisters, &mut vows)?;

    Ok(CloisterPolicy {
        cloisters,
        vows,
        policy_source: ".scry-wards.toml".to_string(),
    })
}

fn strip_toml_comment(line: &str) -> &str {
    let mut in_quote = false;
    let mut quote_ch = '\0';
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if in_quote {
            if escaped {
                escaped = false;
            } else if quote_ch == '"' && ch == '\\' {
                escaped = true;
            } else if ch == quote_ch {
                in_quote = false;
            }
        } else if ch == '"' || ch == '\'' {
            in_quote = true;
            quote_ch = ch;
        } else if ch == '#' {
            return &line[..idx];
        }
    }
    line
}

fn unescape_toml_basic_str(inner: &str) -> Result<String, String> {
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some('"') => out.push('"'),
            Some('\\') => out.push('\\'),
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('t') => out.push('\t'),
            Some('b') => out.push('\u{0008}'),
            Some('f') => out.push('\u{000C}'),
            Some('u') => {
                let hex: String = chars.by_ref().take(4).collect();
                if hex.len() != 4 {
                    return Err(format!("incomplete \\u escape `\\u{hex}`"));
                }
                let cp = u32::from_str_radix(&hex, 16)
                    .map_err(|_| format!("invalid \\u escape `\\u{hex}`"))?;
                let decoded = char::from_u32(cp)
                    .ok_or_else(|| format!("invalid Unicode scalar `\\u{hex}`"))?;
                out.push(decoded);
            }
            Some('U') => {
                let hex: String = chars.by_ref().take(8).collect();
                if hex.len() != 8 {
                    return Err(format!("incomplete \\U escape `\\U{hex}`"));
                }
                let cp = u32::from_str_radix(&hex, 16)
                    .map_err(|_| format!("invalid \\U escape `\\U{hex}`"))?;
                let decoded = char::from_u32(cp)
                    .ok_or_else(|| format!("invalid Unicode scalar `\\U{hex}`"))?;
                out.push(decoded);
            }
            Some(other) => return Err(format!("unsupported TOML escape `\\{other}`")),
            None => return Err("dangling backslash escape in TOML string".into()),
        }
    }
    Ok(out)
}

fn unquote_toml_str_strict(s: &str) -> Result<String, String> {
    let t = s.trim();
    if t.starts_with('"') && t.ends_with('"') && t.len() >= 2 {
        unescape_toml_basic_str(&t[1..t.len() - 1])
    } else if t.starts_with('\'') && t.ends_with('\'') && t.len() >= 2 {
        Ok(t[1..t.len() - 1].to_string())
    } else {
        Ok(t.to_string())
    }
}

fn parse_toml_string_array_strict(s: &str) -> Result<Vec<String>, String> {
    let t = s.trim();
    let inner = t
        .strip_prefix('[')
        .and_then(|x| x.strip_suffix(']'))
        .unwrap_or(t);
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_quote = false;
    let mut quote_ch = '\0';
    let mut escaped = false;
    let mut saw_quoted = false;
    for ch in inner.chars() {
        if in_quote {
            if escaped {
                cur.push(ch);
                escaped = false;
            } else if quote_ch == '"' && ch == '\\' {
                cur.push(ch);
                escaped = true;
            } else if ch == quote_ch {
                in_quote = false;
                if quote_ch == '"' {
                    let unescaped = unescape_toml_basic_str(&cur)?;
                    out.push(unescaped);
                } else {
                    out.push(cur.clone());
                }
                cur.clear();
                saw_quoted = true;
            } else {
                cur.push(ch);
            }
        } else if ch == '"' || ch == '\'' {
            if !cur.trim().is_empty() || saw_quoted {
                return Err(format!("unexpected string token in TOML array `{t}`"));
            }
            in_quote = true;
            quote_ch = ch;
        } else if ch == ',' {
            if !saw_quoted {
                let item = cur.trim();
                if !item.is_empty() {
                    out.push(item.to_string());
                }
            }
            cur.clear();
            saw_quoted = false;
        } else if !ch.is_whitespace() {
            if saw_quoted {
                return Err(format!("unexpected trailing token after string in TOML array `{t}`"));
            }
            cur.push(ch);
        }
    }
    if in_quote {
        return Err(format!("unterminated string in TOML array `{t}`"));
    }
    if !saw_quoted {
        let item = cur.trim();
        if !item.is_empty() {
            out.push(item.to_string());
        }
    }
    Ok(out)
}

// --------------------------------------------------- path normalization & diff

/// Lexically normalize a path for cloister matching:
/// - converts `\` to `/`
/// - resolves `.` and `..` segments cleanly so `docs/../crates/summonr-core/src/store.rs`
///   resolves to `crates/summonr-core/src/store.rs`
/// - strips leading `/` and redundant slashes
pub fn normalize_cloister_path(raw: &str) -> String {
    let cleaned = raw.trim().replace('\\', "/");
    let mut parts: Vec<&str> = Vec::new();
    for seg in cleaned.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    parts.join("/")
}

/// Case-insensitive cloister path match supporting directory prefixes, exact files,
/// simple `*` wildcards, and segment-aligned suffixes for absolute repo paths.
pub fn path_matches_cloister(normalized_path: &str, pattern: &str) -> bool {
    let path_l = normalize_cloister_path(normalized_path).to_ascii_lowercase();
    let pat_norm = normalize_cloister_path(pattern).to_ascii_lowercase();
    if pat_norm.is_empty() || path_l.is_empty() {
        return false;
    }
    if pat_norm.contains('*') {
        let dir_pat = format!("{pat_norm}/*");
        if glob_match_ci(&pat_norm, &path_l) || glob_match_ci(&dir_pat, &path_l) {
            return true;
        }
        // TH4: ancestor directory of a glob cloister pattern (e.g. `crates` for `crates/summonr-core/*.rs`).
        let lit_prefix = pat_norm
            .split('*')
            .next()
            .unwrap_or("")
            .trim_end_matches('/');
        if !lit_prefix.is_empty()
            && (lit_prefix == path_l || lit_prefix.starts_with(&format!("{path_l}/")))
        {
            return true;
        }
        // Also match segment-aligned suffixes for absolute repo paths
        // (e.g. `/repo/crates/summonr-core/src/store.rs` against `crates/summonr-core/src/*.rs`).
        for (idx, b) in path_l.bytes().enumerate() {
            if b == b'/' && idx + 1 < path_l.len() {
                let suffix = &path_l[idx + 1..];
                if glob_match_ci(&pat_norm, suffix)
                    || glob_match_ci(&dir_pat, suffix)
                    || (!lit_prefix.is_empty()
                        && (lit_prefix == suffix || lit_prefix.starts_with(&format!("{suffix}/"))))
                {
                    return true;
                }
            }
        }
        return false;
    }
    // TH4: bidirectional prefix match — token inside cloister OR cloister inside token.
    if path_l == pat_norm
        || path_l.starts_with(&format!("{pat_norm}/"))
        || pat_norm.starts_with(&format!("{path_l}/"))
    {
        return true;
    }
    // Also match when an absolute repo path ends with or contains `/<pat_norm>`
    // on a path segment boundary (e.g. `/tmp/repo/crates/summonr-core/src/store.rs`),
    // OR when a segment-aligned suffix of `path_l` is a directory ancestor of `pat_norm`
    // (e.g. `/tmp/plain/crates` for `crates/summonr-authority`).
    let needle = format!("/{pat_norm}");
    if let Some(pos) = path_l.find(&needle) {
        let after = pos + needle.len();
        if after == path_l.len() || path_l.as_bytes().get(after) == Some(&b'/') {
            return true;
        }
    }
    for (idx, b) in path_l.bytes().enumerate() {
        if b == b'/' && idx + 1 < path_l.len() {
            let suffix = &path_l[idx + 1..];
            if pat_norm.starts_with(&format!("{suffix}/")) {
                return true;
            }
        }
    }
    false
}

fn glob_match_ci(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_p, mut star_t) = (None, 0usize);
    while ti < t.len() {
        if pi < p.len() && p[pi] == t[ti] {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_p = Some(pi);
            pi += 1;
            star_t = ti;
        } else if let Some(sp) = star_p {
            pi = sp + 1;
            star_t += 1;
            ti = star_t;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// Extract target file paths from unified diff headers (`---`, `+++`, `diff --git`,
/// `rename from`, `rename to`), stripping `a/` and `b/` prefixes, quotes, and
/// trailing timestamps, and ignoring `/dev/null`.
pub fn extract_patch_paths(patch: &str) -> Vec<String> {
    let mut out = BTreeSet::new();
    for line in patch.lines() {
        if let Some(rest) = line.strip_prefix("--- ").or_else(|| line.strip_prefix("+++ ")) {
            if let Some(p) = clean_diff_header_path(rest) {
                out.insert(p);
            }
        } else if let Some(rest) = line.strip_prefix("diff --git ") {
            for part in split_diff_git_paths(rest) {
                if let Some(p) = clean_diff_header_path(part) {
                    out.insert(p);
                }
            }
        } else if let Some(rest) = line
            .strip_prefix("rename from ")
            .or_else(|| line.strip_prefix("rename to "))
        {
            if let Some(p) = clean_diff_header_path(rest) {
                out.insert(p);
            }
        }
    }
    out.into_iter().collect()
}

fn split_diff_git_paths(rest: &str) -> Vec<&str> {
    let s = rest.trim();
    if s.is_empty() {
        return Vec::new();
    }
    // Handle C-quoted left and/or right tokens cleanly (including spaces inside quotes).
    if s.starts_with('"') {
        let mut out = Vec::new();
        let mut cur = s;
        for _ in 0..2 {
            cur = cur.trim_start();
            if cur.is_empty() {
                break;
            }
            if cur.starts_with('"') {
                if let Some(end) = find_c_quoted_end(cur) {
                    out.push(&cur[..=end]);
                    cur = &cur[end + 1..];
                    continue;
                }
            }
            out.push(cur);
            break;
        }
        return out;
    }
    // Unquoted `diff --git <left> <right>` where paths may contain spaces.
    // Look for a boundary ` <prefix>/` or ` "<prefix>/` where prefix is a git diff prefix.
    let bytes = s.as_bytes();
    let mut candidates = Vec::new();
    for i in 0..bytes.len() {
        if bytes[i] == b' ' {
            let tail = s[i + 1..].trim_start();
            let tail_unquoted = tail.strip_prefix('"').unwrap_or(tail);
            if has_git_diff_prefix(tail_unquoted) {
                let left = s[..i].trim();
                if !left.is_empty() && !tail.is_empty() {
                    candidates.push((left, tail));
                }
            }
        }
    }
    if let Some((left, right)) = candidates.iter().find(|(l, r)| {
        let l_clean = strip_git_diff_prefix(l.trim_matches('"'));
        let r_clean = strip_git_diff_prefix(r.trim_matches('"'));
        l_clean == r_clean
    }) {
        return vec![left, right];
    }
    if let Some((left, right)) = candidates.last() {
        return vec![left, right];
    }
    s.split_whitespace().take(2).collect()
}

fn find_c_quoted_end(s: &str) -> Option<usize> {
    let mut escaped = false;
    for (idx, ch) in s.char_indices().skip(1) {
        if escaped {
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch == '"' {
            return Some(idx);
        }
    }
    None
}

fn unescape_git_c_quoted(inner: &str) -> String {
    let bytes = inner.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] != b'\\' || i + 1 >= bytes.len() {
            out.push(bytes[i]);
            i += 1;
            continue;
        }
        i += 1;
        match bytes[i] {
            b'\\' => {
                out.push(b'\\');
                i += 1;
            }
            b'"' => {
                out.push(b'"');
                i += 1;
            }
            b'a' => {
                out.push(0x07);
                i += 1;
            }
            b'b' => {
                out.push(0x08);
                i += 1;
            }
            b't' => {
                out.push(b'\t');
                i += 1;
            }
            b'n' => {
                out.push(b'\n');
                i += 1;
            }
            b'v' => {
                out.push(0x0b);
                i += 1;
            }
            b'f' => {
                out.push(0x0c);
                i += 1;
            }
            b'r' => {
                out.push(b'\r');
                i += 1;
            }
            b'0'..=b'7' => {
                let mut val: u16 = 0;
                let mut digits = 0usize;
                while i < bytes.len() && digits < 3 && (b'0'..=b'7').contains(&bytes[i]) {
                    val = val * 8 + u16::from(bytes[i] - b'0');
                    i += 1;
                    digits += 1;
                }
                out.push((val & 0xff) as u8);
            }
            other => {
                out.push(other);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn has_git_diff_prefix(s: &str) -> bool {
    matches!(
        s.as_bytes(),
        [b'a' | b'b' | b'i' | b'w' | b'c' | b'o', b'/', ..]
    )
}

fn strip_git_diff_prefix(s: &str) -> &str {
    if has_git_diff_prefix(s) {
        &s[2..]
    } else {
        s
    }
}

fn clean_diff_header_path(raw: &str) -> Option<String> {
    // Strip trailing tab+timestamp if present in unified diffs.
    let before_tab = raw.split('\t').next().unwrap_or("").trim();
    let decoded: String = if before_tab.starts_with('"') {
        if let Some(end) = find_c_quoted_end(before_tab) {
            unescape_git_c_quoted(&before_tab[1..end])
        } else {
            before_tab.trim_matches('"').to_string()
        }
    } else {
        before_tab.to_string()
    };
    let unquoted = decoded.trim();
    if unquoted.is_empty() || unquoted == "/dev/null" {
        return None;
    }
    let stripped = strip_git_diff_prefix(unquoted);
    let norm = normalize_cloister_path(stripped);
    if norm.is_empty() {
        None
    } else {
        Some(norm)
    }
}

const MAX_WRITE_ARG_SCAN_DEPTH: usize = 16;

fn push_candidate_path(out: &mut BTreeSet<String>, raw: &str, root: Option<&str>) {
    let norm = normalize_cloister_path(raw);
    if !norm.is_empty() {
        out.insert(norm);
    }
    if let Some(r) = root {
        let joined = normalize_cloister_path(&format!("{r}/{raw}"));
        if !joined.is_empty() {
            out.insert(joined);
        }
    }
}

fn extract_cmd_tokens(raw: &str, root: Option<&str>, out: &mut BTreeSet<String>) {
    for part in raw.split(|c: char| c.is_whitespace() || matches!(c, ';' | '|' | '&' | '<' | '>' | '(' | ')')) {
        let tok = part.trim_matches(|c: char| matches!(c, '"' | '\'' | ',' | '`'));
        if tok.is_empty() {
            continue;
        }
        push_candidate_path(out, tok, root);
        if let Some((_, rhs)) = tok.split_once('=') {
            let rhs_clean = rhs.trim_matches(|c: char| matches!(c, '"' | '\'' | ',' | '`'));
            if !rhs_clean.is_empty() {
                push_candidate_path(out, rhs_clean, root);
            }
        }
    }
}

fn walk_write_target_paths(
    val: &Value,
    depth: usize,
    inherited_root: Option<&str>,
    out: &mut BTreeSet<String>,
) -> Result<(), &'static str> {
    if depth >= MAX_WRITE_ARG_SCAN_DEPTH {
        return Err("write_arg_scan_depth_exceeded");
    }
    match val {
        Value::Object(obj) => {
            let local_root = obj.get("root").and_then(Value::as_str).or(inherited_root);

            for key in [
                "path",
                "file",
                "filepath",
                "file_path",
                "target",
                "dest",
                "destination",
                "to",
                "from",
                "output",
                "out",
            ] {
                if let Some(val) = obj.get(key).and_then(Value::as_str) {
                    push_candidate_path(out, val, local_root);
                }
            }
            for key in ["paths", "files", "targets"] {
                if let Some(arr) = obj.get(key).and_then(Value::as_array) {
                    for item in arr {
                        if let Some(val) = item.as_str() {
                            push_candidate_path(out, val, local_root);
                        }
                    }
                }
            }
            for key in ["patch", "diff"] {
                if let Some(patch) = obj.get(key).and_then(Value::as_str) {
                    for p in extract_patch_paths(patch) {
                        push_candidate_path(out, &p, local_root);
                    }
                }
            }
            for key in ["cmd", "command", "argv", "args", "script"] {
                match obj.get(key) {
                    Some(Value::String(s)) => extract_cmd_tokens(s, local_root, out),
                    Some(Value::Array(arr)) => {
                        for item in arr {
                            if let Some(tok) = item.as_str() {
                                extract_cmd_tokens(tok, local_root, out);
                            }
                        }
                    }
                    _ => {}
                }
            }

            // Recurse into all nested objects/arrays up to MAX_WRITE_ARG_SCAN_DEPTH.
            for child in obj.values() {
                if child.is_object() || child.is_array() {
                    walk_write_target_paths(child, depth + 1, local_root, out)?;
                }
            }
        }
        Value::Array(arr) => {
            for item in arr {
                walk_write_target_paths(item, depth + 1, inherited_root, out)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// Checked variant of [`extract_write_target_paths`] that fails closed with
/// `Err("write_arg_scan_depth_exceeded")` if write arguments nest beyond
/// `MAX_WRITE_ARG_SCAN_DEPTH`, preventing deeply nested payloads from hiding
/// inward cloister targets.
pub fn extract_write_target_paths_checked(
    _op: &str,
    args: &Value,
) -> Result<Vec<String>, &'static str> {
    let mut out = BTreeSet::new();
    walk_write_target_paths(args, 0, None, &mut out)?;
    Ok(out.into_iter().collect())
}

/// Extract all candidate target file paths from any write operation's arguments,
/// recursively scanning nested JSON objects/arrays (bounded depth), `path`/`root`,
/// `file`/`target`/`dest`/`to`/`from`, `paths`/`files` arrays, `cmd`/`argv` tokens,
/// and unified `patch`/`diff` headers.
pub fn extract_write_target_paths(_op: &str, args: &Value) -> Vec<String> {
    let mut out = BTreeSet::new();
    let _ = walk_write_target_paths(args, 0, None, &mut out);
    out.into_iter().collect()
}

// ------------------------------------------------------------- vow verification

/// Deterministic 0-token verifier for cross-cycle `vow` invariants (`scry pierce`).
pub trait VowVerifier {
    fn verify_vow(&self, vow: &VowSpec, repo_root: Option<&Path>) -> PierceVerdict;
}

/// Real `scry pierce` CLI vow verifier (locked exit `0` + `"clear"` ONLY;
/// exit `1` = `Glamour`, exit `3` = `Unfathomed`, missing binary / exit `2` = `Unfathomed`).
#[derive(Debug, Clone, Default)]
pub struct ScryVowCli {
    pub pierce: ScryPierceCli,
}

impl VowVerifier for ScryVowCli {
    fn verify_vow(&self, vow: &VowSpec, repo_root: Option<&Path>) -> PierceVerdict {
        let dummy_candidate = CantripCandidate {
            candidate_id: format!("vow-{}", vow.id),
            name: vow.id.clone(),
            target_banes: Vec::new(),
            match_pattern: crate::immunity::AspectPattern::default(),
            action: "vow".to_string(),
            pierce_target: vow.target.clone(),
        };
        self.pierce.pierce(&dummy_candidate, repo_root)
    }
}

/// Evaluate all required `vow`s deterministically at 0 mana FIRST, and prepare
/// a single batched multi-item `apert close` report (Exp 22 refinement: never
/// run per-offering LLM vow audits).
pub fn evaluate_apert_close(
    apert_id: &str,
    required_vows: &[String],
    batched_count: usize,
    policy: &CloisterPolicy,
    repo_root: Option<&Path>,
    verifier: &dyn VowVerifier,
    now_ms: i64,
) -> ApertCloseReport {
    let mut unique_vows = BTreeSet::new();
    for v in required_vows {
        if !v.trim().is_empty() {
            unique_vows.insert(v.trim().to_string());
        }
    }
    if unique_vows.is_empty() {
        unique_vows.insert("cloister-boundary".to_string());
    }

    let mut vow_results = Vec::with_capacity(unique_vows.len());
    let mut failing_vows = Vec::new();
    for vow_id in unique_vows {
        let spec = policy.vow_spec(&vow_id);
        let verdict = verifier.verify_vow(&spec, repo_root);
        let passed = verdict == PierceVerdict::Clear;
        if !passed {
            failing_vows.push(vow_id.clone());
        }
        vow_results.push(VowCheckResult {
            vow_id,
            target: spec.target,
            verdict: verdict.as_str().to_string(),
            passed,
            mana_spent: 0,
        });
    }

    let sealed = failing_vows.is_empty();
    ApertCloseReport {
        apert_id: apert_id.to_string(),
        sealed,
        close_passes: 1,
        mana_spent: 0,
        deterministic_vow_checks_first: true,
        batched_sealed_count: if sealed { batched_count } else { 0 },
        vow_results,
        failing_vows,
        checked_at: now_ms,
    }
}

// --------------------------------------------------------- sidecar persistence

pub fn apert_file_path(state_dir: &Path) -> PathBuf {
    state_dir.join("apert.json")
}

pub fn load_apert_file(state_dir: &Path) -> Result<ApertFile, RpcErr> {
    let path = apert_file_path(state_dir);
    refuse_symlink(state_dir)?;
    refuse_symlink(&path)?;
    if !path.exists() {
        return Ok(ApertFile::default());
    }
    read_json_file(&path)
}

pub fn save_apert_file(state_dir: &Path, file: &ApertFile) -> Result<PathBuf, RpcErr> {
    write_atomic_root_json(state_dir, "apert", file)
}

/// Sanitize and validate a cloister name.
pub fn validate_cloister_name(name: &str) -> Result<String, RpcErr> {
    let clean = redact_s7_text(name.trim());
    validate_record_id(&clean, "cloister")?;
    Ok(clean)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn r20_0001_extract_patch_paths_unescapes_c_quoted_and_mnemonic_prefixes_and_spaces() {
        let patch = concat!(
            "diff --git \"a/crates/summonr-core/src/\\163tore.rs\" \"b/crates/summonr-core/src/\\163tore.rs\"\n",
            "--- \"a/crates/summonr-core/src/\\163tore.rs\"\n",
            "+++ \"b/crates/summonr-core/src/\\163tore.rs\"\n",
            "--- i/crates/summonr-core/src/apert.rs\n",
            "+++ w/crates/summonr-core/src/apert.rs\n",
            "--- c/crates/summonr-core/src/foqa.rs\n",
            "+++ o/crates/summonr-core/src/foqa.rs\n",
            "diff --git a/my dir/spaced file.rs b/my dir/spaced file.rs\n",
        );
        let paths = extract_patch_paths(patch);
        assert!(paths.contains(&"crates/summonr-core/src/store.rs".to_string()), "{paths:?}");
        assert!(paths.contains(&"crates/summonr-core/src/apert.rs".to_string()), "{paths:?}");
        assert!(paths.contains(&"crates/summonr-core/src/foqa.rs".to_string()), "{paths:?}");
        assert!(paths.contains(&"my dir/spaced file.rs".to_string()), "{paths:?}");
    }

    #[test]
    fn r20_0001_path_matches_cloister_glob_on_absolute_paths() {
        assert!(path_matches_cloister(
            "/repo/crates/summonr-core/src/store.rs",
            "crates/summonr-core/src/*.rs"
        ));
        assert!(path_matches_cloister(
            "repo/crates/summonr-core/src/store.rs",
            "crates/summonr-core/src/*.rs"
        ));
        assert!(!path_matches_cloister(
            "/repo/crates/summonr-core/src/store.txt",
            "crates/summonr-core/src/*.rs"
        ));
    }

    #[test]
    fn r20_0001_walk_write_target_paths_applies_local_root_to_patch() {
        let args = serde_json::json!({
            "root": "crates/summonr-core",
            "patch": "+++ b/src/store.rs\n"
        });
        let paths = extract_write_target_paths("patch.apply", &args);
        assert!(paths.contains(&"crates/summonr-core/src/store.rs".to_string()), "{paths:?}");
    }

    #[test]
    fn r20_0001_toml_parser_handles_escaped_quotes_and_hashes() {
        let toml = r#"
[[cloister]]
name = "esc\"cloister # not comment"
tier = "millenarian"
paths = ["crates/summonr-core/src/\"quoted\".rs", "crates/summonr-core/src/a\\b.rs"]
vows = ["vow-1"]

[[vow]]
id = "vow-1"
description = "preserve \"invariants\" # inline"
"#;
        let policy = parse_scry_wards_toml_strict(toml).expect("valid escaped toml");
        assert_eq!(policy.cloisters.len(), 1);
        assert_eq!(policy.cloisters[0].name, "esc\"cloister # not comment");
        assert_eq!(
            policy.cloisters[0].paths,
            vec![
                "crates/summonr-core/src/\"quoted\".rs".to_string(),
                "crates/summonr-core/src/a\\b.rs".to_string(),
            ]
        );
        assert_eq!(
            policy.vows[0].description.as_deref(),
            Some("preserve \"invariants\" # inline")
        );
    }

    #[cfg(unix)]
    #[test]
    fn r20_0001_load_cloister_policy_checked_refuses_symlink_and_fifo() {
        let base = std::env::temp_dir().join(format!(
            "summonr-apert-r20-{}-{}",
            std::process::id(),
            crate::util::now_ms()
        ));
        std::fs::create_dir_all(&base).unwrap();
        struct Cleanup(PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _guard = Cleanup(base.clone());

        let target = base.join("real.toml");
        std::fs::write(&target, "[[cloister]]\nname = \"x\"\n").unwrap();
        let wards = base.join(".scry-wards.toml");
        std::os::unix::fs::symlink(&target, &wards).unwrap();
        let err = load_cloister_policy_checked(Some(&base)).unwrap_err();
        assert!(err.message.contains("symlink"), "unexpected err: {err:?}");

        // Also refuse a FIFO (O_NONBLOCK prevents blocking; fstat rejects non-regular file).
        std::fs::remove_file(&wards).unwrap();
        let c_path = std::ffi::CString::new(wards.to_str().unwrap()).unwrap();
        let rc = unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) };
        assert_eq!(rc, 0, "mkfifo should succeed");
        let err = load_cloister_policy_checked(Some(&base)).unwrap_err();
        assert!(
            err.message.contains("not a regular file"),
            "unexpected FIFO err: {err:?}"
        );
    }
}
