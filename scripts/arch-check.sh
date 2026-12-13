#!/usr/bin/env bash
# Fail-closed pre-PR & CI architectural fence for Summonr.
#
# Hard Gate 1: Ward DAG purity, Cargo crate cycles, and non-dev test-support leaks
#              via `scry dom check-diff --working-tree --wards .scry-wards.toml`
#              plus offline TOML-parsed `scripts/check_crate_boundaries.py`.
# Hard Gate 2: Polyglot Rust + Python module IMPORTS cycles
#              via `leyline --root <repo> graph-check --cycles --format json`
#              with strict 0-Python-cycle enforcement and pinned Rust baseline ratchet.
# Hard Gate 3: Leyline claim freshness (when claims are anchored)
#              via `leyline --root <repo> index --finalize`
#              and `leyline --root <repo> claim-check --action verify`.
# Threat 3:    Structured `policy_files_touched` detection across committed and
#              uncommitted working-tree changes (including `git mv` renames).
# Advisory:    Co-Change Ghost Arch omens from `scry dom check-diff` (never hard-fails).
set -euo pipefail

JSON_MODE=0
REPO_ROOT_OVERRIDE=""
BASE_CLI_OVERRIDE=""
while [[ $# -gt 0 ]]; do
  case "$1" in
    --json)
      JSON_MODE=1
      shift
      ;;
    --repo)
      if [[ $# -lt 2 || -z "${2:-}" ]]; then
        echo "arch-check: --repo requires a non-empty path argument" >&2
        exit 2
      fi
      REPO_ROOT_OVERRIDE="$2"
      shift 2
      ;;
    --base)
      if [[ $# -lt 2 || -z "${2:-}" ]]; then
        echo "arch-check: --base requires a non-empty git ref argument" >&2
        exit 2
      fi
      BASE_CLI_OVERRIDE="$2"
      shift 2
      ;;
    *)
      echo "arch-check: unknown argument: $1" >&2
      exit 2
      ;;
  esac
done

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="${REPO_ROOT_OVERRIDE:-$(cd "$SCRIPT_DIR/.." && pwd)}"
WARDS_FILE="${ARCH_CHECK_WARDS:-$REPO_ROOT/.scry-wards.toml}"
BASELINE_EXPLICIT=0
if [[ -n "${ARCH_CHECK_CYCLE_BASELINE:-}" ]]; then
  BASELINE_FILE="$ARCH_CHECK_CYCLE_BASELINE"
  BASELINE_EXPLICIT=1
else
  BASELINE_FILE="$REPO_ROOT/.leyline-cycle-baseline.json"
fi
COMMITS="${ARCH_CHECK_COMMITS:-300}"
MIN_WEIGHT="${ARCH_CHECK_MIN_WEIGHT:-8}"

BASE_EXPLICIT=0
if [[ -n "$BASE_CLI_OVERRIDE" ]]; then
  BASE_REF="$BASE_CLI_OVERRIDE"
  BASE_EXPLICIT=1
elif [[ -n "${ARCH_CHECK_BASE:-}" ]]; then
  BASE_REF="$ARCH_CHECK_BASE"
  BASE_EXPLICIT=1
else
  BASE_REF="origin/master"
fi

# Validate bounded resource parameters (Threat 7).
if ! [[ "$COMMITS" =~ ^[0-9]+$ ]] || [[ "$COMMITS" -lt 1 ]] || [[ "$COMMITS" -gt 1000 ]]; then
  echo "arch-check: ARCH_CHECK_COMMITS must be an integer in 1..1000 (got: $COMMITS)" >&2
  exit 2
fi
if ! [[ "$MIN_WEIGHT" =~ ^[0-9]+$ ]] || [[ "$MIN_WEIGHT" -lt 1 ]]; then
  echo "arch-check: ARCH_CHECK_MIN_WEIGHT must be a positive integer (got: $MIN_WEIGHT)" >&2
  exit 2
fi

if [[ ! -f "$WARDS_FILE" ]]; then
  echo "arch-check: missing ward policy file: $WARDS_FILE" >&2
  exit 2
fi
if [[ "$BASELINE_EXPLICIT" -eq 1 && ! -f "$BASELINE_FILE" ]]; then
  echo "arch-check: missing cycle baseline file: $BASELINE_FILE" >&2
  exit 2
fi

# Resolve `scry` and `leyline` from env overrides or PATH (no hardcoded local paths).
# Fail closed with exit 2 if either binary is missing or not executable (Threat 2).
resolve_bin() {
  local label="$1"
  local override="$2"
  local default_name="$3"
  local resolved=""

  if [[ -n "$override" ]]; then
    if [[ -x "$override" ]]; then
      resolved="$override"
    else
      echo "arch-check: ${label} binary not executable at override path: $override" >&2
      return 2
    fi
  else
    if resolved="$(command -v "$default_name" 2>/dev/null)" && [[ -x "$resolved" ]]; then
      :
    else
      echo "arch-check: required binary '${default_name}' not found on PATH (set ${label} to override)" >&2
      return 2
    fi
  fi
  printf '%s' "$resolved"
}

SCRY_RESOLVED="$(resolve_bin "SCRY_BIN" "${SCRY_BIN:-}" "scry")"
LEYLINE_RESOLVED="$(resolve_bin "LEYLINE_BIN" "${LEYLINE_BIN:-}" "leyline")"

# Resolve base ref for diff inspection.
# Fail closed if an explicitly specified --base / ARCH_CHECK_BASE cannot be resolved.
BASE_ARGS=()
RESOLVED_BASE=""
if git -C "$REPO_ROOT" rev-parse --verify "${BASE_REF}^{commit}" >/dev/null 2>&1; then
  RESOLVED_BASE="$BASE_REF"
  BASE_ARGS=(--base "$BASE_REF")
elif [[ "$BASE_EXPLICIT" -eq 1 ]]; then
  echo "arch-check: FAIL — explicitly specified base ref cannot be resolved: $BASE_REF" >&2
  exit 2
elif git -C "$REPO_ROOT" rev-parse --verify "HEAD^{commit}" >/dev/null 2>&1; then
  RESOLVED_BASE="HEAD"
  BASE_ARGS=(--base "HEAD")
else
  echo "arch-check: FAIL — unable to resolve base ref ($BASE_REF or HEAD) in $REPO_ROOT" >&2
  exit 2
fi

# Create scratch directory for JSON payloads (avoids CLI argv size limits).
WORK_TMP="$(mktemp -d "${TMPDIR:-/tmp}/summonr-arch-check-XXXXXX")"
trap 'rm -rf "$WORK_TMP"' EXIT
SCRY_JSON_FILE="$WORK_TMP/scry.json"
LEYLINE_JSON_FILE="$WORK_TMP/leyline.json"

# Hard Gate 1a: Offline TOML-parsed manifest & ward purity check (Threat 4).
python3 -B "$SCRIPT_DIR/check_crate_boundaries.py" "$REPO_ROOT" "$WARDS_FILE" >/dev/null

# Hard Gate 1b: scry dom check-diff --working-tree --wards <wards> (Threats 1, 2, 4, 7).
# Never swallow non-zero exit codes.
SCRY_EXIT=0
"$SCRY_RESOLVED" dom check-diff "$REPO_ROOT" \
  --working-tree \
  --wards "$WARDS_FILE" \
  "${BASE_ARGS[@]}" \
  --commits "$COMMITS" \
  --min-weight "$MIN_WEIGHT" >"$SCRY_JSON_FILE" || SCRY_EXIT=$?
if [[ "$SCRY_EXIT" -ne 0 ]]; then
  echo "arch-check: FAIL — scry dom check-diff exited $SCRY_EXIT" >&2
  [[ -s "$SCRY_JSON_FILE" ]] && cat "$SCRY_JSON_FILE" >&2
  exit "$SCRY_EXIT"
fi

# Hard Gate 2: Polyglot Rust + Python module IMPORTS cycle check (Threat 5).
# Exit 1 is inspected strictly in Python against the pinned Rust cycle baseline;
# any other non-zero exit fails closed immediately.
LEYLINE_EXIT=0
"$LEYLINE_RESOLVED" --root "$REPO_ROOT" graph-check --cycles --format json >"$LEYLINE_JSON_FILE" || LEYLINE_EXIT=$?
if [[ "$LEYLINE_EXIT" -ne 0 && "$LEYLINE_EXIT" -ne 1 ]]; then
  echo "arch-check: FAIL — leyline graph-check --cycles exited $LEYLINE_EXIT" >&2
  [[ -s "$LEYLINE_JSON_FILE" ]] && cat "$LEYLINE_JSON_FILE" >&2
  exit "$LEYLINE_EXIT"
fi

# Hard Gate 3: Leyline claim freshness, when claims are anchored in the repo or via env.
CLAIMS_GATE="skipped"
CLAIMS_SOURCE="${ARCH_CHECK_LEYLINE_CLAIMS:-}"
if [[ -z "$CLAIMS_SOURCE" && -f "$REPO_ROOT/.leyline-claims.json" ]]; then
  CLAIMS_SOURCE="$REPO_ROOT/.leyline-claims.json"
fi

if [[ -n "$CLAIMS_SOURCE" ]]; then
  "$LEYLINE_RESOLVED" --root "$REPO_ROOT" index --finalize >/dev/null
  if [[ -f "$CLAIMS_SOURCE" ]]; then
    "$LEYLINE_RESOLVED" --root "$REPO_ROOT" claim-check --action verify --claims - <"$CLAIMS_SOURCE" >/dev/null
  else
    "$LEYLINE_RESOLVED" --root "$REPO_ROOT" claim-check --action verify --claims "$CLAIMS_SOURCE" >/dev/null
  fi
  CLAIMS_GATE="verified"
fi

# Aggregate verdicts, enforce strict JSON & cycle-baseline validation, detect Threat 3
# policy_files_touched across committed + uncommitted changes, and surface soft omens.
python3 -B - \
  "$REPO_ROOT" \
  "$WARDS_FILE" \
  "$BASELINE_FILE" \
  "$RESOLVED_BASE" \
  "$SCRY_JSON_FILE" \
  "$LEYLINE_JSON_FILE" \
  "$LEYLINE_EXIT" \
  "$CLAIMS_GATE" \
  "$JSON_MODE" <<'PY'
import json
import pathlib
import subprocess
import sys
import tomllib

repo_root = pathlib.Path(sys.argv[1]).resolve()
wards_file = pathlib.Path(sys.argv[2])
baseline_file = pathlib.Path(sys.argv[3])
resolved_base = sys.argv[4]
scry_json_file = pathlib.Path(sys.argv[5])
leyline_json_file = pathlib.Path(sys.argv[6])
leyline_exit = int(sys.argv[7])
claims_gate = sys.argv[8]
json_mode = sys.argv[9] == "1"


def fail(msg: str) -> None:
    print(f"arch-check: FAIL — {msg}", file=sys.stderr)
    sys.exit(1)


def load_json_dict(path: pathlib.Path, label: str) -> dict:
    raw = path.read_text(encoding="utf-8")
    if not raw.strip():
        fail(f"empty JSON output from {label}")
    try:
        data = json.loads(raw)
    except json.JSONDecodeError as exc:
        fail(f"invalid JSON from {label}: {exc}")
    if not isinstance(data, dict):
        fail(f"expected JSON object from {label}, got {type(data).__name__}")
    return data


def normalize_cycle(entry) -> tuple[str, str]:
    """Return (language, canonical_path) for a leyline cycle entry."""
    if isinstance(entry, dict):
        lang = entry.get("language")
        nodes = entry.get("nodes")
        path = entry.get("path")
        if not isinstance(path, str) or not path.strip():
            if isinstance(nodes, list) and all(isinstance(n, str) for n in nodes):
                path = " -> ".join(nodes)
            else:
                path = json.dumps(entry, sort_keys=True)
        if isinstance(lang, str) and lang.strip():
            norm_lang = lang.strip().lower()
        elif isinstance(nodes, list) and nodes and all(isinstance(n, str) for n in nodes):
            if any(n.endswith(".py") for n in nodes):
                norm_lang = "python"
            elif all(n.endswith(".rs") for n in nodes):
                norm_lang = "rust"
            else:
                norm_lang = "unknown"
        else:
            norm_lang = "unknown"
        return norm_lang, path.strip()
    if isinstance(entry, list) and entry and all(isinstance(n, str) for n in entry):
        path = " -> ".join(entry)
        if any(n.endswith(".py") for n in entry):
            return "python", path
        if all(n.endswith(".rs") for n in entry):
            return "rust", path
        return "unknown", path
    return "unknown", json.dumps(entry, sort_keys=True)


def load_cycle_baseline(path: pathlib.Path) -> set[str]:
    if not path.is_file():
        return set()
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
    except json.JSONDecodeError as exc:
        fail(f"invalid JSON in cycle baseline {path}: {exc}")
    if not isinstance(data, dict):
        fail(f"cycle baseline {path} must be a JSON object")
    if data.get("version") != 1 or isinstance(data.get("version"), bool):
        fail(f"unsupported cycle baseline version in {path}: {data.get('version')!r}")
    if data.get("python_cycles_allowed") != 0 or isinstance(data.get("python_cycles_allowed"), bool):
        fail(f"cycle baseline {path} must enforce python_cycles_allowed=0")
    rust_cycles = data.get("rust_cycles")
    if not isinstance(rust_cycles, list) or not all(isinstance(c, str) and c.strip() for c in rust_cycles):
        fail(f"cycle baseline {path} rust_cycles must be a list of non-empty strings")
    return {c.strip() for c in rust_cycles}


scry_data = load_json_dict(scry_json_file, "scry dom check-diff")
leyline_data = load_json_dict(leyline_json_file, "leyline graph-check --cycles")
baseline_rust_cycles = load_cycle_baseline(baseline_file)

errors = []

# Strict scry validation.
if scry_data.get("ok") is not True:
    errors.append(f"scry dom check-diff ok is not true (got: {scry_data.get('ok')!r})")
hard_gates_raw = scry_data.get("hard_gates")
if hard_gates_raw is not None and not isinstance(hard_gates_raw, dict):
    errors.append(f"scry hard_gates must be an object, got {type(hard_gates_raw).__name__}")
hard_gates = hard_gates_raw if isinstance(hard_gates_raw, dict) else {}
for key in ("crate_cycles", "non_dev_test_support_leaks", "ward_violations"):
    val = hard_gates.get(key) or scry_data.get(key)
    if val:
        errors.append(f"scry {key}: {val}")

# Strict leyline validation.
meta = leyline_data.get("_meta")
if meta is not None:
    if not isinstance(meta, dict):
        errors.append(f"leyline _meta must be an object, got {type(meta).__name__}")
    else:
        quarantined = meta.get("quarantined_symbols")
        if quarantined:
            errors.append(f"leyline _meta.quarantined_symbols is non-empty: {quarantined}")

leyline_errors = leyline_data.get("errors")
if leyline_errors:
    errors.append(f"leyline graph-check reported errors: {leyline_errors}")

for field in ("symlinked_files", "quarantined_files"):
    val = leyline_data.get(field)
    if val is not None:
        if not isinstance(val, list):
            errors.append(
                f"leyline graph-check '{field}' must be a list, got {type(val).__name__}"
            )
        elif len(val) > 0:
            errors.append(f"leyline graph-check reported {field}: {val}")

raw_cycles = leyline_data.get("cycles")
if raw_cycles is None:
    errors.append("leyline graph-check JSON missing required 'cycles' list")
    raw_cycles = []
elif not isinstance(raw_cycles, list):
    errors.append(f"leyline graph-check 'cycles' must be a list, got {type(raw_cycles).__name__}")
    raw_cycles = []

python_or_other_cycles = []
observed_rust_cycles = set()
unbaselined_rust_cycles = []

for entry in raw_cycles:
    lang, path = normalize_cycle(entry)
    if lang == "rust":
        observed_rust_cycles.add(path)
        if path not in baseline_rust_cycles:
            unbaselined_rust_cycles.append(path)
    else:
        python_or_other_cycles.append(f"[{lang}] {path}")

if python_or_other_cycles:
    errors.append(
        f"leyline detected {len(python_or_other_cycles)} non-Rust/Python cycle(s) (0 allowed): "
        f"{python_or_other_cycles}"
    )

if unbaselined_rust_cycles:
    errors.append(
        f"leyline detected {len(unbaselined_rust_cycles)} unbaselined Rust cycle(s): "
        f"{sorted(unbaselined_rust_cycles)}"
    )

leyline_ok = leyline_data.get("ok")
if leyline_exit == 0:
    if leyline_ok is not True:
        errors.append(f"leyline exited 0 but ok is not true (got: {leyline_ok!r})")
    if raw_cycles:
        errors.append("leyline exited 0 with non-empty cycles")
elif leyline_exit == 1:
    status = leyline_data.get("status")
    if status not in (None, "cycles_detected"):
        errors.append(f"leyline exited 1 with unexpected status={status!r}")
    if not raw_cycles:
        errors.append("leyline exited 1 with empty cycles list")
    elif not observed_rust_cycles:
        errors.append("leyline exited 1 without pinned baseline Rust cycles")
    # If every cycle is in baseline_rust_cycles, python_or_other_cycles is empty,
    # unbaselined_rust_cycles is empty, errors is empty, symlinked_files and
    # quarantined_files are empty, and quarantined_symbols is empty, the pinned
    # baseline check passes.
else:
    errors.append(f"leyline exited with unexpected code {leyline_exit}")

if errors:
    for err in errors:
        print(f"arch-check: FAIL — {err}", file=sys.stderr)
    sys.exit(1)

resolved_baseline_cycles = sorted(baseline_rust_cycles - observed_rust_cycles)

# Threat 3: collect all touched files (committed <base>...HEAD, staged, unstaged, untracked).
# Fail closed on git errors; disable path quoting and rename collapsing so `git mv`
# and non-ASCII paths cannot bypass policy_files_touched detection.
def git_lines(*args: str) -> list[str]:
    proc = subprocess.run(
        ["git", "-C", str(repo_root), "-c", "core.quotepath=false", *args],
        text=True,
        capture_output=True,
    )
    if proc.returncode != 0:
        fail(f"git {' '.join(args)} failed (exit {proc.returncode}): {proc.stderr.strip()}")
    return [line.strip() for line in proc.stdout.splitlines() if line.strip()]


touched: set[str] = set()
if resolved_base and resolved_base != "HEAD":
    touched.update(git_lines("diff", "--name-only", "--no-renames", f"{resolved_base}...HEAD"))
touched.update(git_lines("diff", "--name-only", "--no-renames", "--cached"))
touched.update(git_lines("diff", "--name-only", "--no-renames"))
touched.update(git_lines("ls-files", "--others", "--exclude-standard"))

POLICY_PATHS = {
    ".scry-wards.toml",
    ".leyline-cycle-baseline.json",
    "scripts/arch-check.sh",
    "scripts/check_crate_boundaries.py",
    "scripts/check_authority.py",
    "scripts/check_offline.py",
    "scripts/check_jobs.py",
    "scripts/check_stdlib.py",
    "scripts/check_reliquary.py",
    "scripts/check_rites.py",
    "scripts/test_pre_pr_fence.py",
    ".github/workflows/ci.yml",
    "crates/summonr-authority/tests/tier1_authority_oracles.rs",
    "crates/summonr-core/tests/tier1_runtime_oracles.rs",
}
POLICY_PREFIXES = (".github/actions/",)


def add_repo_rel_policy(path: pathlib.Path) -> None:
    try:
        rel = path.resolve().relative_to(repo_root).as_posix()
    except ValueError:
        return
    if rel and not rel.startswith(".."):
        POLICY_PATHS.add(rel)


add_repo_rel_policy(wards_file)
if baseline_file.exists():
    add_repo_rel_policy(baseline_file)

# Validate that wards_file parses cleanly as TOML and include any declared policy_files.
wards_policy = tomllib.loads(wards_file.read_text(encoding="utf-8"))
for pf in wards_policy.get("policy_files", []) or []:
    if isinstance(pf, str) and pf.strip():
        s = pf.strip()
        while s.startswith("./"):
            s = s[2:]
        if s:
            POLICY_PATHS.add(s)

policy_touched: set[str] = set()
for item in touched:
    if item in POLICY_PATHS or any(item.startswith(pfx) for pfx in POLICY_PREFIXES):
        policy_touched.add(item)
for item in scry_data.get("policy_files_touched", []) or []:
    policy_touched.add(item)
policy_files_touched = sorted(policy_touched)

omens = scry_data.get("omens", []) or []
top_omens = omens[:5]

summary = {
    "ok": True,
    "base": resolved_base or scry_data.get("base"),
    "claims_gate": claims_gate,
    "python_cycles": 0,
    "rust_cycles_observed": len(observed_rust_cycles),
    "rust_cycles_baselined": len(baseline_rust_cycles),
    "rust_cycles_resolved": resolved_baseline_cycles,
    "policy_files_touched": policy_files_touched,
    "requires_stage3_owner_review": bool(policy_files_touched),
    "omens_count": len(omens),
    "omens": top_omens,
}

if json_mode:
    print(json.dumps(summary, indent=2, sort_keys=True))
    sys.exit(0)

print(
    f"arch-check: PASS (wards OK, crate cycles=0, python cycles=0, "
    f"rust cycles={len(observed_rust_cycles)}/{len(baseline_rust_cycles)} pinned baseline, "
    f"claims={claims_gate})"
)
if resolved_baseline_cycles:
    print(
        f"arch-check: RATCHET — {len(resolved_baseline_cycles)} baseline Rust cycle(s) resolved; "
        f"remove them from {baseline_file.name}: {resolved_baseline_cycles}"
    )
print(f"arch-check: policy_files_touched={json.dumps(policy_files_touched)}")
if policy_files_touched:
    print(
        "arch-check: NOTICE — policy/oracle files touched; mandatory Stage 3 + owner review required."
    )
if top_omens:
    print(
        f"arch-check: advisory — {len(omens)} co-change omen(s) outside diff (showing top {len(top_omens)}):"
    )
    for omen in top_omens:
        drivers = ", ".join(
            f"{d['touched']}({d['co_commits']})" for d in omen.get("drivers", [])[:2]
        )
        score = omen.get("score", 0)
        file_name = omen.get("file", "")
        print(f"  omen [{score:>2}] {file_name}  <- {drivers}")
PY
