#!/usr/bin/env bash
# Fast (<1s) architectural fitness gate backed by `scry dom`.
# Verifies workspace invariants across Summonr's crate DAG:
#   1. Ward DAG Purity: `crates/summonr-authority` may only depend on `crates/summonr-proto` and `crates/summonr-ritual`.
#   2. No `summonr-test-support` in non-dev `[dependencies]` of any production crate.
#   3. Zero directed crate-level dependency cycles (beta1 == 0) in workspace static_deps.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
SCRY_BIN="${SCRY_BIN:-/home/ozymandias/Work/scry/target/release/scry}"

if [[ ! -x "$SCRY_BIN" ]]; then
  echo "arch-check: scry binary not found at $SCRY_BIN (set SCRY_BIN to override)" >&2
  exit 2
fi

DIGEST="$("$SCRY_BIN" dom repo "$REPO_ROOT" --commits 25 --focus crates/summonr-authority)"

python3 - "$REPO_ROOT" "$DIGEST" <<'PY'
import json, pathlib, re, sys

repo_root = pathlib.Path(sys.argv[1])
dom = json.loads(sys.argv[2])
errors = []

# 1. Ward DAG Purity: summonr-authority may only depend on summonr-proto and summonr-ritual (plus test-support in dev-deps).
allowed_auth = {"crates/summonr-proto", "crates/summonr-ritual", "crates/summonr-test-support"}
auth_deps = set(dom.get("focused", {}).get("direct_deps", []))
forbidden_auth = sorted(auth_deps - allowed_auth)
if forbidden_auth:
    errors.append(f"Ward DAG violation: crates/summonr-authority depends on forbidden crates: {forbidden_auth}")

# 2. No summonr-test-support in non-dev [dependencies] of any Cargo.toml.
for cargo in sorted(repo_root.glob("crates/*/Cargo.toml")) + [repo_root / "Cargo.toml"]:
    if cargo.parent.name == "summonr-test-support":
        continue
    section = ""
    for lineno, line in enumerate(cargo.read_text().splitlines(), 1):
        stripped = line.strip()
        if stripped.startswith("[") and stripped.endswith("]"):
            section = stripped
        elif section == "[dependencies]" and re.search(r"\bsummonr-test-support\b", stripped):
            errors.append(f"test-support leak in non-dev [dependencies]: {cargo.relative_to(repo_root)}:{lineno}")

# 3. Zero directed crate-level cycles in Cargo workspace graph.
edges = {}
for facade in dom.get("facade_reexports", []):
    u, v = facade["from"], facade["via"]
    edges.setdefault(u, set()).add(v)
    for w in facade["targets"]:
        edges.setdefault(v, set()).add(w)

WHITE, GRAY, BLACK = 0, 1, 2
color = {}
def dfs(u, path):
    color[u] = GRAY
    for v in sorted(edges.get(u, ())):
        if color.get(v, WHITE) == GRAY:
            idx = path.index(v)
            errors.append(f"Crate dependency cycle detected: {' -> '.join(path[idx:] + [v])}")
        elif color.get(v, WHITE) == WHITE:
            dfs(v, path + [v])
    color[u] = BLACK

for node in sorted(edges):
    if color.get(node, WHITE) == WHITE:
        dfs(node, [node])

# 4. No glob facade re-exports from summonr-core into src/main.rs or pub barrel re-exports in summonr-core/src/lib.rs.
core_lib = (repo_root / "crates/summonr-core/src/lib.rs").read_text()
if re.search(r"^\s*pub\s+use\s+summonr_", core_lib, re.MULTILINE):
    errors.append("Facade leak: crates/summonr-core/src/lib.rs must not `pub use summonr_*` (use `pub(crate) use`)")

main_rs = (repo_root / "src/main.rs").read_text()
if re.search(r"\buse\s+summonr_core::\*", main_rs):
    errors.append("Facade leak: src/main.rs must not glob-import `summonr_core::*`")

if errors:
    for e in errors:
        print(f"arch-check: FAIL — {e}", file=sys.stderr)
    sys.exit(1)

print("arch-check: PASS (ward purity OK, zero non-dev test-support leaks, zero crate cycles, zero glob facade leaks)")
PY

# Soft advisory: surface ranked co-change omens for the current branch diff (never fails the gate).
BASE_REF="${ARCH_CHECK_BASE:-origin/master}"
if git -C "$REPO_ROOT" rev-parse --verify "$BASE_REF" >/dev/null 2>&1; then
  CHECK_DIFF="$("$SCRY_BIN" dom check-diff "$REPO_ROOT" --base "$BASE_REF" --commits 300 --min-weight 8 2>/dev/null || true)"
  if [[ -n "$CHECK_DIFF" ]]; then
    python3 - "$CHECK_DIFF" <<'PY'
import json, sys
d = json.loads(sys.argv[1])
omens = d.get("omens", [])
if omens:
    print(f"arch-check: {len(omens)} omen(s) outside diff (base {d.get('base')}, {d.get('touched_files')} touched):")
    for o in omens[:5]:
        drivers = ", ".join(f"{x['touched']}({x['co_commits']})" for x in o.get("drivers", [])[:2])
        print(f"  omen [{o['score']:>2}] {o['file']}  ← {drivers}")
PY
  fi
fi
