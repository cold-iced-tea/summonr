//! Pure configuration schemas, limits, path layout, and pure query methods
//! shared across Summonr crates (no filesystem, SQLite, or HTTP client dependencies).

use crate::util::{expires_ms, parse_cost_microusd, parse_duration, parse_window, split_model};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::num::NonZeroU64;
use std::path::PathBuf;

pub const DEFAULT_DATA_BYTES: usize = 1_048_576;
pub const MIN_DATA_BYTES: usize = 65_536;
pub const MAX_DATA_BYTES: usize = 16_777_216;

pub const DEFAULT_SIGHT_MAX_BYTES: u64 = 10_485_760;
pub const DEFAULT_SIGHT_MAX_PER_STEP: usize = 8;

#[derive(Clone, Debug)]
pub struct Paths {
    pub runtime: PathBuf,
    pub state: PathBuf,
    pub config: PathBuf,
}

impl Paths {
    /// Whether this home uses the single-unit generation layout
    /// (`<home>/current/{state,config}`), where non-restored files (`backups/`,
    /// `core.lock`, `core.start.lock`, `core.log`, `run/`) live in `<home>`.
    pub fn is_generation_layout(&self) -> bool {
        self.state
            .parent()
            .and_then(|p| p.file_name())
            .is_some_and(|n| n == "current")
            && self.config.parent() == self.state.parent()
            && self.state.file_name() == Some("state".as_ref())
            && self.config.file_name() == Some("config".as_ref())
    }

    /// The single home directory when one is in use (`SUMMONR_HOME` or
    /// `--home`), or `None` for the XDG layout.
    pub fn home(&self) -> Option<PathBuf> {
        let parent = self.state.parent()?;
        if self.is_generation_layout() {
            return parent.parent().map(std::path::Path::to_path_buf);
        }
        (self.config.parent() == Some(parent)
            && self.state.file_name() == Some("state".as_ref())
            && self.config.file_name() == Some("config".as_ref()))
        .then(|| parent.to_path_buf())
    }

    pub fn socket(&self) -> PathBuf {
        self.runtime.join("core.sock")
    }

    pub fn db(&self) -> PathBuf {
        self.state.join("summonr.db")
    }

    /// One fixed core lock path (`<home>/core.lock`) for both flat and
    /// generation layouts so two binaries on one home always exclude each other.
    pub fn lock_path(&self) -> PathBuf {
        if let Some(h) = self.home() {
            return h.join("core.lock");
        }
        self.state.join("core.lock")
    }

    /// Cold-start serialization lock path: one fixed path (`<home>/core.start.lock`)
    /// for both flat and generation layouts.
    pub fn start_lock_path(&self) -> PathBuf {
        if let Some(h) = self.home() {
            return h.join("core.start.lock");
        }
        self.state.join("core.start.lock")
    }

    /// Core stderr log path.
    pub fn log_path(&self) -> PathBuf {
        if self.is_generation_layout() {
            if let Some(h) = self.home() {
                return h.join("core.log");
            }
        }
        self.state.join("core.log")
    }

    /// Pre-migration DB backups directory: outside `current/` in generation
    /// layout so rollbacks never touch pre-migration copies.
    pub fn backups_dir(&self) -> PathBuf {
        if self.is_generation_layout() {
            if let Some(h) = self.home() {
                return h.join("backups");
            }
        }
        self.state.join("backups")
    }

    /// Directory for the group-accessible `agent.sock` (mode `0750`), kept
    /// separate from `runtime` (`0700`) so `core.sock` stays owner-only.
    pub fn agent_socket_dir(&self, agents: &AgentsConfig) -> PathBuf {
        if let Some(dir) = &agents.dir {
            return PathBuf::from(dir);
        }
        if let Some(home) = self.home() {
            return home.join("agents");
        }
        self.runtime
            .parent()
            .unwrap_or(&self.runtime)
            .join("summonr-agents")
    }
}

#[derive(Deserialize, Default, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// `keyword` or `flag`: the spelling used in help and suggestions.
    pub style: Option<String>,
    /// Preferred inference model for the interactive demo.
    pub default_model: Option<String>,
    /// Models kept loaded in memory across runs (never unloaded; Ollama requests use `keep_alive: -1`).
    #[serde(default)]
    pub resident: Vec<String>,
    pub ollama_url: Option<String>,
    pub openai_url: Option<String>,
    pub anthropic_url: Option<String>,
    /// Named model providers (`<provider>/<model>`), each with a protocol `kind`,
    /// `url`, and optional `api_key_env`.
    #[serde(default)]
    pub providers: BTreeMap<String, ProviderConfig>,
    /// Owner-configured per-model token pricing (`<provider>/<model>` or `<provider>/*`).
    #[serde(default)]
    pub pricing: BTreeMap<String, PricingConfig>,
    /// Owner-configured shadow-cost rates for transaction costs (reported, never
    /// charged against a spending pool's monetary budget).
    #[serde(default)]
    pub shadow_costs: ShadowCostConfig,
    /// Owner-declared spending pools: a standing cost budget over a rolling
    /// window, drawn by every run of the listed familiars or rituals.
    #[serde(default)]
    pub pools: BTreeMap<String, PoolConfig>,
    /// Owner-declared prices for operations that cost money, keyed
    /// `reagent.tool` or `cmd:NAME`; charged against cost ceilings and pools.
    #[serde(default)]
    pub costs: BTreeMap<String, String>,
    /// Root directory of the fixture mailbox used by the `mail` reagent.
    pub mail_root: Option<String>,
    pub max_depth: Option<u32>,
    pub max_active_runs: Option<usize>,
    /// The `openssl` program used for RFC 3161 timestamps (default: `openssl` on PATH).
    pub openssl: Option<String>,
    /// Repositories the git, gh and trial reagents may touch, by name.
    #[serde(default)]
    pub repos: BTreeMap<String, RepoConfig>,
    /// Scoped commands the `cmd` reagent may execute, by name.
    #[serde(default)]
    pub commands: BTreeMap<String, CommandConfig>,
    /// External MCP servers (local stdio or remote Streamable HTTP) configured as reagents, by name.
    #[serde(default)]
    pub mcp_reagents: BTreeMap<String, McpReagentConfig>,
    /// Colab reagent configuration (binds file transfers and bounded retry/reattach loops to a remote MCP reagent).
    #[serde(default)]
    pub colab: Option<ColabConfig>,
    /// Capability-sandboxed WebAssembly (WASI) reagents pinned by SHA-256, by name.
    #[serde(default)]
    pub wasm_reagents: BTreeMap<String, WasmReagentConfig>,
    /// Outbound HTTP egress policy (host allow/deny lists and private-IP blocking).
    #[serde(default)]
    pub egress: EgressConfig,
    /// Named authenticated HTTP credential bindings (`http_auth.<name>`).
    #[serde(default)]
    pub http_auth: BTreeMap<String, HttpAuthConfig>,
    /// Optional default TTL for pending petitions (e.g. `"24h"`).
    pub petition_ttl: Option<String>,
    /// Optional TLS certificate/key paths for `summonr listen` and `summonr mcp http`.
    pub tls: Option<TlsConfig>,
    /// The one certificate trusted when calling a pinned peer over HTTPS, by peer name
    /// (`peer_tls: {NAME: {ca: PATH}}`). Peers not listed use the bundled public roots.
    /// The entry belongs to the name: it outlives the peer record and any change of URL.
    #[serde(default)]
    pub peer_tls: BTreeMap<String, PeerTlsConfig>,
    /// Optional OAuth 2.1 Bearer JWT authentication for `summonr mcp http`.
    pub mcp_auth: Option<McpAuthConfig>,
    /// Additional allowed `Host` header values (host or host:port) for `summonr mcp http`.
    #[serde(default)]
    pub mcp_allowed_hosts: Vec<String>,
    /// Core daemon channel settings (`core.owner_channel: socket | key`).
    #[serde(default)]
    pub core: CoreConfig,
    /// Petition review policy (`petitions.independent_reviewer`).
    #[serde(default)]
    pub petitions: PetitionsConfig,
    /// The `git` and `gh` programs (default: the ones on PATH).
    pub git: Option<String>,
    pub gh: Option<String>,
    /// Explicit environment variable names passed through to `git` (e.g. `["SSH_AUTH_SOCK"]`).
    #[serde(default)]
    pub git_env: Vec<String>,
    /// Explicit environment variable names passed through to `gh` (e.g. `["GH_TOKEN"]`).
    #[serde(default)]
    pub gh_env: Vec<String>,
    /// Lowered limits for images sent to model steps (`max_bytes`, `max_per_step`).
    pub sight: Option<SightConfig>,
    /// Owner-configured runtime limits (`limits: {data_bytes: N}`).
    #[serde(default)]
    pub limits: LimitsConfig,
    /// Linux `SO_PEERCRED`-authenticated agent socket (`agent.sock`) mapping OS users to familiars.
    pub agents: Option<AgentsConfig>,
    /// Optional two-level IFC classification (`public` | `secret`) and declassification policy
    /// for file roots, keyed by absolute directory path.
    #[serde(default)]
    pub file_roots: BTreeMap<String, FileRootConfig>,
}

