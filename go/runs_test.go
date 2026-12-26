package engine

// Runs calls on wazero and writes what the engine reports, one JSON object a
// line: every `call` vector, then every module of the bases file on a frame made
// from its number. `examples/runs.rs` runs the same calls on wasmi. `check.sh`
// lays this file over plugins/wasm/internal/engine.

import (
	"bytes"
	"context"
	"encoding/binary"
	"encoding/hex"
	"encoding/json"
	"os"
	"strconv"
	"testing"

	"github.com/zenon-network/go-zenon/common/crypto"
	"github.com/zenon-network/go-zenon/common/types"

	"github.com/Zeno-L2/zeno-executor/domain"
	"github.com/Zeno-L2/zeno-executor/plugins/wasm/internal/module"
)

type runState map[domain.Path][]byte

func (s runState) Read(path domain.Path) ([]byte, bool, error) {
	value, present := s[path]
	return value, present, nil
}

func (s runState) Len(path domain.Path) (int, bool, error) {
	value, present := s[path]
	return len(value), present, nil
}

// runLimits are plugins/wasm.moduleLimits, which this package cannot import.
var runLimits = module.Limits{
	MaxCodeSize: 256 << 10, MaxMemoryPages: maxMemoryPages, MaxLocalsPerFunction: 8192,
	MaxTotalLocals: 1 << 20, MaxTableEntries: 10000, MaxTotalParams: 1 << 16, MaxGlobals: 1024,
	MaxDataSegments: 1024, MaxFunctions: 8192, MaxTotalElementEntries: 16384, MaxTypeCount: 1024,
	MaxTypeParams: 1000, MaxExportNameLength: 256, MaxExports: 512, MaxBrTableTargets: 1 << 16,
}

func TestRuns(t *testing.T) {
	raw, err := os.ReadFile(os.Getenv("RUNS_VECTORS"))
	if err != nil {
		t.Fatal(err)
	}
	var file struct {
		Vectors []struct {
			ID     string
			Shape  string
			Module string            `json:"module_wasm_hex"`
			Frame  string            `json:"input_frame_hex"`
			State  map[string]string `json:"pre_state"`
			Input  struct {
				Target string `json:"target_contract"`
				Plasma uint64 `json:"plasma_limit"`
			}
		}
	}
	if err := json.Unmarshal(raw, &file); err != nil {
		t.Fatal(err)
	}
	bases, err := os.ReadFile(os.Getenv("OUTCOMES_BASES"))
	if err != nil {
		t.Fatal(err)
	}
	decode := func(text string) []byte {
		b, err := hex.DecodeString(text)
		if err != nil {
			t.Fatal(err)
		}
		return b
	}
	e, err := New()
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = e.Close() }()

	kinds := map[OutcomeKind]string{Returned: "returned", Aborted: "aborted", OutOfGas: "out of gas", Trapped: "trapped", AbortTooLarge: "abort too large"}
	var out bytes.Buffer
	lines := json.NewEncoder(&out)
	run := func(id any, wasm, frame, contract []byte, state runState, plasma uint64) {
		instrumented, err := module.Instrument(wasm, module.Limits{MaxMemoryPages: maxMemoryPages})
		if err != nil {
			return // refused at deployment, so there is no call
		}
		shape, err := module.ShapeOf(instrumented)
		if err != nil {
			t.Fatalf("%v: %v", id, err)
		}
		load := module.LoadCost(shape)
		if plasma < load || Compile(context.Background(), instrumented) != nil {
			return // the engine never sees this call
		}
		hc := HostContext{State: state, ContractID: types.Hash(contract), MaxReturnData: 4096}
		got, err := e.Run(hc, types.Hash(crypto.Hash(instrumented)), instrumented, frame, plasma-load)
		if err != nil {
			t.Fatalf("%v: %v", id, err)
		}
		if err := lines.Encode(map[string]any{
			"id": id, "budget": plasma - load, "kind": kinds[got.Kind], "ret": got.Ret,
			"abort_code": got.AbortCode, "gas_used": got.GasUsed, "keys": len(got.Witnessed),
			"result": hex.EncodeToString(got.ResultBlob), "revert": hex.EncodeToString(got.RevertData),
		}); err != nil {
			t.Fatal(err)
		}
	}

	for _, v := range file.Vectors {
		if v.Shape != "call" {
			continue
		}
		state := runState{}
		for path, value := range v.State {
			state[domain.Path(decode(path))] = decode(value)
		}
		run(v.ID, decode(v.Module), decode(v.Frame), decode(v.Input.Target), state, v.Input.Plasma)
	}
	for number := 0; len(bases) > 0; number++ {
		n := int(binary.BigEndian.Uint32(bases))
		if module.Validate(bases[4:4+n], runLimits) == nil {
			frame := crypto.Hash([]byte(strconv.Itoa(number)))
			run(number, bases[4:4+n], frame, make([]byte, 32), runState{}, 2_000_000)
		}
		bases = bases[4+n:]
	}
	if err := os.WriteFile(os.Getenv("RUNS_FILE"), out.Bytes(), 0o600); err != nil {
		t.Fatal(err)
	}
}
