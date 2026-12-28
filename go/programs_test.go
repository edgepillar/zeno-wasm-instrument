package engine

// Runs the programs of `runtime/examples/programs.rs` on wazero and compares how
// each ends with what wasmi made of it: the kind of outcome, the value or the
// abort code, the gas, the keys paid for and the data returned, which is the
// whole memory for most of them. `check.sh` lays this file over
// plugins/wasm/internal/engine.

import (
	"bufio"
	"encoding/binary"
	"encoding/hex"
	"errors"
	"fmt"
	"io"
	"os"
	"runtime"
	"strconv"
	"sync"
	"testing"

	"github.com/zenon-network/go-zenon/common/crypto"
	"github.com/zenon-network/go-zenon/common/types"

	"github.com/Zeno-L2/zeno-executor/domain"
	"github.com/Zeno-L2/zeno-executor/plugins/wasm/internal/module"
)

type programRecord []byte

func (r *programRecord) bytes(n int) []byte {
	b := (*r)[:n]
	*r = (*r)[n:]
	return b
}
func (r *programRecord) u32() uint32   { return binary.BigEndian.Uint32(r.bytes(4)) }
func (r *programRecord) u64() uint64   { return binary.BigEndian.Uint64(r.bytes(8)) }
func (r *programRecord) sized() []byte { return r.bytes(int(r.u32())) }

// runProgram returns the kind of outcome and what differs, if anything does.
func runProgram(e *Engine, r programRecord) (OutcomeKind, string, error) {
	number, wasm, frame := r.u64(), r.sized(), r.sized()
	state := runState{}
	for range r.u32() {
		path := domain.Path(r.bytes(32))
		state[path] = r.sized()
	}
	budget := r.u64()
	describe := func(kind OutcomeKind, value int64, gas uint64, paid map[domain.Path]struct{}, data int, hash []byte) string {
		return fmt.Sprintf("kind %d, value %d, gas %d, %d keys, %d bytes %x", kind, value, gas, len(paid), data, hash)
	}
	kind, value, gas := OutcomeKind(r.bytes(1)[0]), int64(r.u64()), r.u64()
	paid := map[domain.Path]struct{}{}
	for range r.u32() {
		paid[domain.Path(r.bytes(32))] = struct{}{}
	}
	want := describe(kind, value, gas, paid, int(r.u32()), r.bytes(32))

	if err := module.Validate(wasm, runLimits); err != nil {
		return 0, "", fmt.Errorf("program %d: %w", number, err)
	}
	instrumented, err := module.Instrument(wasm, module.Limits{MaxMemoryPages: maxMemoryPages})
	if err != nil {
		return 0, "", fmt.Errorf("program %d: %w", number, err)
	}
	hc := HostContext{State: state, MaxReturnData: 4096}
	got, err := e.Run(hc, types.Hash(crypto.Hash(instrumented)), instrumented, frame, budget)
	if err != nil {
		return 0, "", fmt.Errorf("program %d: %w", number, err)
	}
	value, data := int64(got.AbortCode), got.RevertData
	if got.Kind == Returned {
		value, data = min(got.Ret, 0), got.ResultBlob
	}
	found := describe(got.Kind, value, got.GasUsed, got.Witnessed, len(data), crypto.Hash(data))
	same := found == want
	for path := range got.Witnessed {
		_, ok := paid[path]
		same = same && ok
	}
	if !same {
		return got.Kind, fmt.Sprintf("program %d, budget %d:\n  wazero %s\n  wasmi  %s\n  frame  %x\n  module %s", number, budget, found, want, frame, hex.EncodeToString(wasm)), nil
	}
	return got.Kind, "", nil
}

func TestPrograms(t *testing.T) {
	file, err := os.Open(os.Getenv("PROGRAMS_FILE"))
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = file.Close() }()

	records := make(chan programRecord, 256)
	var (
		mu        sync.Mutex
		wg        sync.WaitGroup
		kinds     [AbortTooLarge + 1]int
		different int
	)
	for range runtime.GOMAXPROCS(0) {
		wg.Add(1)
		go func() {
			defer wg.Done()
			e, err := New()
			if err != nil {
				t.Error(err)
			}
			defer func() { _ = e.Close() }()
			e.maxCacheEntries = 1
			for r := range records {
				kind, difference, err := runProgram(e, r)
				mu.Lock()
				kinds[kind]++
				if err != nil || difference != "" {
					different++
					if different <= 20 {
						t.Errorf("%s%v", difference, err)
					}
				}
				mu.Unlock()
			}
		}()
	}
	in := bufio.NewReaderSize(file, 1<<20)
	for {
		var head [4]byte
		if _, err := io.ReadFull(in, head[:]); errors.Is(err, io.EOF) {
			break
		} else if err != nil {
			t.Fatal(err)
		}
		r := make(programRecord, binary.BigEndian.Uint32(head[:]))
		if _, err := io.ReadFull(in, r); err != nil {
			t.Fatal(err)
		}
		records <- r
	}
	close(records)
	wg.Wait()
	total := 0
	for _, n := range kinds {
		total += n
	}
	if want, err := strconv.Atoi(os.Getenv("PROGRAMS_COUNT")); total == 0 || err == nil && total != want {
		t.Errorf("%d programs, want %d", total, want)
	}
	t.Logf("%d returned, %d aborted, %d out of gas, %d trapped, %d aborted with too much; %d different",
		kinds[Returned], kinds[Aborted], kinds[OutOfGas], kinds[Trapped], kinds[AbortTooLarge], different)
}
