package gateway

// Runs the gateway's own tests of a simulator with the one of this repository in
// the place of worker-wasm: the gateway starts the process, answers it from an
// indexed domain and compares each preview with the batch of the same input.
// `check.sh` lays this file over internal/gateway.

import (
	"os"
	"testing"
)

func rustSimulator(t *testing.T) {
	simBinaries(t)
	if simBinWasm = os.Getenv("SIMULATOR"); simBinWasm == "" {
		t.Fatal("set SIMULATOR to the program")
	}
}

func TestRustSimulatorEqualsBatch(t *testing.T) {
	rustSimulator(t)
	TestSimulateEqualsBatch(t)
}

func TestRustSimulatorRunsUnderCurrentConfig(t *testing.T) {
	rustSimulator(t)
	TestSimulateWasmWorkerRunsUnderCurrentConfig(t)
}