/// Two-level IFC classification for file roots (`public` default, or `secret`).
#[derive(Deserialize, Serialize, Default, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Classification {
    #[default]
    Public,
    Secret,
}

/// IFC policy for a configured file root directory under `file_roots:`.
#[derive(Deserialize, Serialize, Default, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct FileRootConfig {
    /// Classification of data read from or written to this root (`public` default, or `secret`).
    #[serde(default)]
    pub classification: Classification,
    /// When true, allows `Secret`-tainted values to flow into this `Public`-classified root.
    #[serde(default)]
    pub declassify: bool,
}

/// Owner-configured runtime limits (`limits:` in `config.yaml`).
#[derive(Deserialize, Default, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct LimitsConfig {
    /// Maximum encoded JSON byte size for `data.*` values (default 1 MiB; 64 KiB..=16 MiB).
    pub data_bytes: Option<usize>,
    /// Wall-clock ceiling for a run whose ritual sets no `mana.time`, such
    /// as `10m` (the default). Pure work spends no other mana, so this is
    /// what always ends it.
    pub run_time: Option<String>,
}

/// Configuration for the Linux `SO_PEERCRED`-authenticated agent socket (`agent.sock`).
#[derive(Deserialize, Default, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct AgentsConfig {
    /// Existing OS group name that owns `agent.sock` (mode 0660) and its directory (mode 0750).
    pub group: String,
    /// Map of OS user name -> familiar binding.
    #[serde(default)]
    pub users: BTreeMap<String, AgentUserConfig>,
    /// Optional directory for `agent.sock` (mode 0750, group-owned). Useful on
    /// systemd Linux where `$XDG_RUNTIME_DIR` (`/run/user/<uid>`) is mode 0700.
    pub dir: Option<String>,
    /// Extra environment variable names passed through to possessed agent CLIs
    /// (`summonr possess` / `summonr launch`). Summonr's sensitive variables are always refused.
    #[serde(default)]
    pub possession_env: Vec<String>,
}

/// One OS user -> familiar mapping under `agents.users`.
#[derive(Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct AgentUserConfig {
    pub familiar: String,
}

/// Owner limits for `sight` images. They may only lower the defaults.
#[derive(Deserialize, Default, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SightConfig {
    pub max_bytes: Option<u64>,
    pub max_per_step: Option<usize>,
}

/// Configuration for a pinned, capability-sandboxed WebAssembly (WASI) reagent.
#[derive(Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct WasmReagentConfig {
    /// Absolute path to the `.wasm` module binary.
    pub module: String,
    /// Required 64-character lowercase hex SHA-256 of the `.wasm` module.
    pub sha256: String,
    /// WASI runtime binary (default: `wasmtime`).
    #[serde(default)]
    pub runtime: Option<String>,
    /// Declared tools exposed by this Wasm reagent.
    #[serde(default)]
    pub tools: BTreeMap<String, WasmToolConfig>,
    /// Explicit preopened directories (`--dir`); empty by default (no filesystem access).
    #[serde(default)]
    pub preopen_dirs: Vec<String>,
    /// Optional linear-memory limit in MiB.
    #[serde(default)]
    pub max_memory_mb: Option<u64>,
    /// Optional deterministic WASI fuel limit.
    #[serde(default)]
    pub fuel: Option<u64>,
    /// Hard wall-clock timeout in milliseconds (default: 10000).
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    /// Maximum stdout bytes accepted (default: 262144).
    #[serde(default)]
    pub max_output_bytes: Option<usize>,
}

#[derive(Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct WasmToolConfig {
    /// `"pure"`, `"read"`, or `"write"` (default `"write"` — fail closed).
    #[serde(default = "default_wasm_effect")]
    pub effect: String,
    #[serde(default)]
    pub description: String,
    /// Target argument names for write tools. Omitted (`None`) means every
    /// argument is a write target (safe default); `[]` means payload-only.
    #[serde(default)]
    pub targets: Option<Vec<String>>,
}

fn default_wasm_effect() -> String {
    "write".into()
}

/// Channel through which the `owner` principal authenticates.
#[derive(Deserialize, Serialize, Default, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum OwnerChannel {
    /// Local unsigned `core.sock` from the core owner's OS UID (`SO_PEERCRED`).
    #[default]
    Socket,
    /// Only frames signed with the registered owner key (or org root key).
    Key,
}

impl OwnerChannel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Socket => "socket",
            Self::Key => "key",
        }
    }
}

/// Core daemon authentication settings (`core:` in `config.yaml`).
#[derive(Deserialize, Default, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct CoreConfig {
    /// How `owner` authenticates (`socket` default, or `key` for signed-only cores).
    #[serde(default)]
    pub owner_channel: OwnerChannel,
}

/// Deterministic CPG taint-flow and blast-radius abjuration wards enforced in
/// Rust outside the model (`petitions.abjuration_wards` in `config.yaml`).
#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct AbjurationWardConfig {
    /// Enforce CPG taint-flow escalation to `hold: true` (`Outcome::Held`).
    #[serde(default = "default_true")]
    pub enforce_cpg_taint: bool,
    /// Maximum number of distinct services/targets a write may touch before
    /// escalating deterministically to `Outcome::Held`. Default: 1.
    #[serde(default = "default_max_blast_radius_services")]
    pub max_blast_radius_services: usize,
    /// Additional tainted sink operation/path patterns (e.g. `PII_TO_PLAINTEXT_LOG`).
    #[serde(default)]
    pub taint_sinks: Vec<String>,
}

