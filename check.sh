#!/usr/bin/env bash
# Compares both crates with zeno-executor: the outcome of the deployment pipeline
# on every module of three corpora, what calls of the first one do on both
# engines, and what both make of sequences of inputs.
#
#   ZENO_EXECUTOR=<checkout at f229340> ZENO_DOCS=<checkout> \
#     ./check.sh [mutants] [generated] [with unknown operands] [worlds]
#
# go-zenon has to stand where the executor's go.mod looks for it. The checkouts
# are only read: the Go files are laid over the executor for the build.
set -euo pipefail

mutants=${1:-300000}
generated=${2:-5000}
unknown=${3:-100000}
worlds=${4:-10000}
here=$(cd "$(dirname "$0")" && pwd)
executor=$(cd "${ZENO_EXECUTOR:?set it to a checkout of zeno-executor}" && pwd)
artifacts=$(cd "${ZENO_DOCS:?set it to a checkout of zeno-docs}" && pwd)/wasm-vm
vectors=$artifacts/execution-conformance-v1.json
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

cd "$here"
cargo build --quiet --release --locked --workspace --examples
examples=$here/target/release/examples

python3 - "$executor/plugins/wasm" "$here/go" > "$work/overlay.json" <<'PY'
import json, sys
plugin, go = sys.argv[1:]
print(json.dumps({"Replace": {
    f"{plugin}/zz_outcomes_test.go": f"{go}/outcomes_test.go",
    f"{plugin}/zz_cases_test.go": f"{go}/cases_test.go",
    f"{plugin}/internal/engine/zz_runs_test.go": f"{go}/runs_test.go",
}}))
PY

"$examples/outcomes" bases "$vectors" "$generated" "$work/bases"
"$examples/outcomes" edges "$unknown" "$work/edges"
"$examples/outcomes" refused-by-wasmi "$work/refused"

go_test() {
  (cd "$executor" && go test -v -count=1 -timeout 60m -overlay "$work/overlay.json" -run "^$1\$" "$2")
}

# The sequences go through a pipe: a million inputs are several gigabytes.
mkfifo "$work/cases"
"$examples/cases" 0 "$worlds" > "$work/cases" &
CASES_FILE=$work/cases go_test TestCases ./plugins/wasm
wait $!

export RUNS_VECTORS=$vectors RUNS_FILE=$work/runs OUTCOMES_BASES=$work/bases
go_test TestRuns ./plugins/wasm/internal/engine
"$examples/runs" "$vectors" "$work/bases" "$work/runs"

run() {
  "$examples/outcomes" run "$1" "$2" "$1.rust"
  OUTCOMES_BASES=$1 OUTCOMES_MUTANTS=$2 OUTCOMES_FILE=$1.go go_test TestOutcomes ./plugins/wasm
}
# The two modules Go deploys and wasmi refuses.
run "$work/refused" 0
"$examples/outcomes" refused "$work/refused.rust" "$work/refused.go"
run "$work/edges" 0
"$examples/outcomes" compare "$work/edges" "$work/edges.rust" "$work/edges.go"
run "$work/bases" "$mutants"
"$examples/outcomes" compare "$work/bases" "$work/bases.rust" "$work/bases.go"
