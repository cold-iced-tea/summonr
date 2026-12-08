#!/usr/bin/env bash
# Run the ritual offline against a stand-in vastai (mock/vastai) in a
# throwaway Summonr home. Checks that a rental is charged to the pool and
# destroyed, that a machine that never starts is still destroyed, and that a
# dry pool refuses the rental before anything is rented.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
home="$(mktemp -d)"; log="$here/mock/calls.log"
trap 'SUMMONR_HOME="$home" summonr core stop >/dev/null 2>&1 || true; rm -rf "$home" "$log" "$here/mock/status"' EXIT
export SUMMONR_HOME="$home" PATH="$here/mock:$PATH"
mkdir -p "$home/config"
sed "s#/absolute/path/to/examples/12-rented-gpu#$here#" "$here/config.yaml" > "$home/config/config.yaml"
summonr inscribe "$here/rented-gpu.yaml" --json >/dev/null
for grant in "read vast-offers" "read vast-wait" "write vast-rent" "write vast-destroy"; do
  set -- $grant
  summonr allow rented-gpu --from cmd --select "$1" --on "command=$2" --json >/dev/null
done
field() { python3 -c "import json,sys; d=json.load(sys.stdin)['data'] or {}; print(d.get('$1'))"; }
expect() { [[ "$1" == "$2" ]] || { echo "FAIL: $3: got $1, want $2" >&2; exit 1; }; }

: > "$log"
expect "$(summonr run rented-gpu --wait --json | field outcome)" returned "a rental"
grep -q "^destroy instance 4242" "$log" || { echo "FAIL: the rental was not destroyed" >&2; exit 1; }

: > "$log"; echo exited > "$here/mock/status"
expect "$(summonr run rented-gpu --wait --json | field outcome)" failed "a machine that never starts"
grep -q "^destroy instance 4242" "$log" || { echo "FAIL: a failed start was not destroyed" >&2; exit 1; }
rm "$here/mock/status"

# $2 spent of $2.50: the next $1.00 rental does not fit.
summonr core stop >/dev/null
sed -i 's/cost: "\$20"/cost: "$2.50"/' "$home/config/config.yaml"
: > "$log"
expect "$(summonr run rented-gpu --wait --json | field outcome)" exhausted "a dry pool"
! grep -q "^create instance" "$log" || { echo "FAIL: rented past the pool" >&2; exit 1; }
echo "PASS: charged and destroyed; destroyed after a failed start; refused when the pool is dry"
