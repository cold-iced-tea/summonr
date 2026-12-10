# Changelog

All notable changes to Summonr are documented in this file.

## [Unreleased]

### Added

- **Transmutation Phase 1: Evidence-Backed Revision Proposals & Model → Code Crystallization (Schema migration 18).**
  - Pure `RevisionDiff` structural diff and deterministic classifier (`crystallization`, `mana_tightening`, `general_revision`) in `summonr-ritual`, covering input/return contract compatibility, model-sites & execution-class transitions, per-axis `mana` deltas, reagent effect deltas, step `hold` relaxations (including step-rename bypass detection), `open_target` additions, and pinned child ritual changes.
  - Core offline verification & crystallization proof engine (`crates/summonr-core`): when a revision proposal targets `(name, base_version, base_hash)`, the core verifies base currency, samples up to 32 recent `Returned` runs for historical telemetry headroom, and—for pure deterministic candidates (`pure_deterministic`, `mana.requests: 0`)—automatically replays the candidate in sealed mode (`Gated::sealed`, capped mana) against the base version's assay baseline (including pinned touchstones) and historical `Returned` inputs, sealing `transmutation_proof` and its digest into `ritual_proposals.review` and `audit_log`.
  - Fail-closed authority & acceptance: revision submission checks `Act::Run { ritual }` via `Core::authorize` (hiding ritual existence from unauthorized familiars with `not_for_familiar`); `proposal accept ID [--confirm]` (`offering accept ID [confirmed]`) routes through `Core::save_ritual_as`, re-verifies base version/hash and contract inside an `IMMEDIATE` transaction, requires `--confirm` for risk-widening revisions (new write/exec effects, `open_target: true`, removing `user_only: true`, relaxing step `hold: true`, or unpinned-grant exposure), keeps existing hash-pinned grants pinned to `base_hash`, preserves all approval floors (`hold: always`), and records full lineage in `audit_log`.
  - CLI (`summonr proposal submit FILE [--revises VERSION|latest]`, `proposal show ID` Transmutation Review, `proposal accept ID [--confirm]`, plus themed `offering` equivalents `revising` / `confirmed`) and MCP (`propose_ritual` with optional `revises_hash` / `revises_version` returning `revises`, `kind`, and `proof_summary`).
- **Transmutation Phase 2: Proactive Candidates & Auto-Tightening Proposals.**
  - Added read-only `transmutation_candidates` RPC, CLI (`summonr proposal candidates [RITUAL]` / `offering candidates [RITUAL]`), and MCP tool (`transmutation_candidates`) that scan authorized saved rituals for excess `mana` headroom, deterministic model outputs ready for crystallization, and clean `hold: true` approval streaks.
  - Added `transmutation_propose_tightening` RPC and CLI (`summonr proposal tighten RITUAL` / `offering tighten RITUAL`) to auto-draft and queue a telemetry-backed `mana_tightening` revision proposal through the standard owner-approval workflow.
- **Runtime Provenance & `hold: model` Approval Floor.**
  - Extended `Floor` to the strict lattice `always > model > never` across `summonr-ritual`, `summonr-authority`, `summonr-reagents`, `summonr-core`, and CLI (`--hold model` / `warded model`).
  - Added runtime model-provenance tracking in `exec.rs` across step outputs, transitive `data.*` transforms, child ritual inputs/returns, `if` branch conditions (implicit control-flow taint), `each` loop collections/items, and revived checkpoints. Under `hold: model`, writes whose arguments or enclosing control flow depended on a model step are held as petitions, while deterministic `data.*` / user-supplied writes run unheld.
- **Cantrips — Pure Zero-Grant Helpers (Schema migration 19).**
  - Added per-caller isolated `cantrips` table (`cantrip_learn`, `cantrip_list`, `cantrip_cast`, `cantrip_forget`): strictly pure deterministic (`data.*` only, zero model steps, zero I/O, zero grants, `mana.requests: 0`) helpers that familiars or owners can learn and cast instantly in sealed mode (`Gated::sealed`) without needing owner approval or spending grants.
  - Added CLI (`summonr cantrip` / `summonr helper`: `learn`, `list`, `cast`, `forget`) and MCP tools (`learn_cantrip`, `list_cantrips`, `cast_cantrip`, `forget_cantrip`).

### Security & Integrity

- **Audit log anchored into the epitaph chain (W-07).** Newly sealed epitaphs (`v: 2`, covering run, pact, and petition epitaphs) embed `audit_head: {seq, hash}` from `audit_log` inside the same transaction. `chain_verify` and offline `verify_evidence_bundle` verify every anchored `audit_head` against `audit_log` (including monotonic sequence progression), so external marks, witnesses, and RFC 3161 timestamps now protect `audit_log` grants and inscriptions against mid-log deletion or re-signing. Legacy `v: 1` epitaphs remain fully verifiable.
- **Pruned runs distinguished from unexplained deletions (W-10).** `elegy.pruned` audit entries now record sorted pruned run IDs (`detail.runs`), and `chain_verify` reports `pruned` and `unexplained_missing` alongside `not_checkable`.

### Security & Fixes

- **`summonr possess` (`launch`) keeps `agents.possession_env` values off `sudo` argv.** Forwarded environment variables are now staged via stdin into a private `0600` file owned by the target OS user and unlinked before `exec`, so credentials such as OAuth tokens never appear in `/proc/<pid>/cmdline` (`ps aux`).
- **Graceful `SIGTERM` / `SIGINT` stop for `summonr core`.** When supervised by systemd (or stopped by signal), the core now stops accepting new connections, lets active summons drain cleanly, and cancels active summons if a second stop signal arrives.
- **Authority & core hardening:** `operator_add` is now refused in org mode (matching `operator_new`); `insert_operator` and `org_admit` (summoner) refuse public keys already registered to familiars, wards, or counterparties; `dataset_export` and `audit_export --file` now authorize through `Core::authorize` (`Act::WritePath`) so org-mode admin summoners are no longer locked out; `dispatch_operator` sanitizes `params["caller"]` on every RPC (not only `invoke`); `dispatch_as` checks `storage_health()` on all arms; and `inscribe` / `efface` (`ritual_remove`) immediately refresh the core's `saved_ritual_warning`.
- **Principal gate cleanup:** petition separation-of-duties (`petitions.independent_reviewer`) now compares canonical `PrincipalId` via `summon_principal_of` instead of string-parsing `audit::current_actor()` and legacy `owner_of`; signed familiars, pact counterparties, and cancel-on-drop tethers now keep `ActorGuard` synchronized with `PrincipalGuard`; grant floor-lowering logic is shared in `grants.rs`; and `src/core/principal.rs` is split into `src/core/principal/{mod,authorize,visibility,store}.rs`.

### Breaking (Principal Tree Phase 2)

- **Unified `principals` store, scope algebra, and removal of legacy RBAC (Schema migration 17).** Operators, familiars, `owner`, `agent`, and live callee pacts now live in one `principals` table (`scope_json` + owner-only `local_scope_json`), with `Scope::meet`, `LocalScope::meet`, path normalization, and chain-walk effective scopes cached on `Core`.
  - **Removed:** `src/core/rbac.rs`, `OperatorRole`, the legacy `rbac_roles`, `rbac_role_permissions`, `rbac_actor_roles`, `operators`, and `familiars` tables, the `rbac_*` RPCs, and the `summonr rbac` CLI command. Replace them with `summonr operator new|add NAME --template T [--parent P]` and `summonr scope show|set PRINCIPAL` (themed alias: `summonr charter show|set`).
  - **Config renames (no compatibility aliases):** `rbac.enforce` is retired (principal scopes are always enforced; for signed-only cores, set `core.owner_channel: key` and initialize the owner key with `summonr owner key init`). `rbac.require_independent_reviewer` is renamed to `petitions.independent_reviewer`.
  - **Owner-key channel (`core.owner_channel: socket | key`):** `summonr owner key init` binds an Ed25519 key to the `owner` principal so owner-only acts (`grant --confirm` for unwarded open targets, floor-lowering revokes, local scope edits) are reachable via signed frames in signed-only and org deployments.
  - **Mid-run `familiar disallow` outside org mode:** `Act::Op` and `Act::Model` now re-check effective principal scope mid-run in every mode, stopping in-flight runs at the next operation or model call when a familiar's ritual is disallowed or an ancestor is revoked.
  - **Migration 17:** backfills `owner`, `agent`, existing operators, familiars (migrating `pact:`/`attune:` into `local_scope`), and live callee pacts into `principals` without widening any principal, drops the legacy tables, and writes a signed `migration.report` entry to `audit_log` listing any omitted widening custom RBAC rows or dropped non-operator bindings. Older binaries will refuse a database opened by this version.