fn default_true() -> bool {
    true
}

fn default_max_blast_radius_services() -> usize {
    1
}

impl Default for AbjurationWardConfig {
    fn default() -> Self {
        Self {
            enforce_cpg_taint: true,
            max_blast_radius_services: 1,
            taint_sinks: Vec::new(),
        }
    }
}

/// Petition approval policy (`petitions:` in `config.yaml`).
#[derive(Deserialize, Default, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct PetitionsConfig {
    /// When true, the principal who started a summon cannot permit its held petitions.
    #[serde(default)]
    pub independent_reviewer: bool,
    /// Ritual -> trusted claim ID -> True Name. Checked again on local held writes.
    #[serde(default)]
    pub leyline_claims: BTreeMap<String, BTreeMap<String, String>>,
    /// When true, deterministically infer Leyline claim targets from held write
    /// payloads (normalized and confined; unioned with explicit `leyline_claims`).
    #[serde(default)]
    pub auto_infer_leyline_claims: bool,
    /// Enforced CPG taint-flow and blast-radius abjuration wards.
    #[serde(default)]
    pub abjuration_wards: AbjurationWardConfig,
}

/// Whether a spending pool funds routine production runs or R&D experiments.
#[derive(Deserialize, Serialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum PoolKind {
    #[default]
    Production,
    Exploration,
}

impl PoolKind {
    pub fn as_str(self) -> &'static str {
        match self {
            PoolKind::Production => "production",
            PoolKind::Exploration => "exploration",
        }
    }
}

fn default_warn_at() -> Vec<u8> {
    vec![50, 80]
}

/// A spending pool under `pools:`. Runs that match draw from it; a run's
/// ceilings for `cost`, `tokens`, `requests`, and `time` become the least of
/// its own `mana` and every matching pool's remainder.
#[derive(Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct PoolConfig {
    /// Optional monetary budget, e.g. `"$50"`.
    #[serde(default)]
    pub cost: Option<String>,
    /// Optional token budget over the window.
    #[serde(default)]
    pub tokens: Option<u64>,
    /// Optional model-request budget over the window.
    #[serde(default)]
    pub requests: Option<u64>,
    /// Optional wall-clock time budget over the window, e.g. `"2h"` or `"30m"`.
    #[serde(default)]
    pub time: Option<String>,
    /// The rolling window, e.g. `30d` or `12h`.
    pub every: String,
    /// Percentage thresholds at which the first crossing in a window records a
    /// structured warning in `audit_log` and on the crossing run (default `[50, 80]`).
    #[serde(default = "default_warn_at")]
    pub warn_at: Vec<u8>,
    /// `production` (default) or `exploration` (for `experiment sweep` only).
    #[serde(default)]
    pub kind: PoolKind,
    /// Optional UTC expiry date (`YYYY-MM-DD`); no new draws after this date.
    #[serde(default)]
    pub expires: Option<String>,
    /// Optional residual claimant / team owner recorded on each draw.
    #[serde(default)]
    pub owner: Option<String>,
    /// Optional cadastral cost center recorded on each draw.
    #[serde(default)]
    pub cost_center: Option<String>,
    /// Runs started by these familiars draw from the pool.
    #[serde(default)]
    pub familiars: Vec<String>,
    /// Runs of these rituals draw from the pool.
    #[serde(default)]
    pub rituals: Vec<String>,
}

impl PoolConfig {
    pub fn budget_microusd(&self) -> Result<Option<u64>, String> {
        self.cost.as_deref().map(parse_cost_microusd).transpose()
    }

    pub fn time_ms(&self) -> Result<Option<u64>, String> {
        self.time.as_deref().map(parse_duration).transpose()
    }

    pub fn has_any_budget(&self) -> bool {
        self.cost.is_some()
            || self.tokens.is_some()
            || self.requests.is_some()
            || self.time.is_some()
    }

    pub fn window_ms(&self) -> Result<u64, String> {
        parse_window(&self.every)
    }

    pub fn expires_ms(&self) -> Result<Option<i64>, String> {
        self.expires.as_deref().map(expires_ms).transpose()
    }

    /// A pool with no selectors applies to every run.
    pub fn applies(&self, ritual: &str, familiar: Option<&str>) -> bool {
        (self.familiars.is_empty() && self.rituals.is_empty())
            || self.rituals.iter().any(|r| r == ritual)
            || familiar.is_some_and(|f| self.familiars.iter().any(|x| x == f))
    }
}

/// Shadow-cost rates for transaction costs: human petition reviews, step retries,
/// and validation failures. Expressed in USD per event. Reported on runs, draws,
/// and `experiment weigh`, never charged against a pool's monetary budget.
#[derive(Deserialize, Serialize, Default, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ShadowCostConfig {
    /// Shadow cost (USD) per human petition hold/review.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub petition_review_usd: Option<f64>,
    /// Shadow cost (USD) per step retry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_usd: Option<f64>,
    /// Shadow cost (USD) per failed validation / assay trial.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub validation_failure_usd: Option<f64>,
}

impl ShadowCostConfig {
    pub fn validate(&self) -> Result<(), String> {
        for (name, v) in [
            ("petition_review_usd", self.petition_review_usd),
            ("retry_usd", self.retry_usd),
            ("validation_failure_usd", self.validation_failure_usd),
        ] {
            if let Some(x) = v {
                if !x.is_finite() || x < 0.0 {
                    return Err(format!("shadow_costs.{name} must be finite and non-negative"));
                }
            }
        }
        Ok(())
    }

    fn usd_to_microusd(v: Option<f64>) -> u64 {
        match v {
            Some(x) if x.is_finite() && x > 0.0 => (x * 1_000_000.0).ceil() as u64,
            _ => 0,
        }
    }

    pub fn cost_microusd(&self, petitions: u64, retries: u64, validation_failures: u64) -> u64 {
        petitions
            .saturating_mul(Self::usd_to_microusd(self.petition_review_usd))
            .saturating_add(retries.saturating_mul(Self::usd_to_microusd(self.retry_usd)))
            .saturating_add(
                validation_failures
                    .saturating_mul(Self::usd_to_microusd(self.validation_failure_usd)),
            )
    }
}

/// Owner-configured API pricing for a model or `<provider>/*` wildcard.
#[derive(Deserialize, Serialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct PricingConfig {
    pub input_per_mtok_usd: f64,
    pub output_per_mtok_usd: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_input_per_mtok_usd: Option<f64>,
}

impl PricingConfig {
    /// Exact integer microdollar cost (ceiling-rounded) for a single model call.
    pub fn cost_microusd(&self, prompt_tokens: u64, output_tokens: u64) -> Result<u64, String> {
        self.cost_microusd_with_cache(prompt_tokens, 0, output_tokens)
    }

