#!/usr/bin/env bash
# Compares both crates with zeno-executor: the outcome of the deployment pipeline
# on every module of three corpora, what calls of the first one do on both
# engines, how programs end on both, what both make of sequences of inputs, the batches of such sequences,
# the state tree with its proofs, which encodings both accept, what both simulators
# say to the gateway, and the batches the worker applies for a domain worker.
#
#   ZENO_EXECUTOR=<checkout at f229340> ZENO_DOCS=<checkout> \
#     ./check.sh [mutants] [generated] [with unknown operands] [worlds] \
#     [worlds in batches] [worlds for the simulators] \
#     [worlds for the worker] [programs]
#
# go-zenon has to stand where the executor's go.mod looks for it. The checkouts
# are only read: the Go files are laid over the executor for the build.
set -euo pipefail

mutants=${1:-300000}
generated=${2:-5000}
unknown=${3:-100000}
worlds=${4:-10000}
batches=${5:-1000}
simulated=${6:-3000}
sessions=${7:-500}
programs=${8:-100000}
here=$(cd "$(dirname "$0")" && pwd)
executor=$(cd "${ZENO_EXECUTOR:?set it to a checkout of zeno-executor}" && pwd)
artifacts=$(cd "${ZENO_DOCS:?set it to a checkout of zeno-docs}" && pwd)/wasm-vm
vectors=$artifacts/execution-conformance-v1.json
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

cd "$here"
cargo build --quiet --release --locked --workspace --bins --examples
examples=$here/target/release/examples

python3 - "$executor" "$here/go" > "$work/overlay.json" <<'PY'
import json, sys
executor, go = sys.argv[1:]
plugin, batch = f"{executor}/plugins/wasm", f"{executor}/internal/batch"
print(json.dumps({"Replace": {
    f"{plugin}/zz_outcomes_test.go": f"{go}/outcomes_test.go",
    f"{plugin}/zz_cases_test.go": f"{go}/cases_test.go",
    f"{plugin}/internal/engine/zz_runs_test.go": f"{go}/runs_test.go",
    **{f"{batch}/zz_{name}_test.go": f"{go}/{name}_test.go" for name in ("batches", "encodings", "sessions", "trees")},
    f"{executor}/worker/zz_simulator_test.go": f"{go}/simulator_test.go",
    f"{executor}/internal/gateway/zz_simulator_test.go": f"{go}/simulator_gateway_test.go",
}}))
PY

"$examples/outcomes" bases "$vectors" "$generated" "$work/bases"
"$examples/outcomes" edges "$unknown" "$work/edges"
"$examples/outcomes" refused-by-wasmi "$work/refused"

go_test() {
  (cd "$executor" && go test -v -count=1 -timeout 60m -overlay "$work/overlay.json" -run "^$1\$" "$2")
}

# The sequences go through a pipe: a million inputs are several gigabytes.
mkfifo "$work/pipe"
"$examples/cases" 0 "$worlds" > "$work/pipe" &
CASES_FILE=$work/pipe go_test TestCases ./plugins/wasm
wait $!
for kind in batches admitted; do
  "$examples/cases" "$kind" 0 "$batches" > "$work/pipe" &
  BATCHES_FILE=$work/pipe go_test TestBatches ./internal/batch
  wait $!
done
"$examples/trees" 0 20000 > "$work/pipe" &
TREES_FILE=$work/pipe go_test TestTrees ./internal/batch
wait $!
"$examples/encodings" 0 200000 > "$work/pipe" &
ENCODINGS_FILE=$work/pipe go_test TestEncodings ./internal/batch
wait $!

export SIMULATOR=$here/target/release/zeno-wasm-worker
"$examples/cases" 0 "$simulated" > "$work/pipe" &
CASES_FILE=$work/pipe go_test 'TestSimulators.*' ./worker
wait $!
# Again with limits so low that the simulator starts its runtime anew all the time.
"$examples/cases" 0 $((simulated / 5 + 1)) > "$work/pipe" &
ZENO_TEST_MAX_COMPILED=0 CASES_FILE=$work/pipe go_test 'TestSimulators.*' ./worker
wait $!
go_test 'TestRustSimulator.*' ./internal/gateway
export WORKER=$SIMULATOR
"$examples/cases" admitted 0 "$sessions" > "$work/pipe" &
BATCHES_FILE=$work/pipe go_test 'TestSessions.*' ./internal/batch
wait $!
# The worker writes its log anew as well then.
"$examples/cases" admitted 0 $((sessions / 5 + 1)) > "$work/pipe" &
ZENO_TEST_MAX_COMPILED=0 ZENO_TEST_COMPACT_ABOVE=0 BATCHES_FILE=$work/pipe go_test TestSessions ./internal/batch
wait $!

export RUNS_VECTORS=$vectors RUNS_FILE=$work/runs OUTCOMES_BASES=$work/bases
go_test TestRuns ./plugins/wasm/internal/engine
"$examples/runs" "$vectors" "$work/bases" "$work/runs"
for set in operators accesses growth choices; do "$here/programs.sh" "$set"; done
"$here/programs.sh" 0 "$programs"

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
