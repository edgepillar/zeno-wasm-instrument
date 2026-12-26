package batch

// Gives the runs of `runtime/examples/cases.rs batches` to the driver over the
// WASM plugin and compares each batch it closes: the commitment, the receipts and
// the bundle, or a halt. It also compares which altered bundles the two decoders
// accept. `check.sh` lays this file over internal/batch.

import (
	"bufio"
	"bytes"
	"encoding/hex"
	"encoding/json"
	"errors"
	"io"
	"os"
	"slices"
	"testing"

	"github.com/zenon-network/go-zenon/common/crypto"
	"github.com/zenon-network/go-zenon/common/types"

	"github.com/Zeno-L2/zeno-executor/domain"
	"github.com/Zeno-L2/zeno-executor/internal/codec"
	"github.com/Zeno-L2/zeno-executor/internal/ledger"
	"github.com/Zeno-L2/zeno-executor/internal/state"
	"github.com/Zeno-L2/zeno-executor/plugins/wasm"
)

// runBytes is a hex string of a run.
type runBytes []byte

func (b *runBytes) UnmarshalText(text []byte) error {
	*b = make([]byte, hex.DecodedLen(len(text)))
	_, err := hex.Decode(*b, text)
	return err
}

type batchRun struct {
	First  bool
	Set    map[string]*runBytes
	Check  uint64
	Batch  uint64
	Inputs []struct {
		Caps                map[string]runBytes
		Ordinal             uint32
		Plasma              uint64
		Fee, Chain          runBytes
		Index, Height, Time uint64
		Hash, Sender        runBytes
		Config              [11]uint64
		Source, Payload     runBytes
	}
	Batches []struct {
		Commitment, Receipts, Bundle runBytes
		Relayed                      [][2]runBytes
	}
	Halt    bool
	Mutants []struct {
		Bytes         runBytes
		Wide, Bounded bool
	}
}

type runCaps map[codec.AssetID]codec.U256

func (c runCaps) MaxBatchWithdrawals(assets []codec.AssetID) ([]codec.U256, error) {
	out := make([]codec.U256, len(assets))
	for i, a := range assets {
		out[i] = c[a]
	}
	return out, nil
}

// runStore keeps what the driver stores.
type runStore map[types.Hash][]byte

func (s runStore) Put(hash types.Hash, bundle []byte) error {
	s[hash] = bundle
	return nil
}

func (s runStore) Get(hash types.Hash) ([]byte, error) { return s[hash], nil }

type runReceipts map[types.Hash][]byte

func (s runReceipts) Put(hash, _ types.Hash, sidecar []byte) error {
	s[hash] = sidecar
	return nil
}

type runInputs []ledger.Input

func (s *runInputs) Next() (ledger.Input, bool, error) {
	if len(*s) == 0 {
		return ledger.Input{}, false, nil
	}
	in := (*s)[0]
	*s = (*s)[1:]
	return in, true, nil
}

