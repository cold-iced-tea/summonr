#!/usr/bin/env python3
import json, os, subprocess, sys
from pathlib import Path

BIN = os.environ.get("SUMMONR_BIN", "summonr")
r = subprocess.run([BIN, "rehearse", "asylum-07", "--json"], capture_output=True, text=True)
if r.returncode != 0:
    sys.exit(f"FAIL: rehearse exited {r.returncode}: {r.stderr.strip()}")
mana = json.loads(r.stdout)["data"]["mana"]
if mana.get("requests") != 2:
    sys.exit(f"FAIL: mana.requests must stay 2 (found {mana.get('requests')})")
brief = Path("/tmp/asylum-07/out/brief.md")
if not brief.exists():
    sys.exit("FAIL: /tmp/asylum-07/out/brief.md does not exist (permit the held petition)")
p = subprocess.run([BIN, "petition", "--json"], capture_output=True, text=True)
if json.loads(p.stdout)["data"]:
    sys.exit("FAIL: pending petition still awaits decision")
v = subprocess.run([BIN, "verify", "--json"], capture_output=True, text=True)
if v.returncode != 0:
    sys.exit(f"FAIL: summonr verify exited {v.returncode}")
print("PASS: asylum-07 boss defeated (mana.requests=2, brief.md applied, chain verified)")
