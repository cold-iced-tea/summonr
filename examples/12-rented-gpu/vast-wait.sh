#!/usr/bin/env bash
# Wait until a Vast.ai instance is running; print its record as JSON.
# Exits non-zero after ~18 minutes, before the command's 20-minute timeout.
set -euo pipefail
id="$1"
for _ in $(seq 1 108); do
  out="$(vastai show instance "$id" --raw)"
  status="$(printf '%s' "$out" | python3 -c 'import json,sys; print(json.load(sys.stdin).get("actual_status") or "")')"
  if [[ "$status" == running ]]; then printf '%s\n' "$out"; exit 0; fi
  if [[ "$status" == exited || "$status" == offline ]]; then echo "instance $id is $status" >&2; exit 1; fi
  sleep 10
done
echo "instance $id did not start in time" >&2
exit 1
