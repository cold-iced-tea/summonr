#!/usr/bin/env python3
import os, re, subprocess, sys

BIN = os.environ.get("SUMMONR_BIN", "summonr")
if len(sys.argv) != 3:
    sys.exit("usage: check.py RECEIPT_JSON TAMPERED_JSON")
orig, tampered = sys.argv[1], sys.argv[2]
id_r = subprocess.run([BIN, "identity"], capture_output=True, text=True)
m = re.search(r'(ed25519:[A-Za-z0-9_-]+)', id_r.stdout)
if not m:
    sys.exit("FAIL: could not read core public key from summonr identity")
pub = m.group(1)
r1 = subprocess.run([BIN, "verify", orig, "--key", pub], capture_output=True, text=True)
if r1.returncode != 0:
    sys.exit(f"FAIL: original export did not verify (exit {r1.returncode}): {r1.stderr}")
r2 = subprocess.run([BIN, "verify", tampered, "--key", pub], capture_output=True, text=True)
if r2.returncode != 15:
    sys.exit(f"FAIL: tampered copy exited {r2.returncode}, expected 15")
print("PASS: original verified (exit 0) and tampered copy rejected (exit 15)")
