package wasm

// Gives the inputs of `runtime/examples/cases.rs` to the plugin and compares
// what comes out: the receipt, the result with both state roots, the keys in the
// witness and their forms, or a halt. `check.sh` lays this file over
// plugins/wasm.

import (
	"bufio"
	"encoding/hex"
	"encoding/json"
	"errors"
	"io"
	"os"
	"reflect"
	"testing"

	"github.com/zenon-network/go-zenon/common/crypto"
	"github.com/zenon-network/go-zenon/common/types"

	"github.com/Zeno-L2/zeno-executor/domain"
	"github.com/Zeno-L2/zeno-executor/internal/codec"
	"github.com/Zeno-L2/zeno-executor/internal/state"
)

// hexBytes is a hex string of a case.
type hexBytes []byte

func (b *hexBytes) UnmarshalText(text []byte) error {
	*b = make([]byte, hex.DecodedLen(len(text)))
	_, err := hex.Decode(*b, text)
	return err
}

type runtimeCase struct {
	First                      bool
	Set                        map[string]*hexBytes
	Caps                       map[string]hexBytes
	Index, Batch, Height, Time uint64
	Hash, Sender               hexBytes
	Config                     [11]uint64
	Source, Payload            hexBytes
	Halt                       bool
	Receipt, Result            hexBytes
	Witness                    map[string]int
}

func TestCases(t *testing.T) {
	file, err := os.Open(os.Getenv("CASES_FILE"))
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = file.Close() }()
	p, err := New(Config{NetworkName: "testnet", CodeStorePath: t.TempDir()})
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = p.Close() }()

	lines := json.NewDecoder(bufio.NewReaderSize(file, 1<<20))
	var store *state.Store
	leaves := map[string]string{} // as refDerive's witnessForms wants them
	inputs, different := 0, 0
	for ; ; inputs++ {
		var c runtimeCase
		if err := lines.Decode(&c); errors.Is(err, io.EOF) {
			break
		} else if err != nil {
			t.Fatal(err)
		}
		if c.First {
			store = state.OpenEmpty()
			clear(leaves)
		}
		change := func(diff []domain.StateDiffEntry) types.Hash {
			for _, e := range diff {
				if e.Value == nil {
					delete(leaves, hex.EncodeToString(e.Path[:]))
				} else {
					leaves[hex.EncodeToString(e.Path[:])] = hex.EncodeToString(e.Value)
				}
			}
			root, err := store.Apply(diff)
			if err != nil {
				t.Fatal(err)
			}
			return root
		}
		var set []domain.StateDiffEntry
		for path, value := range c.Set {
			e := domain.StateDiffEntry{Path: domain.Path(unhex32(t, path))}
			if value != nil {
				e.Value = *value
			}
			set = append(set, e)
		}
		before := change(set)

		caps := capTable{}
		for asset, amount := range c.Caps {
			caps[codec.AssetID(unhex32(t, asset))] = codec.U256(amount)
		}
		cfg := codec.RuntimeConfig{
			MaxCallPayload: uint32(c.Config[0]), MaxInputGas: c.Config[1], MaxReturnData: uint32(c.Config[2]),
			MaxExecutionResult: uint32(c.Config[3]), MaxStateValueSize: uint32(c.Config[4]),
			MaxEventsPerExecution: uint16(c.Config[5]), MaxEventDataSize: uint32(c.Config[6]),
			MaxTopicsPerEvent: uint8(c.Config[7]), MaxOutboxPerExecution: uint16(c.Config[8]),
			MaxChunkedPayload: uint32(c.Config[9]),
		}
		ctx := domain.InputContext{
			GlobalInputIndex: c.Index, MomentumHeight: c.Height, MomentumTime: c.Time,
			MomentumHash: types.Hash(c.Hash), L1Sender: types.Address(c.Sender),
			RuntimeConfig: cfg, SourceData: c.Source, Caps: caps,
		}
		accessor := store.Accessor()
		effects, canonical, err := func() (domain.Effects, []byte, error) {
			in, err := p.DecodeInput(ctx, c.Payload)
			if err != nil {
				return domain.Effects{}, nil, err
			}
			canonical, err := codec.CanonicalInput(c.Payload, cfg)
			if err != nil {
				return domain.Effects{}, nil, err
			}
			effects, err := p.Apply(accessor, in)
			if err != nil {
				return domain.Effects{}, nil, err
			}
			// The driver encodes the result under the same bounds, and a result it
			// cannot encode halts the batch.
			_, err = codec.ExecutionResult{
				Version: codec.ExecutionResultVersion, GlobalInputIndex: c.Index,
				StateDiff: toCodecStateDiff(effects.StateDiff), Events: effects.Events, Outbox: effects.OutboxMessages,
				ReturnData: effects.ReturnData, ClaimedDeposit: effects.ClaimedDeposit,
			}.Encode(cfg)
			return effects, canonical, err
		}()

		fail := func(format string, args ...any) {
			different++
			if different <= 20 {
				t.Errorf("input %d (index %d, payload kind %d): "+format, append([]any{inputs, c.Index, c.Payload[:min(1, len(c.Payload))]}, args...)...)
			}
		}
		if err != nil || c.Halt {
			if (err != nil) != c.Halt {
				fail("halts: Go %v, Rust %v", err, c.Halt)
				if err == nil {
					change(effects.StateDiff)
				}
			}
			continue
		}
		keys := map[string]string{}
		for path := range leaves {
			keys[path] = "" // witnessForms asks only whether the key is present
		}
		after := change(effects.StateDiff)
		ref := refDeriveUnder(t, cfg, effects, accessor, c.Index, c.Batch, before, after, types.Hash(crypto.Hash(canonical)))
		witness := map[string]int{}
		for i, form := range witnessForms(ref.WitnessKeys, accessor, keys) {
			witness[hex.EncodeToString(ref.WitnessKeys[i][:])] = form
		}
		if got, want := hex.EncodeToString(ref.ReceiptBlob), hex.EncodeToString(c.Receipt); got != want {
			fail("receipt\n  Go   %s %s\n  Rust %s", effects.Status, got, want)
		} else if got, want := hex.EncodeToString(ref.ExecutionResultBlob), hex.EncodeToString(c.Result); got != want {
			fail("result\n  Go   %s\n  Rust %s", got, want)
		} else if !reflect.DeepEqual(witness, c.Witness) {
			fail("%s: witness\n  Go   %v\n  Rust %v", effects.Status, witness, c.Witness)
		}
	}
	t.Logf("%d inputs, %d different", inputs, different)
	if inputs == 0 {
		t.Fatal("no input")
	}
}

func unhex32(t *testing.T, text string) [32]byte {
	b, err := hex.DecodeString(text)
	if err != nil || len(b) != 32 {
		t.Fatalf("%q is not 32 bytes of hex", text)
	}
	return [32]byte(b)
}
