#!/usr/bin/env bash
# Run the CI checks and release-only tests from any working directory.
set -euo pipefail

cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.."

# Keep these commands in sync with the CI workflow.
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --locked
python3 -B scripts/check_offline.py
python3 -B scripts/check_jobs.py
python3 -B scripts/check_stdlib.py
python3 -B scripts/check_reliquary.py
python3 -B scripts/check_rites.py
PYTHONPATH=sdk/python python3 -B -m unittest discover -s sdk/python/tests

python3 -B -m unittest \
    examples/11-update-watch/test_helpers.py \
    examples/11-update-watch/test_scenarios.py