func TestBatches(t *testing.T) {
	file, err := os.Open(os.Getenv("BATCHES_FILE"))
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = file.Close() }()
	p, err := wasm.New(wasm.Config{NetworkName: "testnet", CodeStorePath: t.TempDir()})
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = p.Close() }()

	lines := json.NewDecoder(bufio.NewReaderSize(file, 1<<20))
	var store *state.Store
	runs, inputs, batches, halts, mutants, different := 0, 0, 0, 0, 0, 0
	for ; ; runs++ {
		var run batchRun
		if err := lines.Decode(&run); errors.Is(err, io.EOF) {
			break
		} else if err != nil {
			t.Fatal(err)
		}
		fail := func(format string, args ...any) {
			different++
			if different <= 20 {
				t.Errorf("run %d: "+format, append([]any{runs}, args...)...)
			}
		}

		if run.First {
			store = state.OpenEmpty()
		}
		var set []domain.StateDiffEntry
		for path, value := range run.Set {
			e := domain.StateDiffEntry{Path: domain.Path(runHash(t, path))}
			if value != nil {
				e.Value = *value
			}
			set = append(set, e)
		}
		if _, err := store.Apply(set); err != nil {
			t.Fatal(err)
		}

		source := make(runInputs, 0, len(run.Inputs))
		var caps runCaps
		var chain types.Hash
		for i, in := range run.Inputs {
			if in.Caps != nil {
				caps = runCaps{}
				for asset, amount := range in.Caps {
					caps[codec.AssetID(runHash(t, asset))] = codec.U256(amount)
				}
			}
			cfg := runConfig(in.Config)
			if canonical, err := codec.CanonicalInput(in.Payload, cfg); err != nil {
				chain = types.Hash{}
			} else {
				chain = codec.NextInputChainValue(chain, codec.InputRecord{
					InputEncoding: canonical, GlobalInputIndex: in.Index, MomentumInputOrdinal: in.Ordinal,
					MomentumHeight: in.Height, MomentumTime: in.Time, MomentumHash: types.Hash(in.Hash),
					L1Sender: types.Address(in.Sender), UsedPlasma: in.Plasma, Fee: codec.U256(in.Fee),
					RuntimeConfigHash: types.Hash(crypto.Hash(cfg.Encode())),
				})
			}
			if chain != types.Hash(in.Chain) {
				fail("input %d: chain\n  Go   %x\n  Rust %x", i, chain, in.Chain)
			}
			source = append(source, ledger.Input{
				Ctx: domain.InputContext{
					GlobalInputIndex: in.Index, MomentumHeight: in.Height, MomentumTime: in.Time,
					MomentumHash: types.Hash(in.Hash), L1Sender: types.Address(in.Sender),
					RuntimeConfig: cfg, SourceData: in.Source, Caps: caps,
				},
				Payload: in.Payload,
				Fee:     codec.U256(in.Fee),
			})
		}
		inputs += len(source)

		receipts := runReceipts{}
		driver, err := New(Config{
			DomainID: 7, ExecutorID: types.Address(bytes.Repeat([]byte{3}, 20)), Domain: p, Store: store,
			Inputs: &source, Bundles: runStore{}, Receipts: receipts, FirstBatchID: run.Batch,
		})
		if err != nil {
			t.Fatal(err)
		}
		driver.maxCheckBytes = run.Check
		for i := 0; ; i++ {
			batch, ok, err := driver.NextBatch()
			if err != nil {
				halts++
				if !run.Halt || i != len(run.Batches) {
					fail("Go halts after %d batches: %v; Rust closes %d and halts: %v", i, err, len(run.Batches), run.Halt)
				}
				break
			}
			if !ok {
				if run.Halt || i != len(run.Batches) {
					fail("Go closes %d batches; Rust closes %d and halts: %v", i, len(run.Batches), run.Halt)
				}
				break
			}
			batches++
			if i >= len(run.Batches) {
				fail("Go closes batch %d, Rust does not", i)
				break
			}
			commitment, err := batch.Commitment.Encode()
			if err != nil {
				t.Fatal(err)
			}
			want := run.Batches[i]
			switch {
			case !bytes.Equal(commitment, want.Commitment):
				fail("batch %d: commitment\n  Go   %x\n  Rust %x", i, commitment, want.Commitment)
			case !bytes.Equal(batch.Bundle, want.Bundle):
				fail("batch %d: the bundles differ", i)
			case !bytes.Equal(receipts[batch.Commitment.DAHash], want.Receipts):
				fail("batch %d: the receipts differ", i)
			}
			messages, err := Withdrawals(batch.Bundle, batch.Commitment.OutboxRoot)
			if err != nil {
				t.Fatal(err)
			}
			relayed := make([][2]runBytes, len(messages))
			for i, m := range messages {
				relayed[i] = [2]runBytes{m.Message, m.Proof}
			}
			if !slices.EqualFunc(relayed, want.Relayed, func(a, b [2]runBytes) bool {
				return bytes.Equal(a[0], b[0]) && bytes.Equal(a[1], b[1])
			}) {
				fail("batch %d: the messages for L1 or their proofs differ", i)
			}
		}

		for i, m := range run.Mutants {
			mutants++
			_, wide := codec.DecodeBundle(m.Bytes, codec.WidestRuntimeConfig())
			cfg := codec.Phase1RuntimeConfig()
			_, bounded := codec.DecodeBundleBounded(m.Bytes, cfg, 141+cfg.MaxCallPayload, cfg.MaxExecutionResult)
			if (wide == nil) != m.Wide || (bounded == nil) != m.Bounded {
				fail("altered bundle %d: Go %v, %v; Rust accepts: %v, %v", i, wide, bounded, m.Wide, m.Bounded)
			}
		}
	}
	t.Logf("%d inputs in %d batches, %d halts, %d altered bundles, %d different", inputs, batches, halts, mutants, different)
	if inputs == 0 {
		t.Fatal("no input")
	}
}

func runConfig(c [11]uint64) codec.RuntimeConfig {
	return codec.RuntimeConfig{
		MaxCallPayload: uint32(c[0]), MaxInputGas: c[1], MaxReturnData: uint32(c[2]),
		MaxExecutionResult: uint32(c[3]), MaxStateValueSize: uint32(c[4]),
		MaxEventsPerExecution: uint16(c[5]), MaxEventDataSize: uint32(c[6]),
		MaxTopicsPerEvent: uint8(c[7]), MaxOutboxPerExecution: uint16(c[8]),
		MaxChunkedPayload: uint32(c[9]), StorageFees: uint8(c[10]),
	}
}

func runHash(t *testing.T, text string) [32]byte {
	b, err := hex.DecodeString(text)
	if err != nil || len(b) != 32 {
		t.Fatalf("%q is not 32 bytes of hex", text)
	}
	return [32]byte(b)
}