    /// Exact integer microdollar cost (ceiling-rounded) for a single model call,
    /// applying `cached_input_per_mtok_usd` to the cached subset of `prompt_tokens`.
    pub fn cost_microusd_with_cache(
        &self,
        prompt_tokens: u64,
        cached_prompt_tokens: u64,
        output_tokens: u64,
    ) -> Result<u64, String> {
        let cached_rate_usd = self
            .cached_input_per_mtok_usd
            .unwrap_or(self.input_per_mtok_usd);
        if !self.input_per_mtok_usd.is_finite()
            || self.input_per_mtok_usd < 0.0
            || !self.output_per_mtok_usd.is_finite()
            || self.output_per_mtok_usd < 0.0
            || !cached_rate_usd.is_finite()
            || cached_rate_usd < 0.0
        {
            return Err("pricing rates must be finite and non-negative".into());
        }
        let cached = cached_prompt_tokens.min(prompt_tokens);
        let uncached = prompt_tokens - cached;
        let in_rate = (self.input_per_mtok_usd * 1_000_000.0).round() as u128;
        let cached_rate = (cached_rate_usd * 1_000_000.0).round() as u128;
        let out_rate = (self.output_per_mtok_usd * 1_000_000.0).round() as u128;
        let total = (uncached as u128)
            .saturating_mul(in_rate)
            .saturating_add((cached as u128).saturating_mul(cached_rate))
            .saturating_add((output_tokens as u128).saturating_mul(out_rate));
        let micro = total.div_ceil(1_000_000);
        u64::try_from(micro).map_err(|_| "cost overflow".into())
    }
}

/// Outbound HTTP egress policy enforced before any `http` reagent request.
#[derive(Deserialize, Default, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct EgressConfig {
    #[serde(default)]
    pub allow_hosts: Vec<String>,
    #[serde(default)]
    pub deny_hosts: Vec<String>,
    #[serde(default)]
    pub block_private_ips: bool,
}

fn default_auth_header() -> String {
    "Authorization".into()
}
fn default_auth_prefix() -> String {
    "Bearer ".into()
}

/// Owner-configured credential binding for `http` reagent calls (`auth: <name>`).
#[derive(Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct HttpAuthConfig {
    /// Origin this credential is pinned to (e.g. `"https://api.example.com"`).
    pub origin: String,
    #[serde(default = "default_auth_header")]
    pub header: String,
    #[serde(default = "default_auth_prefix")]
    pub prefix: String,
    /// Environment variable holding the secret token.
    pub token_env: String,
}

/// TLS server certificate and private key (PEM files) for `listen` and `mcp http`.
#[derive(Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct TlsConfig {
    pub cert: String,
    pub key: String,
}

/// What one pinned peer's HTTPS certificate is checked against.
#[derive(Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct PeerTlsConfig {
    /// Absolute path of a PEM file holding exactly one certificate: the peer's own
    /// self-signed one, or the private CA that issued it. It replaces the public
    /// roots for this peer.
    pub ca: String,
}

/// OAuth 2.1 Bearer JWT verification settings for `summonr mcp http`.
#[derive(Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct McpAuthConfig {
    /// Expected token issuer (`iss` claim).
    pub issuer: String,
    /// Expected token audience (`aud` claim).
    pub audience: String,
    /// Authorization server metadata URLs advertised at `/.well-known/oauth-protected-resource`.
    #[serde(default)]
    pub authorization_servers: Vec<String>,
    /// Required OAuth scopes (`scope` / `scp` claims).
    #[serde(default)]
    pub required_scopes: Vec<String>,
    /// EdDSA (`ed25519:<base64url>`) public key for JWT signature verification.
    pub public_key: Option<String>,
    /// Environment variable holding an HS256 shared secret (never stored raw in config.yaml).
    pub hs256_secret_env: Option<String>,
    /// Clock skew tolerance in seconds (default: 60).
    #[serde(default = "default_clock_skew_secs")]
    pub clock_skew_secs: u64,
}

fn default_clock_skew_secs() -> u64 {
    60
}

/// An external MCP server (local stdio or remote Streamable HTTP) configured by the owner as a reagent.
#[derive(Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct McpReagentConfig {
    /// Local stdio MCP server command (mutually exclusive with `url`).
    #[serde(default)]
    pub command: Vec<String>,
    /// Remote Streamable HTTP MCP endpoint URL (`https://...`, or loopback `http://` for tests).
    #[serde(default)]
    pub url: Option<String>,
    /// Owner-configured command that prints a short-lived bearer token on stdout.
    /// Run by the core; never stored in config, never visible to models, never logged or recorded.
    #[serde(default)]
    pub token_command: Vec<String>,
    /// Environment variables allowlisted for `token_command` (Summonr's secrets remain refused).
    #[serde(default)]
    pub token_env: Vec<String>,
    /// Cache TTL in seconds for `token_command` output (default: 300, max: 3600).
    #[serde(default)]
    pub token_ttl_secs: Option<u64>,
    /// Static, non-secret HTTP headers sent on every request to a remote `url` server
    /// (for example `x-goog-user-project`). Credentials belong in `token_command`.
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub tools: BTreeMap<String, McpToolConfig>,
}

#[derive(Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ColabConfig {
    /// Name of the remote MCP reagent in `mcp_reagents` pointing at Colab's MCP endpoint.
    pub mcp: String,
    /// Allowed root directory for `colab.upload` local files (absolute directory).
    pub upload_root: String,
    /// Allowed root directory for `colab.download` local files (absolute directory).
    pub download_root: String,
}

#[derive(Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct McpToolConfig {
    /// Declared effect class (`read` or `write`; defaults to `write`).
    #[serde(default = "default_mcp_effect")]
    pub effect: String,
    #[serde(default)]
    pub description: Option<String>,
    /// Target argument names for write tools. Omitted (`None`) means every
    /// argument is a write target (safe default); `[]` means payload-only.
    #[serde(default)]
    pub targets: Option<Vec<String>>,
}

fn default_mcp_effect() -> String {
    "write".into()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SchemaMode {
    None,
    Prompt,
    Enforced,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SeedMode {
    Ignored,
    Honored,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AttunementLevel {
    pub schema: Option<SchemaMode>,
    pub seed: Option<SeedMode>,
    /// Learned or declared context window in tokens.
    #[serde(
        default,
        deserialize_with = "deserialize_provider_output_cap",
        skip_serializing_if = "Option::is_none"
    )]
    pub context: Option<NonZeroU64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Attunement {
    #[serde(flatten)]
    pub base: AttunementLevel,
    #[serde(default)]
    pub models: BTreeMap<String, AttunementLevel>,
}

/// A named model backend provider configured by the owner.
#[derive(Deserialize, Clone, Debug, PartialEq, Default, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderConfig {
    /// Protocol family: `openai` (default), `anthropic`, `ollama`, or
    /// `command` (a local program that answers a prompt).
    #[serde(default = "default_provider_kind")]
    pub kind: String,
    /// The server's URL. Required for every kind but `command`.
    #[serde(default)]
    pub url: String,
    /// Name of the environment variable holding the API key, if required.
    /// Summonr never stores raw API keys in config.yaml.
    pub api_key_env: Option<String>,
    /// Maximum generated tokens per request for an HTTP provider.
    #[serde(
        default,
        deserialize_with = "deserialize_provider_output_cap",
        skip_serializing_if = "Option::is_none"
    )]
    pub max_output_tokens: Option<NonZeroU64>,
    /// Per-model context window sizes in tokens for an HTTP provider
    /// (exact model label, or `"*"` as a provider default).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub context: BTreeMap<String, NonZeroU64>,
    /// Declared capabilities for an OpenAI-compatible or Ollama provider.
    pub attunement: Option<Attunement>,
    /// `kind: command`: the program to run (never through a shell).
    #[serde(default)]
    pub program: Option<String>,
    /// `kind: command`: arguments; `${model}` is the label after the
    /// provider name, `${prompt}` the prompt when `stdin: none`.
    #[serde(default)]
    pub args: Vec<String>,
    /// `kind: command`: absolute working directory (default: the system
    /// temporary directory).
    #[serde(default)]
    pub cwd: Option<String>,
    /// `kind: command`: environment variables passed through by name, as for
    /// `commands:`; Summonr's credentials are refused.
    #[serde(default)]
    pub env: Option<Vec<String>>,
    /// `kind: command`: `prompt` (default) writes the prompt to stdin;
    /// `none` passes it as `${prompt}` in `args` instead.
    #[serde(default)]
    pub stdin: Option<String>,
    /// `kind: command`: the most one call may take (default 600000).
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

