#!/usr/bin/env python3
import json, os, subprocess, sys
from pathlib import Path

BIN = os.environ.get("SUMMONR_BIN", "summonr")
keep = Path("/tmp/asylum-05/out/keep.txt")
drop = Path("/tmp/asylum-05/out/drop.txt")
if not keep.exists():
    sys.exit("FAIL: /tmp/asylum-05/out/keep.txt does not exist (permit its petition)")
if drop.exists():
    sys.exit("FAIL: /tmp/asylum-05/out/drop.txt exists (it should have been denied)")
r = subprocess.run([BIN, "petition", "--json"], capture_output=True, text=True)
pending = json.loads(r.stdout)["data"]
if pending:
    sys.exit(f"FAIL: {len(pending)} petition(s) still pending; decide both")
print("PASS: keep.txt exists, drop.txt absent, 0 pending petitions")
