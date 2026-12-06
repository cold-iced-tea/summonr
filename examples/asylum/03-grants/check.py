#!/usr/bin/env python3
import json, os, subprocess, sys

BIN = os.environ.get("SUMMONR_BIN", "summonr")
r = subprocess.run([BIN, "allow", "check", "asylum-03", "--json"], capture_output=True, text=True)
if r.returncode != 0:
    sys.exit(f"FAIL: allow check exited {r.returncode}: {r.stderr.strip()}")
data = json.loads(r.stdout)["data"]
if not data.get("ready"):
    sys.exit(f"FAIL: missing grants: {data}")

listing = subprocess.run([BIN, "allow", "list", "asylum-03", "--json"], capture_output=True, text=True)
if listing.returncode != 0:
    sys.exit(f"FAIL: allow list exited {listing.returncode}: {listing.stderr.strip()}")
grants = json.loads(listing.stdout)["data"]["grants"]

expected = {"reagent": "file", "action": "read_text", "on": {"root": "/tmp/asylum-03/inbox"}, "into": {}}
if len(grants) != 1 or grants[0]["suspended"] or any(grants[0][key] != value for key, value in expected.items()):
    sys.exit(f"FAIL: grant must be active and exact {expected}, found {grants}")

r2 = subprocess.run([BIN, "run", "asylum-03", "--arg", "name=note.txt", "--wait", "--json"], capture_output=True, text=True)
if r2.returncode != 0:
    sys.exit(f"FAIL: run exited {r2.returncode}: {r2.stderr.strip()}")
out = json.loads(r2.stdout)
if out.get("outcome") != "returned":
    sys.exit(f"FAIL: expected outcome returned, got {out.get('outcome')}")
print("PASS: asylum-03 exact grant verified and run returned")