impl ProviderConfig {
    /// Resolve declarations for the exact model label, with field-wise inheritance.
    pub fn resolved_attunement(&self, model: &str) -> Option<AttunementLevel> {
        let attunement = self.attunement.as_ref()?;
        let overrides = attunement.models.get(model).copied().unwrap_or_default();
        Some(AttunementLevel {
            schema: overrides.schema.or(attunement.base.schema),
            seed: overrides.seed.or(attunement.base.seed),
            context: overrides.context.or(attunement.base.context),
        })
    }

    /// Configured context window for `model` on this provider: exact `context:` entry,
    /// then `attunement` (per-model override, then base), then wildcard `context["*"]`.
    pub fn configured_context_window(&self, model: &str) -> Option<(u64, &'static str)> {
        if let Some(n) = self.context.get(model) {
            return Some((n.get(), "provider_config"));
        }
        if let Some(n) = self.resolved_attunement(model).and_then(|a| a.context) {
            return Some((n.get(), "attunement"));
        }
        if let Some(n) = self.context.get("*") {
            return Some((n.get(), "provider_config"));
        }
        None
    }
}

fn default_provider_kind() -> String {
    "openai".into()
}

fn deserialize_provider_output_cap<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<NonZeroU64>, D::Error> {
    NonZeroU64::deserialize(deserializer).map(Some)
}

/// Maximum per-command timeout for `commands.<name>.timeout_ms` (4 hours).
pub const MAX_CMD_TIMEOUT_MS: u64 = 14_400_000;

/// One scoped command the owner lets rituals invoke via the `cmd` reagent.
#[derive(Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct CommandConfig {
    /// The executable program (never passed to a shell).
    pub program: String,
    /// Argument templates. Plain arguments are passed verbatim; `${param}`
    /// or `--flag=${param}` placeholders are filled from validated `params`.
    #[serde(default)]
    pub args: Vec<String>,
    /// Working directory (must be an absolute directory path).
    pub cwd: String,
    /// `read` (default) or `write`. `cmd.read` refuses `write` commands;
    /// `cmd.write` refuses `read` commands.
    #[serde(default = "default_cmd_effect")]
    pub effect: String,
    /// Parameter constraints keyed by parameter name.
    #[serde(default)]
    pub params: BTreeMap<String, CommandParam>,
    /// Target parameter names for `write` commands. Omitted (`None`) means
    /// every parameter is a write target; `[]` means payload-only.
    #[serde(default)]
    pub targets: Option<Vec<String>>,
    /// When true, non-zero exit codes return `passed: false` instead of failing.
    #[serde(default)]
    pub allow_nonzero: bool,
    /// Optional configured `read` command name used to compute a resource
    /// digest when a `write` command is held as a petition.
    pub digest_command: Option<String>,
    /// Environment variables passed through from the core, by name. When
    /// set, the command gets exactly these (and never Summonr's secrets);
    /// when absent it inherits the core's environment minus those secrets.
    #[serde(default)]
    pub env: Option<Vec<String>>,
    /// Environment variables passed through only when set in the core's
    /// environment; an unset one is left out instead of refusing the command.
    /// Listing any also makes the environment an allowlist, as `env` does.
    #[serde(default)]
    pub env_optional: Vec<String>,
    /// A parameter written to the command's standard input instead of an
    /// argument. Unlike an argument it may span lines; it may not also
    /// appear in `args`, and it is required.
    #[serde(default)]
    pub stdin: Option<String>,
    /// Optional per-command timeout in milliseconds (1..=14_400_000, up to 4 hours).
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    /// Variables set to fixed values for the command, after any passed
    /// through. Never read from config.yaml: only a drill sandbox sets them,
    /// to point `HOME`, `TMPDIR` and the XDG directories into the sandbox.
    #[serde(skip)]
    pub env_set: Vec<(String, String)>,
}

/// Constraints on one parameter of a configured `cmd` command.
#[derive(Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct CommandParam {
    /// Closed set of permitted values, if any.
    #[serde(rename = "enum", default)]
    pub options: Option<Vec<String>>,
    /// Maximum UTF-8 character length (default: 1024).
    pub max_length: Option<usize>,
    /// Allow values starting with `-` when passed as a standalone argument.
    #[serde(default)]
    pub allow_leading_dash: bool,
}

fn default_cmd_effect() -> String {
    "read".into()
}

/// One repository the owner lets rituals work on.
#[derive(Deserialize, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct RepoConfig {
    /// The main checkout.
    pub path: String,
    #[serde(default = "default_trunk")]
    pub trunk: String,
    #[serde(default = "default_remote")]
    pub remote: String,
    /// The test command `trial.run` may run, split into words (never a shell).
    pub test: Option<String>,
    /// Explicit environment variable names passed through to `trial.run`.
    #[serde(default)]
    pub test_env: Vec<String>,
    /// Ignored paths a worktree may lose when it is removed (e.g. `target/`).
    /// Any other ignored file keeps the worktree.
    #[serde(default)]
    pub disposable: Vec<String>,
    /// Optional existing absolute directory where `git.worktree_add` creates
    /// worktrees (`<worktree_root>/<branch-slug>`) instead of beside the main checkout.
    #[serde(default)]
    pub worktree_root: Option<String>,
}

fn default_trunk() -> String {
    "master".into()
}

fn default_remote() -> String {
    "origin".into()
}

fn normalize_url(raw: &str) -> String {
    let raw = raw.trim().trim_end_matches('/').to_string();
    if raw.starts_with("http://") || raw.starts_with("https://") {
        raw
    } else {
        format!("http://{raw}")
    }
}

pub fn validate_tool_targets(
    prefix: &str,
    effect: &str,
    targets: &[String],
    declared: Option<(&str, &BTreeSet<String>)>,
) -> Result<(), String> {
    let is_non_write = if declared.is_some() {
        effect == "read"
    } else {
        matches!(effect, "read" | "pure")
    };
    if is_non_write && !targets.is_empty() {
        let kind = if declared.is_some() { "commands" } else { "tools" };
        return Err(format!("{prefix}: {effect} {kind} have no write targets"));
    }
    let mut seen = HashSet::new();
    for t in targets {
        if t.trim().is_empty() {
            return Err(format!("{prefix}: target names must not be empty"));
        }
        if !seen.insert(t.as_str()) {
            return Err(format!("{prefix}: duplicate target `{t}`"));
        }
        if let Some((cmd_name, params)) = declared {
            if !params.contains(t) {
                return Err(format!(
                    "{prefix}: `{t}` is not a declared parameter of command `{cmd_name}`"
                ));
            }
        }
    }
    Ok(())
}

