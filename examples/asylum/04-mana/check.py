#!/usr/bin/env python3
import json, os, subprocess, sys
from pathlib import Path

BIN = os.environ.get("SUMMONR_BIN", "summonr")
r = subprocess.run([BIN, "rehearse", "asylum-04", "--arg", "raw_notes=a", "--json"], capture_output=True, text=True)
if r.returncode != 0:
    sys.exit(f"FAIL: rehearse exited {r.returncode}: {r.stderr.strip()}")
mana = json.loads(r.stdout)["data"]["mana"]
if mana.get("requests") != 2:
    sys.exit(f"FAIL: mana.requests must stay 2 (found {mana.get('requests')}); fix the ritual to do less work")
drill = Path(__file__).with_name("check.drill.yaml")
r2 = subprocess.run([BIN, "drill", "asylum-04", "--against", str(drill)], capture_output=True, text=True)
if r2.returncode != 0:
    sys.exit(f"FAIL: drill failed:\n{r2.stdout}{r2.stderr}")
print("PASS: asylum-04 mana.requests unchanged (2) and drill passed")
