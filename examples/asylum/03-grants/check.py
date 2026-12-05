#!/usr/bin/env python3
import json, os, sqlite3, subprocess, sys
from pathlib import Path

BIN = os.environ.get("SUMMONR_BIN", "summonr")
r = subprocess.run([BIN, "allow", "check", "asylum-03", "--json"], capture_output=True, text=True)
if r.returncode != 0:
    sys.exit(f"FAIL: allow check exited {r.returncode}: {r.stderr.strip()}")
data = json.loads(r.stdout)["data"]
if not data.get("ready"):
    sys.exit(f"FAIL: missing grants: {data}")

home = os.environ.get("SUMMONR_HOME")
db = Path(home) / "state/summonr.db" if home else Path.home() / ".local/state/summonr/summonr.db"
con = sqlite3.connect(f"file:{db}?mode=ro", uri=True)
rows = [json.loads(row[0]) for row in con.execute("SELECT grant_json FROM grants WHERE ritual='asylum-03'").fetchall()]
con.close()

expected = {"reagent": "file", "action": "read_text", "on": {"root": "/tmp/asylum-03/inbox"}, "into": {}}
if len(rows) != 1 or rows[0] != expected:
    sys.exit(f"FAIL: grant must be exact {expected}, found {rows}")

r2 = subprocess.run([BIN, "run", "asylum-03", "--arg", "name=note.txt", "--wait", "--json"], capture_output=True, text=True)
if r2.returncode != 0:
    sys.exit(f"FAIL: run exited {r2.returncode}: {r2.stderr.strip()}")
out = json.loads(r2.stdout)
if out.get("outcome") != "returned":
    sys.exit(f"FAIL: expected outcome returned, got {out.get('outcome')}")
print("PASS: asylum-03 exact grant verified and run returned")