/// A static header for a remote MCP server must be a plain, non-secret value:
/// a valid header name, no line breaks, and never a credential or a header the
/// client manages itself.
pub fn check_static_mcp_header(name: &str, value: &str) -> Result<(), String> {
    if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return Err("header names may contain only letters, digits and `-`".into());
    }
    let lower = name.to_ascii_lowercase();
    const MANAGED: &[&str] = &[
        "authorization",
        "proxy-authorization",
        "cookie",
        "content-type",
        "content-length",
        "accept",
        "host",
        "mcp-session-id",
    ];
    if MANAGED.contains(&lower.as_str()) {
        return Err(format!(
            "`{name}` is set by Summonr or carries credentials; use `token_command` for credentials"
        ));
    }
    if ["key", "token", "secret", "password", "auth"]
        .iter()
        .any(|w| lower.contains(w))
    {
        return Err(format!(
            "`{name}` looks like a credential; static headers are stored in plain config, so use `token_command` instead"
        ));
    }
    if value.chars().any(|c| c == '\r' || c == '\n' || c == '\0') {
        return Err("header values may not contain line breaks".into());
    }
    Ok(())
}

/// `limits.run_time` when the owner sets none.
pub const DEFAULT_RUN_TIME_MS: u64 = 600_000;

impl Config {
    /// The deadline for a run whose ritual sets no `mana.time`.
    pub fn run_time_ms(&self) -> Result<u64, String> {
        match self.limits.run_time.as_deref() {
            None => Ok(DEFAULT_RUN_TIME_MS),
            Some(raw) => match parse_duration(raw) {
                Ok(0) => Err("limits.run_time: must be more than zero".into()),
                Ok(ms) => Ok(ms),
                Err(e) => Err(format!("limits.run_time: {e}")),
            },
        }
    }

    /// The global `petition_ttl` in milliseconds, which is also the ceiling
    /// for a step's own `petition_ttl`. `None` means petitions do not expire.
    pub fn petition_ttl_ms(&self) -> Result<Option<u64>, String> {
        self.petition_ttl
            .as_deref()
            .map(|raw| parse_duration(raw).map_err(|e| format!("petition_ttl: {e}")))
            .transpose()
    }

    /// When a petition filed at `now` expires. A step's own TTL (already
    /// checked against the ceiling at compile time) replaces the global one;
    /// the global one still bounds it, so a lowered ceiling is never exceeded.
    pub fn petition_expires_for(
        &self,
        now: i64,
        step_ttl: Option<u64>,
    ) -> Result<Option<i64>, String> {
        let global = self.petition_ttl_ms()?;
        let ttl = match (step_ttl, global) {
            (Some(step), Some(global)) => Some(step.min(global)),
            (step, global) => step.or(global),
        };
        ttl.map(|ttl| {
            i64::try_from(ttl)
                .ok()
                .and_then(|ttl| now.checked_add(ttl))
                .ok_or_else(|| "petition_ttl exceeds the supported timestamp range".to_owned())
        })
        .transpose()
    }

    pub fn petition_expires(&self, now: i64) -> Result<Option<i64>, String> {
        self.petition_expires_for(now, None)
    }

    /// Owner-configured `data.*` encoded JSON byte ceiling (default 1 MiB; 64 KiB..=16 MiB).
    pub fn data_bytes(&self) -> usize {
        self.limits
            .data_bytes
            .unwrap_or(DEFAULT_DATA_BYTES)
            .clamp(MIN_DATA_BYTES, MAX_DATA_BYTES)
    }

    /// `(max_bytes, max_per_step)` for images sent to a model step.
    pub fn sight_limits(&self) -> (u64, usize) {
        let s = self.sight.clone().unwrap_or_default();
        (
            s.max_bytes
                .map_or(DEFAULT_SIGHT_MAX_BYTES, |b| b.min(DEFAULT_SIGHT_MAX_BYTES)),
            s.max_per_step.map_or(DEFAULT_SIGHT_MAX_PER_STEP, |n| {
                n.min(DEFAULT_SIGHT_MAX_PER_STEP)
            }),
        )
    }

    pub fn ollama_url(&self) -> String {
        let raw = self
            .ollama_url
            .clone()
            .or_else(|| std::env::var("SUMMONR_OLLAMA_URL").ok())
            .or_else(|| std::env::var("OLLAMA_HOST").ok())
            .unwrap_or_else(|| "http://127.0.0.1:11434".into());
        normalize_url(&raw)
    }

    pub fn openai_url(&self) -> String {
        let raw = self
            .openai_url
            .clone()
            .or_else(|| self.providers.get("openai").map(|p| p.url.clone()))
            .or_else(|| std::env::var("SUMMONR_OPENAI_URL").ok())
            .or_else(|| std::env::var("OPENAI_BASE_URL").ok())
            .unwrap_or_else(|| "https://api.openai.com/v1".into());
        normalize_url(&raw)
    }

    pub fn anthropic_url(&self) -> String {
        let raw = self
            .anthropic_url
            .clone()
            .or_else(|| self.providers.get("anthropic").map(|p| p.url.clone()))
            .or_else(|| std::env::var("SUMMONR_ANTHROPIC_URL").ok())
            .or_else(|| std::env::var("ANTHROPIC_BASE_URL").ok())
            .unwrap_or_else(|| "https://api.anthropic.com/v1".into());
        normalize_url(&raw)
    }

    pub fn backend_url_for(&self, model_id: &str) -> String {
        match split_model(model_id) {
            Ok((b, _)) => match self.providers.get(b) {
                Some(p) => normalize_url(&p.url),
                None => match b {
                    "openai" => self.openai_url(),
                    "anthropic" => self.anthropic_url(),
                    _ => self.ollama_url(),
                },
            },
            Err(_) => self.ollama_url(),
        }
    }

    pub fn provider_output_cap(&self, model_id: &str) -> Option<u64> {
        let (provider, _) = split_model(model_id).ok()?;
        self.providers
            .get(provider)?
            .max_output_tokens
            .map(NonZeroU64::get)
    }

    pub fn configured_context_window(&self, model_id: &str) -> Option<(u64, &'static str)> {
        let (provider, model) = split_model(model_id).ok()?;
        self.providers.get(provider)?.configured_context_window(model)
    }

    pub fn max_depth(&self) -> u32 {
        self.max_depth.unwrap_or(3)
    }

    /// Whether `model_id` is configured as a resident model (kept loaded across runs).
    pub fn is_resident(&self, model_id: &str) -> bool {
        self.resident.iter().any(|m| m == model_id)
    }

    /// The owner's declared price for one operation: `cmd:NAME` for a configured
    /// command, else `reagent.tool`. Returns the price's key and micro-dollars.
    pub fn operation_cost(
        &self,
        operation: &str,
        args: &serde_json::Value,
    ) -> Option<(String, u64)> {
        let command = matches!(operation, "cmd.read" | "cmd.write")
            .then(|| args["command"].as_str().map(|name| format!("cmd:{name}")))
            .flatten();
        command
            .into_iter()
            .chain(std::iter::once(operation.to_string()))
            .find_map(|key| {
                let price = parse_cost_microusd(self.costs.get(&key)?).ok()?;
                Some((key, price))
            })
    }