## [0.5.0] — 2026-12-09

### Breaking

- **Approval floors on grants (new write grants default to `hold: always`).** Write grant atoms now carry an approval floor (`hold: always | never`, CLI `--hold` / `warded`) and `open_targets: bool` (`--targets open | closed`). New write grants default to `always` (across `allow`, permitted `authority.grant` petitions, and org mode); re-granting an existing atom without `--hold` preserves its prior floor; pass `--hold never` explicitly for unheld writes. At run time, a step is held if any covering grant's floor is `always`, **or** the step's `hold:` is true, **or** a pact caller hold is true; strictest wins across covering atoms (including `under:`, MCP, Wasm, child calls, and across hashes of the ritual), and ritual text or revisions can never lower a floor. A `mail.move` whose source equals its destination is now always held. Only a pure floor raise of an existing same-scope atom skips owner presence; adding new grants, `confirm`, lowering a floor, setting `open_targets: true`, and `revoke` or `unsave` (`ritual_remove`) calls that remove an `always` atom while another grant still covers the operation all require owner presence (and the local owner in org mode). `open_target` steps now also require `open_targets: true` on every covering grant atom. Petitions record `held_by` (`["floor", "step", "pact_caller"]`), floored undigestable writes file unbound petitions, and `describe`/`preview` report per-step floors. Schema migration 13 adds `petitions.held_by`, leaves existing grants at `never` except where every use in the current ritual tree is unconditionally held (rewritten to `always` and audited as `grant.floor_migrated`), sets `open_targets: true` on confirmed `open_target` rituals, and writes a `migration.report` for mixed, conditional, or unresolved-child rituals; existing behaviour is preserved except where noted in the migration report.
- **Write targets cannot come from raw model output.** At compile time, Summonr now refuses any write operation whose target argument (`file` `root`/`path`, `git` `repo`/`branch`/`path` and `git.apply_patch` `patch`, `gh` `repo`/`number`/`branch`, `http` `url`/`auth`/`headers`, `mail` `message`/`folder`, `cmd.write` `command`/target `params`, `colab` target args, `trial.run` `repo`/`worktree`, or every argument of a config-declared MCP/Wasm/command write unless `targets:` is set in `config.yaml`) depends on raw model output—including through `each`, child ritual inputs/returns, or model-dependent `if` branches. `hold: true` does not waive the check. Endorse a model's choice via a schema `enum`, the new pure `data.choose` op (from a literal list or map in the ritual), or the new pure `data.name_segment` op (`^[a-z0-9][a-z0-9._-]{0,63}$`, lowercase-only, no `..`, allowed once inside a literal path template); or opt out explicitly on a step with `open_target: true` (`unwarded_target: true`), which is surfaced in `preview`, `contract`, and `proposal show` and requires owner `--confirm` on `summonr allow` and `grant_confirm`. Endorsed values still cannot drive `hold`.

### Added

