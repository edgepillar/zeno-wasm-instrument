#!/usr/bin/env bash
# Compares this crate with zeno-executor: the outcome of the deployment pipeline
# on every module of two corpora, and what calls of the first one do on both
# engines.
#
#   ZENO_EXECUTOR=<checkout at f229340> ZENO_DOCS=<checkout> \
#     ./check.sh [mutants] [generated] [with unknown operands]
#
# go-zenon has to stand where the executor's go.mod looks for it. The checkouts
# are only read: the two Go files are laid over the executor for the build.
set -euo pipefail

mutants=${1:-300000}
generated=${2:-5000}
unknown=${3:-100000}
here=$(cd "$(dirname "$0")" && pwd)
executor=$(cd "${ZENO_EXECUTOR:?set it to a checkout of zeno-executor}" && pwd)
artifacts=$(cd "${ZENO_DOCS:?set it to a checkout of zeno-docs}" && pwd)/wasm-vm
vectors=$artifacts/execution-conformance-v1.json
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

cd "$here"
cargo build --quiet --release --locked --examples
examples=$here/target/release/examples

python3 - "$executor/plugins/wasm" "$here/go" > "$work/overlay.json" <<'PY'
import json, sys
plugin, go = sys.argv[1:]
print(json.dumps({"Replace": {
    f"{plugin}/zz_outcomes_test.go": f"{go}/outcomes_test.go",
    f"{plugin}/internal/engine/zz_runs_test.go": f"{go}/runs_test.go",
}}))
PY

"$examples/outcomes" bases "$vectors" "$generated" "$work/bases"
"$examples/outcomes" edges "$unknown" "$work/edges"
"$examples/outcomes" refused-by-wasmi "$work/refused"

go_test() {
  (cd "$executor" && go test -count=1 -timeout 60m -overlay "$work/overlay.json" -run "^$1\$" "$2")
}

export RUNS_VECTORS=$vectors RUNS_FILE=$work/runs OUTCOMES_BASES=$work/bases
go_test TestRuns ./plugins/wasm/internal/engine
"$examples/runs" "$artifacts" "$work/bases" "$work/runs"

compare() {
  "$examples/outcomes" run "$1" "$2" "$1.rust"
  OUTCOMES_BASES=$1 OUTCOMES_MUTANTS=$2 OUTCOMES_FILE=$1.go go_test TestOutcomes ./plugins/wasm
  "$examples/outcomes" compare "$1" "$1.rust" "$1.go"
}
compare "$work/edges" 0

# The two modules Go deploys and wasmi refuses. The day one of them agrees, the
# README is out of date.
if known=$(compare "$work/refused" 0) || ! grep -q "; 2 different$" <<< "$known"; then
  echo "expected two known differences:"
  echo "$known"
  exit 1
fi
echo "2 modules refused by wasmi alone, as expected"

compare "$work/bases" "$mutants"