    /// Resolve owner-configured pricing for a model (`exact` -> `<provider>/*` -> `mock/*` $0 default).
    pub fn price_for(&self, model: &str) -> Option<PricingConfig> {
        if let Some(exact) = self.pricing.get(model) {
            return Some(exact.clone());
        }
        if let Some((provider, _)) = model.split_once('/') {
            if let Some(wild) = self.pricing.get(&format!("{provider}/*")) {
                return Some(wild.clone());
            }
            if provider == "mock" {
                return Some(PricingConfig {
                    input_per_mtok_usd: 0.0,
                    output_per_mtok_usd: 0.0,
                    cached_input_per_mtok_usd: None,
                });
            }
        }
        None
    }

    fn matching_file_root(&self, root: &str) -> Option<&FileRootConfig> {
        let norm = normalize_root_key(root);
        let mut best: Option<(usize, &FileRootConfig)> = None;
        for (k, cfg) in &self.file_roots {
            let kn = normalize_root_key(k);
            let matches = norm == kn
                || (kn == "/" && norm.starts_with('/'))
                || norm
                    .strip_prefix(&kn)
                    .is_some_and(|rest| rest.starts_with('/'));
            if matches && best.is_none_or(|(len, _)| kn.len() > len) {
                best = Some((kn.len(), cfg));
            }
        }
        best.map(|(_, cfg)| cfg)
    }

    /// IFC classification for a file root (`Public` by default).
    pub fn file_root_classification(&self, root: &str) -> Classification {
        self.matching_file_root(root)
            .map(|c| c.classification)
            .unwrap_or(Classification::Public)
    }

    /// Whether any configured file root is classified `Secret`.
    pub fn has_secret_roots(&self) -> bool {
        self.file_roots
            .values()
            .any(|c| c.classification == Classification::Secret)
    }

    /// Whether an absolute path lies at or beneath a `Secret`-classified root.
    pub fn path_is_secret(&self, abs_path: &str) -> bool {
        self.file_root_classification(abs_path) == Classification::Secret
    }

    /// Whether a directory path is an ancestor of any `Secret`-classified root
    /// (so directory-wide reads like `list`/`walk` could observe secret descendants).
    pub fn is_ancestor_of_secret_root(&self, dir: &str) -> bool {
        let norm = normalize_root_key(dir);
        self.file_roots.iter().any(|(k, cfg)| {
            if cfg.classification != Classification::Secret {
                return false;
            }
            let kn = normalize_root_key(k);
            kn == norm
                || (norm == "/" && kn.starts_with('/'))
                || kn
                    .strip_prefix(&norm)
                    .is_some_and(|rest| rest.starts_with('/'))
        })
    }

    /// Classify a resolved `(root, rel_path)` file target by longest-prefix match
    /// over `file_roots`. When `dir_op` is true (e.g. `list`/`walk`), also returns
    /// `Secret` if the resolved directory is an ancestor of any `Secret` root.
    pub fn file_path_classification(
        &self,
        root: &str,
        rel_path: Option<&str>,
        dir_op: bool,
    ) -> Classification {
        let joined = join_normalized_path(root, rel_path);
        if self.file_root_classification(&joined) == Classification::Secret {
            return Classification::Secret;
        }
        if dir_op && self.is_ancestor_of_secret_root(&joined) {
            return Classification::Secret;
        }
        Classification::Public
    }

    /// Whether a file root explicitly permits declassifying `Secret`-tainted writes.
    pub fn file_root_allows_declassify(&self, root: &str) -> bool {
        self.matching_file_root(root)
            .is_some_and(|c| c.declassify)
    }

    /// Whether a resolved `(root, rel_path)` file target explicitly permits declassifying
    /// `Secret`-tainted writes.
    pub fn file_path_allows_declassify(&self, root: &str, rel_path: Option<&str>) -> bool {
        let joined = join_normalized_path(root, rel_path);
        self.file_root_allows_declassify(&joined)
    }
}

fn join_normalized_path(root: &str, rel_path: Option<&str>) -> String {
    let base = normalize_root_key(root);
    let Some(rel) = rel_path else {
        return base;
    };
    let rel_trimmed = rel.trim_matches('/');
    if rel_trimmed.is_empty() || rel_trimmed == "." {
        return base;
    }
    if base == "/" {
        normalize_root_key(&format!("/{rel_trimmed}"))
    } else if base.is_empty() {
        normalize_root_key(rel_trimmed)
    } else {
        normalize_root_key(&format!("{base}/{rel_trimmed}"))
    }
}

fn normalize_root_key(path: &str) -> String {
    let parts: Vec<&str> = path
        .split('/')
        .filter(|s| !s.is_empty() && *s != ".")
        .collect();
    if parts.is_empty() {
        if path.starts_with('/') {
            "/".into()
        } else {
            String::new()
        }
    } else if path.starts_with('/') {
        format!("/{}", parts.join("/"))
    } else {
        parts.join("/")
    }
}

#[cfg(test)]
mod whet_tests {
    use super::*;

    #[test]
    fn whet_kills_19_config_security_and_validation_mutants() {
        // 1. PoolConfig::has_any_budget (L363, L364, L365: || -> &&)
        let base_pool = || PoolConfig {
            cost: None,
            tokens: None,
            requests: None,
            time: None,
            every: "1d".into(),
            familiars: vec![],
            rituals: vec![],
            expires: None,
            warn_at: vec![],
            kind: PoolKind::default(),
            owner: None,
            cost_center: None,
        };
        assert!(!base_pool().has_any_budget());
        let mut p_tok = base_pool();
        p_tok.tokens = Some(1000);
        assert!(p_tok.has_any_budget());
        let mut p_req = base_pool();
        p_req.requests = Some(5);
        assert!(p_req.has_any_budget());
        let mut p_time = base_pool();
        p_time.time = Some("10s".into());
        assert!(p_time.has_any_budget());

        // 2. PoolConfig::applies (L378 && -> ||, L379 r == ritual -> !=, L380 x == f -> != [NAMED])
        let mut p_rit = base_pool();
        p_rit.rituals = vec!["triage".into()];
        assert!(p_rit.applies("triage", None));
        assert!(!p_rit.applies("other", None));

        let mut p_fam = base_pool();
        p_fam.familiars = vec!["scout".into()];
        assert!(p_fam.applies("any", Some("scout")));
        assert!(!p_fam.applies("any", Some("rogue")));
        assert!(!p_fam.applies("any", None));

        // 3. ShadowCostConfig::validate (L409 || -> &&) & usd_to_microusd (L419 && -> ||)
        let bad_neg = ShadowCostConfig {
            petition_review_usd: Some(-0.5),
            ..Default::default()
        };
        assert!(bad_neg.validate().is_err());
        let bad_nan = ShadowCostConfig {
            retry_usd: Some(f64::NAN),
            ..Default::default()
        };
        assert!(bad_nan.validate().is_err());
        let inf_shadow = ShadowCostConfig {
            petition_review_usd: Some(f64::INFINITY),
            retry_usd: Some(-1.0),
            validation_failure_usd: Some(0.25),
        };
        assert_eq!(inf_shadow.cost_microusd(1, 1, 0), 0);
        assert_eq!(inf_shadow.cost_microusd(0, 0, 2), 500_000);

        // 4. PricingConfig::cost_microusd_with_cache (L463 [NAMED], L464, L465, L466, L467: || -> &&)
        for bad in [
            PricingConfig {
                input_per_mtok_usd: -1.0,
                output_per_mtok_usd: 1.0,
                cached_input_per_mtok_usd: None,
            },
            PricingConfig {
                input_per_mtok_usd: 1.0,
                output_per_mtok_usd: f64::NAN,
                cached_input_per_mtok_usd: None,
            },
            PricingConfig {
                input_per_mtok_usd: 1.0,
                output_per_mtok_usd: -0.1,
                cached_input_per_mtok_usd: None,
            },
            PricingConfig {
                input_per_mtok_usd: 1.0,
                output_per_mtok_usd: 1.0,
                cached_input_per_mtok_usd: Some(f64::INFINITY),
            },
            PricingConfig {
                input_per_mtok_usd: 1.0,
                output_per_mtok_usd: 1.0,
                cached_input_per_mtok_usd: Some(-0.5),
            },
        ] {
            assert!(
                bad.cost_microusd_with_cache(100, 10, 50).is_err(),
                "invalid pricing must fail: {bad:?}"
            );
        }

        // 5. normalize_url (L846 http:// || https:// -> && [NAMED])
        assert_eq!(normalize_url("https://api.example.com/"), "https://api.example.com");
        assert_eq!(normalize_url("http://127.0.0.1:11434/"), "http://127.0.0.1:11434");
        assert_eq!(normalize_url("127.0.0.1:11434"), "http://127.0.0.1:11434");

        // 6. validate_tool_targets (L860 == -> !=, L864 && -> ||, L870 is_empty && false)
        let params: BTreeSet<String> = ["path".into()].into_iter().collect();
        assert!(validate_tool_targets("p", "write", &["path".into()], Some(("c", &params))).is_ok());
        assert!(validate_tool_targets("p", "read", &[], Some(("c", &params))).is_ok());
        assert!(validate_tool_targets("p", "read", &["path".into()], Some(("c", &params))).is_err());
        assert!(validate_tool_targets("p", "write", &["   ".into()], None).is_err());

        // 7. check_static_mcp_header (L891 b == b'-' -> !=, L918 c == '\r' -> !=)
        assert!(check_static_mcp_header("X-Custom-Header", "plain-value").is_ok());
        assert!(check_static_mcp_header("X-Bad!Header", "plain").is_err());
        assert!(check_static_mcp_header("X-Custom", "bad\rvalue").is_err());

        // 8. Config::is_resident (L1060 m == model_id -> !=)
        let cfg = Config {
            resident: vec!["ollama/qwen3:4b".into()],
            ..Default::default()
        };
        assert!(cfg.is_resident("ollama/qwen3:4b"));
        assert!(!cfg.is_resident("ollama/other"));
    }