- **Multi-resource spending pools & watermarks.** Pools under `pools:` in `config.yaml` can now declare `tokens:`, `requests:`, and `time:` budgets in addition to (or instead of) `cost:`, with the same mandatory matching and dispatch-time reservation so parallel runs cannot overspend. Pools default to `warn_at: [50, 80]`: the first time a pool crosses each threshold in its rolling window, Summonr appends a `pool.watermark` event on the crossing run (sealed into its epitaph), writes a signed `pool.watermark` warning to `audit_log`, and shows it in `summonr pool list`. Schema migration 10 adds per-resource reservation columns to `pool_draws` and the `pool_watermarks` table.
- **Spending pools.** `pools:` in `config.yaml` declares standing cost budgets over a rolling window (`cost`, `every`, optional `kind: production | exploration`, `expires: YYYY-MM-DD`, `owner`, `cost_center`, `familiars` and `rituals`). A matching run's cost ceiling becomes the least of its `mana.cost` and each pool's remainder; running runs reserve their ceiling. `experiment sweep` draws only from `exploration` pools, refuses sweeps matching a `production` pool, and accepts a sweep-wide `max_cost`. `summonr pool list` (`pools`) shows budget, spent, reserved, remaining, and reported shadow cost; `summonr pool draws` queries the cadastral draw ledger (`cost_center`, `owner`, `ritual_hash`, `caller`, `epitaph_hash`, `shadow_cost_microusd`); `summonr pool kill NAME` is an owner-presence-gated kill switch that stops new draws. State databases from earlier builds gain `pool_draws` in schema migration 8 and the cadastral columns, `summons.shadow_cost_microusd`, and `pool_kills` in schema migration 9, so an older binary will refuse a database this version has opened.
- **Shadow costs, cached-token pricing, pact cost totals, and epitaph usage seals.** `shadow_costs:` in `config.yaml` (`petition_review_usd`, `retry_usd`, `validation_failure_usd`) reports transaction costs on runs, `pool_draws`, `pool list`, and `experiment weigh` without deducting them from a pool's monetary budget. `pricing:` now applies `cached_input_per_mtok_usd` to OpenAI `prompt_tokens_details.cached_tokens` and Anthropic `cache_read_input_tokens`. Cross-core `pact::Totals` accepts `cost` to cap cumulative pact spend. Newly sealed epitaphs include `usage: {requests, tokens, cost_microusd}` and `chain_verify` detects post-run tampering with recorded usage (backward compatible with older epitaphs).
- **Petition corrections.** `summonr petition emend ID... FIELD=VALUE...` (plain spelling `approval correct`) denies held writes and records what the model's answer should have been. The target is the one model step the write depends on (`STEP.FIELD=VALUE` when there are several); fields must be in its output schema, the corrected output must match the schema, and reasoning fields (`because`, `reason`, `basis`) are never corrected. Nothing is written. The correction is stored as `correction: {step, fields, by, at}`, audited as `petition.emended`, sealed onto the receipt chain with the denial, shown by `summonr petition` and the desktop review, and exported in `labels.petitions[]`. Familiars cannot emend. State databases gain `petitions.correction` in schema migration 12, so an older binary will refuse a database this version has opened.
- **Context-window sizing.** Summonr learns Ollama model context windows from `/api/show` (`model_info.*.context_length` and any loaded `num_ctx`) and reads configured windows for any HTTP provider from `providers.<name>.context` or `providers.<name>.attunement`. Before dispatching a model call, Summonr estimates prompt size conservatively (`ceil(chars / 3)` plus `256` tokens per image) and fails the step with a typed `context_window_exceeded` error and `model.refused` event without sending if prompt + output allowance cannot fit. For Ollama, `options.num_ctx` is sent explicitly when the window is known: the estimated prompt plus output room (the step's generation cap, or 2,048 tokens without one), at least 4,096, rounded up to a power of two and never above the window. So the server's default does not silently truncate a long prompt, and a model advertising a huge window is not asked to allocate it. `describe_ritual`, `preview_ritual` (`rehearse`), and `summonr attune` display known context windows.
- **Opt-in schema property order (`schema_order` / `inscribed_order`).** Model steps can set `schema_order: true` (themed alias `inscribed_order: true`) to keep `schema` property order as written—including nested objects, array item objects, and inlined `$defs`/`$ref`. The order is stored in canonical JSON (binding it into the ritual's content hash), preserved on the wire to Ollama (`format`), OpenAI-compatible (`response_format`), prompt-mode schemas, and `kind: command` prompts, and surfaced in `compile`/`compile_ritual`, drills, and model events. Rituals without `schema_order` keep their exact existing hashes.
- **Priced operations.** `costs:` in `config.yaml` declares what an operation costs (`reagent.tool`, or `cmd:NAME` for one configured command). Once authorized, the price is charged to the run, its ancestors and their pools before the operation runs or is held; an operation that would pass a cost ceiling is refused and the run ends `exhausted`. Events `op.priced` and `op.refused` record each charge.
- **Example 12, a rented GPU.** `examples/12-rented-gpu` rents a Vast.ai GPU through owner-fixed commands, under a priced operation and a spending pool, and destroys it in `finally`. `test.sh` runs it offline against a stand-in `vastai`.
- **Optional environment for `cmd` commands.** A command under `commands:` can list `env_optional: [NAME, ...]` beside `env`: each is passed through when set in the core's environment and left out when not, instead of refusing the command. `env` entries stay required, and existing configs are unchanged. Summonr's own credentials are refused in `env_optional` when `config.yaml` loads, as is a name listed twice across both lists.
- **Per-step petition expiry.** A held write step may set `petition_ttl:` (for example `"10m"`), replacing the global `petition_ttl` for that step's petitions. The global value is the ceiling: a step value above it, a malformed or zero duration, or `petition_ttl` on a step that cannot hold (no `hold`, `hold: false`, or a non-operation step) is a compile error. With no global `petition_ttl`, any step value is allowed. Rituals without it behave as before.
- `summonr history` (`graveyard`) accepts `limit N` / `--limit N` (1 to 1000, default 40) and `before ID` / `--before ID` to page through ended summons ordered by `ended` descending (ties broken by id).
- `summonr petition --json` includes `"familiar"` on each entry (`"familiar:NAME"` for familiar-signed runs, or `null` for owner and pact petitions).
- `summonr dataset export` (`exhume`) writes record `schema_version` 2. Each record carries the run's typed `inputs` and returned `output` as recorded, so a dataset no longer needs inputs parsed back out of the prompt. A run with decided petitions or an assay verdict but no model step (code rules decided it) now yields one record with `step`, `request`, `response` and `model` null instead of none. `--fingerprints-only` replaces `inputs` and `output` with SHA-256 digests, like the request and response. Version 1 fields keep their meaning. The human summary now counts records rather than model steps.
- **Draft drills.** The MCP tool `drill_ritual` accepts `definition` (a draft ritual as YAML or JSON, at most 128 KiB) in place of `ritual`, so an agent can drill a ritual before proposing it. The core method is `drill_draft`, allowed on `agent.sock` and the signed socket. A draft drill is sealed: model steps are answered only by the script, built-in `data` operations run, and every other operation (reads included) is refused; it holds no grants, files no petitions, and refuses touchstones, cassettes, sandboxes and bindings. Mana is capped (64 requests, 1,000 tool calls, 10,000 items, 30s per case; 32 cases). A familiar's draft may call only its allowed rituals.
- **Removing saved rituals.** `summonr unsave RITUAL [--version N]` (keyword `efface RITUAL [version N]`) removes one saved version or every version, with the grants bound to the removed content and, once no version remains, familiar allowances for the name. It refuses (exit `5`) while a run of it is in flight, while another saved ritual calls it as a child (naming each caller), or while a pact in force pins it. Run records, epitaphs and the audit log are untouched, so past runs still read and verify. Version numbers are never reused. The owner act is audited as `ritual.remove`; like `disallow`, it needs no owner presence, and familiars cannot call it. State databases gain the `ritual_removals` table in schema migration 11, so an older binary will refuse a database this version has opened.
- Added the standalone `panels/` workspace (`panels-model` and `summonr-panels`), shipping the first GPUI panel window (`summonr-panels circle [--demo]`) with plain mode, optional `realm.yaml` presentation, bundled SIL OFL fonts, and `SUMMONR_REDUCED_MOTION=1`.

### Security

- **One principal identity and one `authorize` gate (principal tree, phase 1).** Every request and run now resolves to one canonical principal (`owner`, `agent`, `operator:NAME`, `familiar:NAME`, or `pact:NAME`) and every RPC, run start, ritual save, grant mutation, runtime operation, model call, host-path read, and row-visibility check goes through `Core::authorize`. Schema migration 16 adds `summons.principal_id`, `summons.on_behalf`, `pacts.agreed_by`, `jobs.creator`, and `rites.starter`, backfills existing runs and pacts, and appends pinned child rituals to existing single-owner familiars.
- Unsigned `core.sock` connections now verify the peer UID against the core's effective UID explicitly; callers declaring `caller: "agent"` run as the `agent` principal.
- Familiars arriving over signed `core.sock` and `agent.sock` resolve to the same `familiar:NAME` principal, get identical decisions across run time and held-write apply, and no longer require RBAC bindings outside org mode (standing grants bound effects).
- `pure` operations need no reagent permission in any mode (single-owner, RBAC, or org) as long as the principal is live.
- Pact callee runs authorize as `pact:NAME` met with the agreer's current scope (`pacts.agreed_by`), allowing pact calls to run within their pinned ritual in RBAC and org mode and stopping them if the agreer is narrowed or revoked; `pact_agree` and callee-side `pact_offer` check the agreer's scope at agreement time.
- Operator `pact_call` acceptance rituals now run as `operator:NAME`, and owner/operator acceptance runs draw from the caller's pool (never as `pact:NAME`); the operator's name now reaches the peer in `Call.asked_by`.
- Held child writes resolve `held_grants` against the step's own child `(ritual, hash)` rather than the root ritual.
- All five ritual-creation paths (`inscribe`, `session_inscribe`, `proposal_accept`, `reliquary_inscribe`, `reliquary_import`) now share one save path and `Act::Save`; `proposal_accept` enforces `OrgPerm::Ritual` in org mode, and `propose_ritual` is no longer refused under `rbac.enforce` when org mode is active.
- Every run-starting path (`invoke`, `rehearse`, `revive`, `recast`, jobs, rite stages) statically checks the full pinned call tree at run start via `Act::Run` in every mode; newly created single-owner familiars must list pinned child rituals explicitly.
- Continued work (`revive`, `recast`, jobs, rite stages, and rite `Touchstone`/`Assay` gates) preserves `on_behalf` across multi-hop revives/recasts, job runs, and rite stages, and enforces the meet of both current scopes at every operation and held-write apply; revoking either principal stops the run.
- `revive`, `recast`, and `cancel` now check `Act::See` visibility and return `not_found` for runs the caller cannot see.
- In org mode, read RPCs are now charter-checked via `OrgPerm::Rpc`, and row visibility (`get`, `events`, `list`, `petitions`, `fence_list`, `audit_export`, `epitaph_*`, `glean`, `pool_draws`, `job_status`, `job_item`, `job_retry`, `rite_list`, `rite_show`, `rite_events`, `rite_advance`, `rite_falsify`, `rite_assert`, `pact_call_status`, `pact_show`, `pact_history`, `pact_export`, and `assay_compare`) is scoped via `Act::See` to the caller's own records, its subtree, petitions it may decide, or everything with an `audit_*` RPC (hidden rows answer as `not_found` or omitted); non-org visibility is unchanged for non-org roles.
- `org_admit` now preserves a familiar's local `pact:` and `attune:` entries across re-chartering.
- Signed operators are now refused host-path reads on `inscribe`, `rite_start`, `rite_rehearse`, `drill`, `assay`, `glean`, `pact_offer`, `pact_verify`, and `reliquary_import` via `Act::ReadPath` (owner-only), and sandboxed drills (`drill_inline` / `drill`) are restricted to `Owner`.
- Unsigned `subscribe` on `core.sock`, `agent.sock` method dispatch (now allowing `ping` for parity with signed `core.sock`), `session_bid` model checks, familiar channel checks (`dispatch_as`, drill touchstones, `compile_as`, `propose_ritual_as`, `drill_draft_as`), and `dispatch_operator` now all decide through `Core::authorize` (supporting wildcards in `familiars.allowed`, `Act::Pact`, `Act::Attune`, and org charters); `dataset_export` and `audit_export` host-file writes are keyed on `PrincipalId` (Owner/Admin).
- Familiar allow-lists (`authorize`, `compile`, `propose_ritual`, `drill_draft`) and proposal `occupied` checks now use `scope::pattern_covers`, and grant paths are normalized once before `covers`, `meet`, and `contains`.
- Org `Run` and `Save` refusal messages now use the unified `authorize` denial wording.
- Owner-only handler checks in `grant` (`open_target` confirmation and floor/target lowering), `grant_confirm`, floor-lowering `revoke`, floor-lowering `ritual_remove`, and `check_path_target` now key on `PrincipalId::Owner` (and `experiment_sweep` pool selection keys on `PrincipalId`) rather than `audit::current_actor()`, closing a fail-open gap when no `ActorGuard` is bound.
- Added `scripts/check_authority.py` (and its `--self-test` suite) to CI to enforce that all authority decisions go through `Core::authorize` outside an explicit, count-checked, non-stale allowlist with ledgered reasons.
- **Held child writes whose parent was already pruned fail closed.** `audit_prune` now preserves the full ancestor chain of any pending or executing petition; permits of held child writes whose parent summon was pruned before this fix are refused (fails closed) rather than proceeding without the originating root hash.
- **A held fast-forward binds the whole commit range.** A held `git.merge_ff` is now bound to both the trunk's SHA and the source branch's SHA. Before, only the source was bound: if the trunk was rewound while the petition waited, the approved fast-forward silently carried commits the owner never saw. Now a rewound or advanced trunk, like a moved source, makes the petition `stale` and nothing merges. Merge petitions filed by an earlier build recorded only the source SHA; they fail closed as `stale` and need to be held again.

### Removed

- Removed the Ratatui terminal UI (`ratatui` and `crossterm` dependencies) and the no-argument terminal workbench; running `summonr` with no arguments now always prints help and exits `0`.
- Removed `scry` (`watch`), `daemon` (`panel`), and `console` (`shell`) commands; all six spellings now fail as unknown commands (exit `2`). Live views will return later as dedicated GPUI panel windows.

### Fixes

- **Example 11 (update watch) grants its brief and notification with `--hold never`.** Under the new approval floors, `install.sh` granted every write at `hold: always`, so the weekly brief and desktop notification were held instead of written. The update itself keeps the default floor and the ritual's `hold: true`.
- **`audit verify-bundle` checks epitaph bodies and chain continuity.** Offline evidence bundle verification (`verify_evidence_bundle`) now verifies each epitaph's `body` against the SHA-256 digest in its signed link (`epitaph::check_body`), cross-checks the bundle's `seq` and `run` columns against the signed link and body, and verifies full `seq`/`prev` chain continuity from `seq 1` with zero `prev` across the bundle's epitaphs (whether `window.from_ms` is set or not, since `audit_export` never windows `epitaphs`), failing with `verification_failed` (exit `15`) on mismatch.
- **`git.apply_patch` queries `git apply --numstat -z` / `--summary`, cross-checks `data.inspect_patch`, and refuses patches touching existing symlinks or gitlinks.** Before running `git apply`, `git.apply_patch` now asks `git apply --numstat -z` (forward and `--reverse`) and `--summary` with `--index` for the exact paths and modes git will touch, runs `.git`, symlink (`120000`), and gitlink (`160000`) checks against the git index (`git ls-files -s -z`) and worktree (`symlink_metadata`) on git's path list, and refuses (failing closed) if git's path set differs from `data.inspect_patch`'s `files`. `data.inspect_patch` also collects `rename old`/`rename new` alongside `rename from`/`rename to` and `copy from`/`copy to`, rejects trailing tokens after quoted paths, and strips only trailing timestamps on traditional unified diff headers, and `delegate` feeds git's path list into `data.paths_outside`.
- **Stopped `core status` validates `config.yaml` instead of checking only file existence.** When no core is running, `summonr core status` (`--json` and human output) now parses `config.yaml` and reports `config_valid` (`true` or `false`) and `config_error` (the parse error string or `null`), setting `config_loaded: false` whenever `config.yaml` fails to parse instead of claiming `config_loaded: true`.
- **`launch check` distinguishes unparseable `config.yaml` from missing `agents:`.** When `config.yaml` fails to parse, `summonr launch check` (`possess check`) now advises fixing `config.yaml` instead of suggesting an `agents:` snippet; valid configurations without `agents:` keep the `agents:` snippet.
- **`help pool` lists `list`, `draws`, and `kill` and their flags.** Added a complete help descriptor for `pool` (`pools`) covering `list`, `draws [POOL]`, and `kill NAME`, plus `--presence` and `--json`.
- **Book clarifies `data.assert` outcome (`invalid`) and CLI `--json` vs MCP field names.** Updated the `data`, ritual format, outcomes, and glossary pages to note that `data.assert` (`- assert:` and `- fail:`) ends runs with outcome `invalid` (exit `11`), and documented the mapping between CLI `--json` envelopes (`outcome`, `data.id`, `data.result`, `record`, `petition`) and MCP `structuredContent` responses (`state`, `run_id`, `result`, `get_record`, `list_held_actions`).
- **`data.inspect_patch` and `git.apply_patch` parse file modes as octal and fail closed.** Mode headers (`new file mode`, `deleted file mode`, `old mode`, `new mode`, and `index <old>..<new> <mode>`) are now parsed numerically in octal and checked against the file-type mask (`mode & 0o170000`): regular file modes (`0o100000` with any permission bits, including leading zeros such as `0100644`) remain allowed, while non-canonical symlink (`0120000`, `120777`) and submodule (`0160000`, `160644`) forms, other non-regular file types, and unparseable or malformed mode lines are refused.
- **Owner-configurable `data.*` size ceiling (`limits.data_bytes`).** `limits: {data_bytes: N}` in `config.yaml` configures the encoded JSON byte cap across all `data.*` operations (default 1 MiB; allowed 64 KiB to 16 MiB; rituals, `mana`, familiars, and MCP callers cannot raise it). Oversized values now report the step, actual encoded size, ceiling, and both fixes (return less data or ask the owner to raise `limits.data_bytes`).
- **`pool list` formats time budgets as human durations.** `summonr pool list` now prints time remaining, spent, and reserved as human durations (`10h`, `2h 30m`, `45s`) instead of raw milliseconds. `pool list --json` keeps milliseconds.
- **`allow --confirm` prints the outcome line last.** `summonr allow NAME --confirm [--hash H] [--diff]` (keyword `grant NAME confirm [hash H] [diff]`) now prints any diff above the outcome line (`Confirmed …` or `Review only — nothing approved yet.`) and omits diffs over 40 lines unless `--diff` (`diff`) is passed.
- **Unique run ID prefix lookup.** CLI commands (`record`/`elegy`, `logs`, `stop`/`banish`, `resume`/`revive`, `recast`, `history --children`/`--before`, `fence`, `petition`) and MCP tools (`check_run`, `get_record`, `stop_run`, `list_fences`) now accept any unique prefix of at least 8 hex characters (with or without `s-`). Prefix lookups respect caller visibility boundaries (an agent caller resolves only among its own runs) and refuse ambiguous prefixes with the matching candidates listed.
- **`core stop` and `core restart` no longer escape systemd supervision.** When the running core is the main process of a `systemd` service unit (`INVOCATION_ID` is set, the leaf cgroup is a `.service` unit other than `user@`, and its parent is PID 1 or the `systemd --user` manager), `summonr core status` reports the supervisor and unit name, and `summonr core stop`, `summonr core restart`, and raw `shutdown` RPCs refuse (exit `5`) with the `systemctl` command to use instead. When `INVOCATION_ID` or `NOTIFY_SOCKET` is set without meeting those conditions, `core status` reports `unknown` and `core stop`/`core restart` proceed with a warning naming the unit. Auto-spawned cores clear `INVOCATION_ID` and `NOTIFY_SOCKET`.
- An empty `SUMMONR_HOME` environment variable (or empty `--home ""`) now fails immediately with exit `2` naming the variable instead of silently using the current working directory.
- `summonr help COMMAND` lists exit codes in numeric order (`2` before `10`). JSON descriptors are unchanged.
- A familiar that names a ritual it may not use (over `agent.sock`, a signed request, or MCP: describe, preview, run, rehearse, drill, compile and propose, and a drill's touchstone) no longer hears "no ritual `X` in the grimoire", which read as "not saved" even when it was. It now hears "no ritual `X` that familiar `F` may use: it isn't saved, or `F` isn't allowed to call it (the owner allows it with `summonr familiar allow F X`)". The answer is identical for a ritual that is saved but not allowed and one that does not exist, so a familiar still cannot learn which rituals exist. The owner's answer is unchanged.
- The `git` reagent page (and the `unbound:` note in the ritual format) said `git.commit` is unbound; a held commit binds to its branch's head and staged tree, as the code does. The page also no longer claims `git.merge_ff` binds the trunk: it binds the branch commit and re-checks the fast-forward at permit time.
- A possessed familiar can use `record`, `stop` and `proposal submit` (or `elegy`, `banish` and `offering submit`). Before, the CLI refused all three, because its allowlist checked the flag spelling while commands are parsed to the keyword spelling. The core's own boundary was unchanged.
- **Atomic audit writes everywhere.** Evidence pruning (`audit_prune`), compliance bundle exports (`audit_export`, staging file exports before rename inside the audit transaction and failing closed on audit errors), startup config anchoring (`config.loaded`), non-relayed petition denials (`petition.decide`), and runtime RBAC reagent denials (`rbac.reagent_denied` / `org.denied` + `rbac.denied` event) now commit their state changes and `audit_log` rows in a single SQLite transaction so a failed audit write rolls back the change.

## [0.4.0] — 2026-12-06

### Owner presence (part 1)

Safety-critical owner acts can require a touch on a FIDO2 security key. **Nothing changes until you enrol a key.** See [Owner presence](book/src/schools/abjuration/presence.md), including its honest limits.

- **`summonr presence enroll | status | remove | reset`**, both spellings. Enrolment takes an `ed25519-sk` key (`ssh-keygen -t ed25519-sk`), proves a fresh touch, and prints the `sudo` command that installs the root-owned `/etc/summonr/presence-policy`.
- **Gated acts** need `--presence KEY` (keyword `presence KEY`): grants and grant confirmation, petition permits, proposal accepts, fence clears, familiar admission and charters, pact acceptance, org and role changes, witness and peer changes, `audit_prune`, `reliquary_add_peer` and `presence remove`. The CLI shows a one-line summary rendered from the act's canonical manifest, then signs with `ssh-keygen -Y sign`. Acts that only reduce power never need a touch.
- **Signatures bind the act:** each uses a single-use challenge issued by the core (120 s, invalidated on restart), and the core recomputes the manifest at claim time. Petition manifests carry the exact arguments and digest; grant manifests carry the ritual's current definition hash. Requires the user-presence flag and a strictly increasing key counter.
- **Fails closed:** after enrolment, a missing, invalid or non-root-owned policy file refuses every gated act. An RPC method that isn't classified in the gate table counts as gated.
- **Breaking, once enrolled:** `petition permit all` is refused. Permit each petition by its id.

**Honest limits:** presence protects against agents that don't run as your computer user, and proves presence, not informed approval. Signatures re-checked at use, `presence adopt`, signed policy state and witness acknowledgement come in part 2.


## [0.3.3] — 2026-12-06

### Security

- **`witness compare --live` reports a cut-short local chain.** Before, it said "witnesses agree" after the local epitaph chain was truncated behind a head a witness had countersigned. It now reports `truncated: true`, with `local_behind` or `local_missing` and both sequence numbers. `--json` returns a `chain_truncated` error, exit 15.
- **Model-written text can't hide what you approve.** Terminal control sequences (ESC/CSI, carriage returns, bidi overrides) in model-written text are shown visibly as `⟦U+XXXX⟧` on the petition, fence, assay, run and session screens. `--json` is unchanged.
- **`permit all` applies only the petitions you were shown.** `summonr petition permit all` now needs the snapshot the listing prints: `permit all through ID` / `approval permit --all --through ID`. If newer petitions arrived, it's refused with a conflict (exit 5) and nothing is decided. **Breaking:** a bare `permit all` is refused with a hint. `deny all` is unchanged.

### Internal

- Fixed the intermittent "Text file busy" test failures at the cause: a fork race on freshly written test scripts.
- Small CLI cleanups with no behaviour change: a shared ledger-event renderer, borrowed reply rows, simpler warning assembly and a single possession-greeting decoder.

### Also in this release

The changes listed below, previously under Unreleased, ship in 0.3.3.


- `record last`, `logs last`, and `epitaph last` select the latest ended top-level run.
- Human fence listings show failed and uncertain writes that need attention. Use `--all` for history or `--pending --json` to opt into filtering in scripts.
- Formatted grant scopes as assignments and grouped the human grant list by ritual and content hash.
- Grouped the terminal help by task. Use `summonr help all` for the full command and clause reference.

### Reagents

- **Static headers for remote MCP servers:** `mcp_reagents.NAME.headers` sends plain, non-secret headers on every request to a `url` server (Google Cloud MCP servers expect `x-goog-user-project`). Credential-like names (`authorization`, anything containing `key`, `token`, `secret`, `password` or `auth`), headers Summonr manages, and values with line breaks are refused at config load.

### CLI & Docs

- `summonr allow list [RITUAL] --json` reports standing grant bindings, scopes, suspension relative to the latest version, and familiar assignments. The Asylum grants checker uses this command.
- Grant confirmation reviews explicitly say that approval is pending and show the command for the reviewed hash. JSON includes `approved` and `next`.

### Reagents

- `gh.pr_open` checks that a newly created PR is open on the requested branch and that the URL matches. Existing `open-pr` rituals pick up this check when the core is upgraded.

### Reagents & Rituals

- **Remote Streamable HTTP MCP transport and `token_command` (`mcp_reagents`):** `mcp_reagents.<name>` now supports remote Streamable HTTP MCP servers (`url: https://...`, plus loopback `http://` for local tests) alongside local stdio `command:` servers, parsing both `application/json` and `text/event-stream` responses with `Mcp-Session-Id` propagation and `redirects(0)`. Optional `token_command` / `token_env` / `token_ttl_secs` mints short-lived `Authorization: Bearer` tokens inside the core with in-process caching and automatic refresh on HTTP `401`, never storing tokens in `config.yaml` or recording them in evidence/cassettes.
- **`colab` reagent (`colab.acquire_runtime`, `colab.upload`, `colab.download`, `colab.execute_wait`) and `examples/colab/colab-job.yaml`:** adds token-isolated file transfer (`upload_root` / `download_root`, ≤ 50 MiB, keeping `get_runtime`'s `connectionInfo.token` strictly inside the reagent and out of models, records, epitaphs, and cassettes), bounded retry/fallback for `create_runtime` (`DEADLINE_EXCEEDED`, `FAILED_PRECONDITION`, `RESOURCE_EXHAUSTED`), and `DEADLINE_EXCEEDED` reattach for `execute_code` with identical `executionId`, plus a zero-model `colab-job` ritual with guaranteed `finally` runtime deletion.
- **Zero-model `land` ritual (`rituals/repo/land.yaml`):** pushes a clean branch worktree, opens or finds its pull request, polls CI checks in a bounded loop, merges on green bound to the exact passing head SHA (`gh.pr_merge` with `expect_head`), and cleans up the remote branch, worktree, and local branch — returning `{state: landed | ci_failed | head_moved | timed_out, pr, head_sha, merge_commit, checks, cleaned}` cleanly without merging on red CI, moved head, or timeout.
- **`gh.pr_checks_wait` and `gh.pr_merge` `expect_head`:** added `gh.pr_checks_wait` (read: bounded polling over `gh.pr_checks` honoring `interval_ms`, `timeout_ms`, `auth.deadline`, cancellation, and optional `expect_head`) and optional `expect_head` SHA verification on `gh.pr_merge`.
- **`git.delete_remote_branch`:** added `git.delete_remote_branch` (write: refuses trunk and unmerged remote branches, deletes merged remote branches without `--force`, and succeeds cleanly with `existed: false` if already deleted); `git.delete_branch` also accepts branches merged into the fetched remote trunk (`<remote>/<trunk>`) via compare-and-swap `git update-ref -d`.

## [0.3.2] — 2026-12-06

### Security

- **Possessed plain CLI routes through `agent.sock` and never auto-starts a private core:** when `SUMMONR_SOCKET` is set (or an `agent.sock` authenticates the current OS UID while `core.sock` is absent), the plain `summonr` CLI never auto-starts a private core. Familiar-allowed commands (`run`, `grimoire`, `record`, `wait`, `stop`, `petition list`, etc.) go directly through `agent.sock` under the same core boundary as MCP; `summonr core status` reports possession through `agent.sock`; and owner-only commands (`familiar`, `allow`, `inscribe`, `core stop`, etc.) are refused with exit `4` and a `next:` hint.
- **Linux `agent.sock` (`SO_PEERCRED` familiar boundary):** configure `agents: {group, dir?, users: {<os-user>: {familiar: <name>}}}` in `config.yaml` to expose a second group-accessible socket (`0660` in a `0750` group-owned directory, keeping `core.sock` `0600` owner-only). The core authenticates every connection from the kernel's peer UID, refuses unmapped UIDs before reading any frame, refuses owner-only methods and spoofed `caller`/signed frames with exit `4`, and audits refusals as `agent_socket.refused` under actor `agent:<user>/<familiar>`.
- Added `summonr mcp --socket PATH` (`socket PATH` in keyword spelling), `SUMMONR_SOCKET` support, and `agent.sock` auto-discovery so a shell-capable agent running as a separate OS user connects with familiar-only authority and no private key file.
- **Possession (`summonr launch` / `summonr possess`):** launch any agent CLI as a familiar's mapped OS user via `sudo -n -u USER -- env -i ...` with a cleared environment (`PATH`, `HOME`, `LANG`, `TERM`, `USER`, `SUMMONR_SOCKET`, plus optional `agents.possession_env`), process-group signal forwarding, audited `possessions` records (`possession.start` / `possession.end`), and `launch list` / `launch end ID`. Possession always requires a separate OS user.
- **Possession doctor (`summonr launch check [NAME] [--json]` / `summonr possess check [NAME] [returning json]`):** read-only Linux setup check covering `config`, `group`, `owner_in_group`, `socket_dir`, `tmpfiles` (warning), `core`, and per-user `user`, `user_in_group`, `familiar`, `sudo`, `binary`, and `boundary` (verifies the agent user cannot read state/config/`core.key` or connect to `core.sock`), printing exact fixes in order and exiting `15` on failure.

### Reagents

- **Quick-Venetian merge gate (`rituals/team/review-panel.yaml`), `git.diff`, `data.flag_diff_claims`, and `scripts/panel_experiment.py`:** added `git.diff` (read: bounded 256 KiB unified diff and changed file list), pure `data.flag_diff_claims` (flags unverifiable test/CI/approval claims in added diff lines, normalizing zero-width and homoglyph obfuscation), the read-only `review-panel` ritual (pre-filters claims, draws qualified judges across distinct model families via `lot.draw`, votes blind in parallel, and applies an asymmetric counting rule in pure `data` ops), and `scripts/panel_experiment.py` (`--qualify`, `--mode offline|live`, `--prefilter/--no-prefilter`, `--repeats N`).
- **Recorded random draw (`lot.draw`):** added the core-provided `lot` reagent (`lot.draw`, effect `read`, determinism `random draw, recorded`) for drawing `count` items without replacement using multi-source SHA-256 CSPRNG randomness (`os_csprng`, `run_id`, `step_inputs`, with an `EntropySource` extension point following Mowbray & Gollmann 2007) and optional `distinct_by` expressions. Needs no grant, counts against `mana.tool_calls`, records `{drawn, seed, sources}` in run evidence and cassettes for exact `--replay --strict`, and keeps `data.*` strictly pure.
- **`delegate` ritual (stage 1 preview) and supporting ops:** added `rituals/team/delegate.yaml` (zero-model delegation with worktree creation, pinned-file hash verification, untrusted result decoding, patch safety checks, isolated check execution, and deterministic verdicts), `examples/team/stub-worker`, and `examples/team/worker-check` (runs checks via `sudo -n -u <user> -- /usr/bin/env -i` with the user configured in `config.yaml`).
- **`git.hash_paths` and `git.apply_patch`:** added `git.hash_paths` (read: SHA-256 hashes and combined digest of relative paths using `O_NOFOLLOW`, refusing symlinks, `..`, and `.git`) and `git.apply_patch` (idempotent write: applies unified patches in a branch worktree via `git apply --index`, refusing trunk, absolute paths, `..`, `.git`, symlinks, and submodules before touching disk).
- **Pure worker-result and patch ops (`data`):** added `data.decode_result` (bounded `SUMMONR-RESULT <base64 JSON>` decoder and worker report validator), `data.inspect_patch` (unified diff path/mode validator), and `data.paths_outside` (path-boundary scope check). `cmd.read` and `cmd.write` now also include `duration_ms`.
- **`gh` CI checks and issues:** added `gh.pr_checks` (read: head SHA, check runs/status contexts, `complete`, and `passed`; zero checks always reports `complete: false, passed: false`), `gh.issue_list` (read: `state`, `labels`, `since`, `limit ≤ 100`), `gh.issue_read` (read: issue body and comments with bounded text), and `gh.issue_comment` (idempotent write: keyed by content hash so retries never double-post).
- **`cmd` long-running timeouts:** added `commands.<name>.timeout_ms` (1 to `14400000` ms / 4 hours, `cmd` only; values above 4 hours fail config load naming the maximum).
- **Shared worktree root and disposable build dirs:** added `repos.<name>.worktree_root` (existing absolute directory checked at config load; `git.worktree_add` creates `<root>/<branch-slug>` preserving setgid group ownership) and tightened `repos.<name>.disposable` in `git.cleanup_plan` / `git.remove_worktree` to match strictly on path boundaries and nested ignored directories (for example `book/build`).

### CLI & Docs

- **Mana meter (Freehand, arXiv:2612.02442):** live sessions (`session` / `summon`) append a pure one-line usage/ceiling meter (`[summonr] turn N | requests ... | tokens ... | cost ... | ...`) after every turn and record it in session evidence; MCP run results (`run_ritual`, `check_run`, and projected `ritual_*` tools) include `mana: {requests: {used, limit}, tokens: {used, limit}, cost: {used, limit}, time: {used_ms, limit}}`.
- `summonr inscribe --check-all` checks saved ritual versions read-only. Core startup logs the failure count and shows it in core status.

### Docs

- **Book and README:** a note from the creator at the top of the README, and an epigraph opening every chapter, school, Asylum trial and tutorial step (Wolfe, Bakker, Le Guin, Tolkien, Cervantes, Rilke, Moorcock and others). The Panel of judges page reports the live measurements honestly, including where a single judge beat the panel.

### Fixed

- **Stored historical rituals with legacy `essence` no longer break `allow --confirm`:** `Store::ritual_by_hash` and the offline `compile` dependency resolver now use `ritual::decode_stored`, accepting legacy `essence` as `mana` on stored records while refusing records that contain both keys. User-facing parses (`compile`, `inscribe`, MCP `propose_ritual`) continue to reject `essence`.
- **Model step `name` templates now fail at compile time instead of run time:** `summonr compile` validates literal `model.name` (and top-level `model`) for `backend/model` form and refuses bare templates such as `name: "${j}"` at compile time, pointing authors to the closed-set `one_of` + `choose` form (which works per item inside `each` / `parallel`).
- Startup verification failures include recovery commands. The book covers mixed installations, leftover MCP processes, Linux group refresh, and ritual revalidation.
- Core status reports the running version and binary path. The CLI and MCP warn on a version mismatch, and MCP cold starts check the database’s recorded writer version.
- **The core refused to start on databases with runs from before audit cross-anchoring.** v0.3.1's startup check required a `summon.finished` audit entry for every run, so a database with runs recorded by builds from before anchoring existed failed with `audit_log is missing summon.finished cross-anchor`. Such a run is now counted as `legacy_unanchored_runs` in `summonr audit verify`. Only runs that come before the first anchored run and ended before 2026-12-01 qualify; every later run must still be anchored, so truncating the audit log's tail is still detected.

## [0.3.1] — 2026-12-05

### Breaking

- **Child processes no longer inherit your ambient environment.** `git`, `gh`, `trial`, `cmd`, `mcp`, `wasm`, and `tsa` child processes clear the environment (`env_clear()`) and inherit only a minimal non-secret baseline (`PATH`, `HOME`, `LANG`, `TERM`, `TMPDIR`, `USER`, `XDG_CONFIG_HOME`, `XDG_CACHE_HOME`, `XDG_RUNTIME_DIR`). If your workflows need credentials or agent sockets, allowlist them explicitly in `config.yaml`: `git_env: [SSH_AUTH_SOCK]`, `gh_env: [GH_TOKEN]`, or `repos.<name>.test_env`. Summonr's own sensitive variables remain refused.

### Demo

- With no model found, `summonr demo` replays a real recorded run (local Gemma 4 26B, 2026-12-05) of five TAT-QA questions offline, labelled as a replay, instead of exiting 8. It verifies the cassette and makes no model calls. `summonr demo --benchmark` runs the same five questions live with your model.
- New example `examples/tatqa/` and the book page "TAT-QA: let code do the arithmetic", with the 300-question result: direct 53.0%, chain of thought 57.3%, Summonr 78.0% exact match, on one local model.

### Security

- State, runtime, and config directories are created with mode `0700`, and `summonr.db` / `-wal` / `-shm` with mode `0600`. Existing installs with looser permissions are tightened on core startup and logged once.
- Petition decisions record `decided_by` (`owner` when unsigned, or the signed caller identity) in the `petitions` row, the sealed petition epitaph (re-verified on `summonr verify`), and `audit_log` (`petition.decide`).
- `audit verify` now checks that every run epitaph (including crash-recovered `interrupted` runs) has a matching `summon.finished` cross-anchor in `audit_log`, catching tail truncation across finished runs.
- `examples/10-bughunt/test.yaml` holds `trial.run` by default (`hold_exec: true`, `unbound: true`) so model-written test code is reviewed before execution.

### CLI & Docs

- Runs refused for paused grants after `inscribe --replace` now say grants are paused and suggest `summonr allow NAME --confirm`.
- `summonr verify --help` now lists `--key K`, `--tsa-ca F`, and exit code `15`; refreshed the `demo` row in `book/src/cli-mcp/cli.md`.
- Added `SECURITY.md`, `CONTRIBUTING.md`, `.github/ISSUE_TEMPLATE/`, and a SHA-pinned `.github/workflows/release.yml` for Linux x86_64/aarch64 tarballs and `SHA256SUMS`.
- Retitled the tutorial to **Build your first familiar** and removed the `vizier` name from current docs.

## [0.3.0] — 2026-12-05

### Language

- Added `data.unique_by`, `data.coalesce`, `data.flatten`, `data.range`, and `data.index_of`. `data.lines` can number lines. These operations have compiler-checked result types.
- Use `each.keep` to retain only the outputs later steps need. Loops still support up to 32 parallel items. The compiler warns when a large loop feeds a data operation without limiting its saved outputs.
- Conditions and filter predicates have string helpers for case conversion, trimming, substring checks, and prefix or suffix checks. Pass values into a filter with `params`.
- `number` is an input type for finite decimals. Integers and decimals compare numerically, including large integers. Schemas can explicitly allow null alongside one other type, and return type errors identify the first mismatching field.
- Add `finally` steps for cleanup after success, failure, exhaustion, or cancellation. Cleanup has a separate time allowance and uses the model budget left over. The run records what cleanup did, including its failures.
- A model step can choose from a declared list with `one_of` and `choose`. Previews and assays show the possible models, and a choice outside the list is refused before inference.
- Use `reading name=PATH` or `--arg-file name=PATH` to read a ritual input from a regular file up to 1 MiB. One trailing newline is removed.
- The Python SDK supports the new data and expression operations, loop output selection, typed list inputs, input-scoped roots, cleanup, file walks, model routing, and window designs. The published schema includes window metadata.

### Authority

- Grants follow a ritual's content hash. Replacing a definition suspends its old grants. Review what changed with `allow RITUAL --confirm` and confirm with the reviewed `--hash`. Non-owner callers invoke saved rituals by name. A file invocation uses existing grants only when its content matches.
- File and sight grants can use `--under DIR` for a root selected at run time. The grant narrows to that root, including when a child ritual takes its root as an input. `file.walk` lists a bounded directory tree and refuses symlinks along the path.
- `allow check` lists missing grants and the commands to add them, including child requirements and rules that depend on inputs. The CLI explains how to select several tools in one `--select` flag.
- Agents can propose a ritual over MCP for owner review. Owners can review, accept, or reject the pinned definition. Acceptance saves the reviewed ritual and grants nothing.
- A live session belongs to the principal who opened it. Session bids use the same model authorization and budget checks as ritual runs. A session can be saved as a ritual by a caller with inscription permission. Calls on independent sessions can proceed concurrently.
- Held Git pushes and merges bind the reviewed commit. Held GitHub merges bind the PR head and base. Pushes exclude automatic tag and submodule pushes. Approval checks current authority before checking the target.
- Organization mode adds signed charters, scoped summoners and familiars, local signer selection, and owner activation. Active charters constrain grants and held writes. A charter error blocks the affected authority decision.
- Authority changes and their audit entries commit together. Signed calls retain the acting principal in the record. Under enforced RBAC, subscriptions and shutdown require authorization. Only an admin can write audit exports to a file.
- Pacts with shared request, token, or tool budgets admit one call at a time and cap each call at the remaining total. Recorded tool charges count toward the total. Interrupted calls with uncertain usage retain their reservation.

### Evidence

- `--brief` gives a compact result, usage, and child run IDs on a waited run or record. `history --children RUN --recursive` walks the full run tree. Waited JSON responses expose the outcome at the top level, while live tree progress goes to stderr.
- Failed items in a continuing loop appear in run warnings. Partial results keep completed top-level model and child outputs. Unreached branches are marked skipped, including nested branches.
- Drills can supply a default response after listed answers run out and accept input overrides at launch. An owner can run local write paths in a sandbox with disposable repository and file copies.
- Replay reports unused recordings. With `--strict`, unused entries end the run as `drifted` (exit 12). Recordings include failed attempts, and the new format matches calls by step and item. Existing v1 cassettes still replay.
- Previews and records show the generation limit and what set it. Provider capability declarations appear in the recorded evidence and model fingerprints.
- A finished run accepts no further events. Chain verification reads a consistent snapshot while runs continue. A missing run row is reported as uncheckable. Detecting a consistent rollback or lost chain tail still requires an independently retained chain head.
- Signed audit bundles are checked for gaps and broken links, and failed verification results are refused. Audit pruning rejects out-of-range retention periods. The governance guide describes the evidence Summonr supplies for an audit.

### Demo

- `summonr demo` does real work: run inside any Git repository, it reads recent history with the new read-only `git.log`, counts and groups the commits in code, and asks your real model to draft release notes. The draft is a held write of `RELEASE-NOTES.draft.md`: Enter declines and nothing is written; `--yes` approves. A footer shows what the ritual could touch, what it spent, and the verified receipt. Outside a repository it uses a small seeded playground.
- `summonr demo --boundaries` keeps the attack scenario: the model reads a prompt injection, a signed agent's out-of-scope write is refused, a loop stops at its model-request budget, and a held commit bound to HEAD and the staged tree waits for `y`.
- The demo uses a real model chosen by `--model`, the configured default, or local Ollama. If no usable model is available, it exits 8 with setup instructions; it never falls back to a fake model.
- The getting-started walkthroughs use real inference. The receipt example extracts discounts, then uses arithmetic to calculate totals.
- Update Watch adds a weekly Omarchy update brief, a digest-bound approval for opening the updater, and install and uninstall scripts. The brief shows reboot status and installed and running model-server builds. It can skip its optional model call while the GPU is busy.
- Bughunt adds a staged review and reproduction workflow, Rust and Python benchmark cases, scoring and triage, and disposable test worktrees. The Test Lab and herd examples demonstrate evidence-based review and verification.

### Evidence and data

- `summonr dataset export FILE` (keyword: `summonr exhume FILE`) writes one JSONL line per model step of ended runs: the exact request, the parsed and raw response, usage, outcome, ritual hash, model fingerprint, and labels from your petition decisions, assay verdicts and drift. Filter by ritual, date or outcome; `--fingerprints-only` keeps digests instead of text. The export warns that it may contain file, mail and web contents, refuses to overwrite without `--replace`, and is owner-only.
- Owner-only commands run inside a known agent process (`claude`, `codex`, `gemini` and others) print a warning that a same-user agent can act as you. They are never blocked; `SUMMONR_NO_AGENT_WARNING=1` silences it.

### Runtime

- The terminal workbench has live run cards, petition review, and an execution view that shows branches, steps, and evidence. The optional Linux desktop adds independent run and rite windows, a timeline, an assay comparison lab, and guided launch, proposal, and held-action review.
- Per-command help is available with `--help` or `help COMMAND`, including a JSON description. `--home` selects an isolated home, and core status shows the home, configuration, and backend. A misplaced or invalid configuration gets a specific diagnostic. Simultaneous cold starts wait for the same core.
- Save a directory of rituals in dependency order. Dependency cycles are identified before saving. The bundled repository rituals validate their output contracts and report failed status items. Rite stages can read accepted outputs from earlier dependencies, and rejected stage launches are recorded as failures.
- `stop --all` stops active runs, and a waited invocation can use `--cancel-on-drop`. Cancellation can interrupt a running step and closes an in-flight plain-HTTP model connection.
- Configured commands can receive an explicit environment allowlist and one multiline stdin input. Command failures include the program's diagnostic output. Command-backed model providers can run a configured program and validate its output, including a reply wrapped in a single JSON code fence.
- OpenAI-compatible and Ollama providers can declare schema and seed behavior and set a generation cap. `attune` or `probe` checks those capabilities and reports mismatch (exit 12) or inconclusive results (exit 13). Over MCP, familiars can probe only providers the owner has granted. One probe can run per core, with up to 10 inference requests.
- Model truncation errors show the limit and available usage details. Repetition-limit output is treated as invalid output so the ritual can use its invalid-output handling.
- Large pure loops produce smaller records and resume from per-item checkpoints. Older checkpoints are still readable. The worktree command reports a missing remote trunk directly.
- HTTP and IPC reject malformed framing and enforce message limits. The WASI runner bounds stderr and reports early process exits. The workbench bounds command input, and the desktop lab bounds loaded assay data.
- SQLite upgrades are versioned and transactional. A panic while holding the database lock stops the core so the next start can recover. Key files are published atomically.

### Breaking

- Rename `essence:` to `mana:` in authored definitions and use `mana` in SDK and session request fields. New input using the old spelling, including `--essence`, is refused with a hint. MCP invocation overrides still use `limits`. Saved rituals and signed receipts remain readable.
- Replace checks for `invalid_invocation` with `invalid_syntax` for command shape and `invalid_input` for values and contracts. Both exit 2. CLI syntax errors include a zero-based argument index.
- CLI commands refuse surplus positionals, missing targets, and invalid trailing arguments after help. The new `reading` clause reserves that word in name positions. `confirm`, `hash`, `strict`, `unbound`, and the charter clause words are scoped to the commands that use them.
- Mixed text templates refuse null, arrays, and objects, and traversing a null value fails. Compilation rejects reachable model steps under `mana.requests: 0` and malformed literal data pointers. Unsupported model settings are refused before a run starts.
- Holds cannot depend on model output, including through another step. A held write with no reviewable target requires `unbound: true`. Permitting an older unbound petition requires `--unbound`.
- A held Git commit binds both HEAD and the staged tree. A change to either makes approval stale. Only staged files are committed, and executable commit hooks cause refusal.
- `trial.run` requires write authority and has an `exec` effect. Simulation and replay do not execute it. Session ceilings can only be tightened. Missing model usage stops a token-capped session.
- Invalid time or cost limits, corrupt pact limits, a bad petition TTL, and startup evidence queries that fail now block work. Wasmtime preopen directory entries beginning with a dash are refused.
- The demo requires real inference and asks before committing unless `--yes` is supplied. The CLI crate now declares Rust 1.88 as its minimum version.

## [0.2.0] — 2026-11-22

### Enterprise Governance & Compliance
- **Tamper-evident Ed25519 `audit_log` (`src/core/audit.rs`, `src/core.rs`):**
  - Append-only SQLite `audit_log` hash-chained via SHA-256 and signed with the core's Ed25519 key over `summonr-audit-v1\0`.
  - SQLite `BEFORE UPDATE` and `BEFORE DELETE` immutability triggers (`audit_log_no_update`, `audit_log_no_delete`).
  - Fail-closed startup verification (`verify_integrity_on_startup`) over both `audit_log` and `epitaphs`.
  - `config.yaml` SHA-256 boot anchor (`config.loaded`), Linux `SO_PEERCRED` `(uid, pid)` attribution, and atomic `summon.finished` cross-anchoring to `epitaph_hash` inside `Core::finish_summon`.
- **Role-Based Access Control (RBAC) & Separation of Duties (`src/core/operators.rs`, `src/core/rbac.rs`, `src/exec.rs`):**
  - Ed25519-authenticated operator identities (`summonr operator new/add/list/revoke`) with enterprise roles: `admin`, `policy_author`, `agent_runner`, `reviewer`, `auditor`, `security_admin`, and legacy `author`.
  - Normalized SQLite RBAC schema (`rbac_roles`, `rbac_role_permissions`, `rbac_actor_roles`) with `summonr rbac list | role-create | grant | revoke | bind | unbind`.
  - Pre-execution reagent guard (`Run::guard_reagent_rbac` in `src/exec.rs`) that checks live SQLite bindings before any side effect, petition, or fence, logging `rbac.reagent_denied` to `audit_log`.
  - `rbac.enforce` (refuse unsigned local socket requests) and `rbac.require_independent_reviewer` (block self-approval of held petitions).
- **SIEM Export, Signed Compliance Bundles & Retention Pruning (`src/core/audit.rs`, `src/cli/trust.rs`):**
  - `summonr audit verify [--json]` (exit code `15` on tamper).
  - `summonr audit export [FILE] [--format json|ndjson] [given from=MS to=MS]` for signed SOC 2 evidence bundles (`summonr-evidence-bundle-v1`) and line-delimited SIEM ingestion (`summonr-siem-manifest-v1`).
  - `summonr audit verify-bundle FILE [key K]` for offline third-party verification.
  - `summonr audit prune given days=N [--dry-run]` for chain-preserving plaintext elegy retention pruning.
- **Capability-Sandboxed WASI `wasm_reagents` (`src/reagents/wasm_reagent.rs`):**
  - Wasm v1 magic and SHA-256 digest pinning verified on every call.
  - Unconditional `env_clear()` (zero host env inheritance), explicit `preopen_dirs`, `setsid` process-group timeout kills, bounded stdout (`max_output_bytes`), and fail-closed default effect `"write"`.
- **Documentation & Examples:**
  - Added **Part IV — Enterprise Governance & Compliance** to the mdBook (`book/src/governance/`) mapping controls to SOC 2 and ISO/IEC 27001:2022.
  - Added runnable `examples/09-redact-document/` and end-to-end `scripts/check_governance.py`.

## [0.1.0] — 2026-11-21

- Core runtime, ritual compiler, capability-scoped reagents (`data`, `file`, `http`, `sight`, `mail`, `git`, `gh`, `trial`, `cmd`, `mcp_reagents`), monetary budgets (`essence.cost` + `pricing:`), Reliquary signed ritual packs, Rites staged DAG workflows, bilateral Pacts, and Ed25519-signed `epitaphs` with witness countersignatures and RFC 3161 timestamps.
