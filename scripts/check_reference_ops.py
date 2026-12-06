#!/usr/bin/env python3
"""Verify that every built-in operation and effect in `summonr satchel --json`
matches the documented operation tables in `book/src/language/data.md` and
`book/src/reagents/*.md`.

Usage: python3 -B scripts/check_reference_ops.py [path/to/summonr]
"""
import json
import os
import re
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
BIN = Path(sys.argv[1]) if len(sys.argv) > 1 else ROOT / "target" / "debug" / "summonr"

DOC_MAP = {
    "data": ROOT / "book/src/language/data.md",
    "file": ROOT / "book/src/reagents/file.md",
    "http": ROOT / "book/src/reagents/http.md",
    "lot": ROOT / "book/src/reagents/lot.md",
    "git": ROOT / "book/src/reagents/git.md",
    "gh": ROOT / "book/src/reagents/gh.md",
    "mail": ROOT / "book/src/reagents/mail.md",
    "cmd": ROOT / "book/src/reagents/cmd.md",
    "sight": ROOT / "book/src/reagents/sight.md",
    "trial": ROOT / "book/src/reagents/trial.md",
    "colab": ROOT / "book/src/reagents/colab.md",
}

ROW_RE = re.compile(r"^\|\s*`([a-z0-9_]+\.[a-z0-9_]+)`\s*\|\s*([^|]+?)\s*\|", re.M)


def live_ops():
    with tempfile.TemporaryDirectory(prefix="summonr-opcheck-") as home:
        env = os.environ.copy()
        env["SUMMONR_HOME"] = home
        try:
            r = subprocess.run(
                [str(BIN), "satchel", "--json"],
                env=env,
                capture_output=True,
                text=True,
                check=True,
            )
            data = json.loads(r.stdout)["data"]
            out = {}
            for item in data:
                reag = item["reagent"]
                name = item.get("name") or item.get("tool")
                out[f"{reag}.{name}"] = item["effect"]
            return out
        finally:
            subprocess.run([str(BIN), "core", "stop"], env=env, capture_output=True)


def doc_ops():
    out = {}
    for reag, path in DOC_MAP.items():
        text = path.read_text(encoding="utf-8")
        for m in ROW_RE.finditer(text):
            op, eff = m.group(1), m.group(2).strip()
            if not op.startswith(f"{reag}."):
                raise AssertionError(f"{path}: unexpected operation `{op}` for reagent `{reag}`")
            if op in out:
                raise AssertionError(f"{path}: duplicate operation `{op}`")
            out[op] = eff
    return out


def main():
    code = live_ops()
    docs = doc_ops()
    missing = sorted(set(code) - set(docs))
    extra = sorted(set(docs) - set(code))
    mismatched = sorted(
        (op, code[op], docs[op]) for op in set(code) & set(docs) if code[op] != docs[op]
    )
    if missing or extra or mismatched:
        if missing:
            print("Missing from docs:", missing, file=sys.stderr)
        if extra:
            print("Extra in docs (not in code):", extra, file=sys.stderr)
        if mismatched:
            print("Effect mismatch (op, code, doc):", mismatched, file=sys.stderr)
        sys.exit(1)
    print(f"PASS: all {len(code)} built-in operations across {len(DOC_MAP)} reagents match code and effects")


if __name__ == "__main__":
    main()