    #[test]
    fn whet_kills_4_remaining_config_mutants() {
        // 1. Paths::home (L29, L30, L31: == -> !=)
        // Kills foil-summonr-d86e8cf1, foil-summonr-62ef6777, foil-summonr-616b842f
        let valid = Paths {
            runtime: PathBuf::from("/work/h/run"),
            state: PathBuf::from("/work/h/state"),
            config: PathBuf::from("/work/h/config"),
        };
        assert_eq!(valid.home(), Some(PathBuf::from("/work/h")));

        let diff_parent = Paths {
            runtime: PathBuf::from("/work/a/run"),
            state: PathBuf::from("/work/a/state"),
            config: PathBuf::from("/work/b/config"),
        };
        assert_eq!(diff_parent.home(), None);

        let bad_state = Paths {
            runtime: PathBuf::from("/work/h/run"),
            state: PathBuf::from("/work/h/data"),
            config: PathBuf::from("/work/h/config"),
        };
        assert_eq!(bad_state.home(), None);

        let bad_config = Paths {
            runtime: PathBuf::from("/work/h/run"),
            state: PathBuf::from("/work/h/state"),
            config: PathBuf::from("/work/h/etc"),
        };
        assert_eq!(bad_config.home(), None);

        // 2. Config::price_for (L1091: provider == "mock" -> !=)
        // Kills foil-summonr-a293b100
        let cfg = Config::default();
        let mock_price = cfg.price_for("mock/keyword").expect("mock/* defaults to $0");
        assert_eq!(mock_price.input_per_mtok_usd, 0.0);
        assert_eq!(mock_price.output_per_mtok_usd, 0.0);
        assert!(cfg.price_for("openai/gpt-4o").is_none());

        // 3. PricingConfig::cost_microusd_with_cache (L463: || self.input_per_mtok_usd < 0.0 -> &&)
        // Kills foil-summonr-166d413c when cached_input_per_mtok_usd is Some(non-negative).
        let neg_input_with_pos_cache = PricingConfig {
            input_per_mtok_usd: -1.0,
            output_per_mtok_usd: 1.0,
            cached_input_per_mtok_usd: Some(1.0),
        };
        assert!(neg_input_with_pos_cache
            .cost_microusd_with_cache(1000, 0, 1000)
            .is_err());
    }

    #[test]
    fn whet_r33_shadow_cost_zero_and_pricing_zero_boundaries() {
        // Kills foil-summonr-29fb0f34 (L409: x < 0.0 -> x <= 0.0)
        let zero_shadow = ShadowCostConfig {
            petition_review_usd: Some(0.0),
            retry_usd: Some(0.0),
            validation_failure_usd: Some(0.0),
        };
        assert!(zero_shadow.validate().is_ok());

        // Kills foil-summonr-3f6d3efe (L463: input_per_mtok_usd < 0.0 -> <= 0.0)
        let zero_input = PricingConfig {
            input_per_mtok_usd: 0.0,
            output_per_mtok_usd: 1.0,
            cached_input_per_mtok_usd: Some(1.0),
        };
        assert_eq!(zero_input.cost_microusd_with_cache(1000, 0, 1000), Ok(1000));

        // Kills foil-summonr-9714db64 (L465: output_per_mtok_usd < 0.0 -> <= 0.0)
        let zero_output = PricingConfig {
            input_per_mtok_usd: 1.0,
            output_per_mtok_usd: 0.0,
            cached_input_per_mtok_usd: Some(1.0),
        };
        assert_eq!(zero_output.cost_microusd_with_cache(1000, 0, 1000), Ok(1000));

        // Kills foil-summonr-4e09e3c1 (L467: cached_rate_usd < 0.0 -> <= 0.0)
        let zero_cached = PricingConfig {
            input_per_mtok_usd: 1.0,
            output_per_mtok_usd: 1.0,
            cached_input_per_mtok_usd: Some(0.0),
        };
        assert_eq!(
            zero_cached.cost_microusd_with_cache(1000, 500, 1000),
            Ok(1500)
        );
    }

    #[test]
    fn flat_and_generation_homes_use_fixed_lock_and_start_lock_paths() {
        let home = PathBuf::from("/tmp/summonr-lock-test");
        let flat = Paths {
            runtime: home.join("run"),
            state: home.join("state"),
            config: home.join("config"),
        };
        assert!(!flat.is_generation_layout());
        assert_eq!(flat.lock_path(), home.join("core.lock"));
        assert_eq!(flat.start_lock_path(), home.join("core.start.lock"));

        let gen = Paths {
            runtime: home.join("run"),
            state: home.join("current/state"),
            config: home.join("current/config"),
        };
        assert!(gen.is_generation_layout());
        assert_eq!(gen.lock_path(), home.join("core.lock"));
        assert_eq!(gen.start_lock_path(), home.join("core.start.lock"));
    }
}
