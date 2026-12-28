#!/usr/bin/env bash
# Runs programs on wasmi and on zeno-executor's engine and compares how each ends,
# with its whole memory.
#
#   ZENO_EXECUTOR=<checkout at f229340> ./programs.sh <first program> <how many>
#   ZENO_EXECUTOR=<checkout at f229340> ./programs.sh operators|accesses|growth|choices
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
executor=$(cd "${ZENO_EXECUTOR:?set it to a checkout of zeno-executor}" && pwd)
engine=$executor/plugins/wasm/internal/engine
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

cd "$here"
cargo build --quiet --release --locked -p zeno-wasm-runtime --example programs
python3 - "$engine" "$here/go" > "$work/overlay.json" <<'PY'
import json, sys
engine, go = sys.argv[1:]
print(json.dumps({"Replace": {
    f"{engine}/zz_{name}_test.go": f"{go}/{name}_test.go" for name in ("runs", "programs")
}}))
PY
mkfifo "$work/pipe"
"$here/target/release/examples/programs" "$@" > "$work/pipe" &
(cd "$executor" && PROGRAMS_FILE=$work/pipe PROGRAMS_COUNT=${2:-} go test -v -count=1 -timeout 170m \
  -overlay "$work/overlay.json" -run '^TestPrograms$' ./plugins/wasm/internal/engine)
wait $!
