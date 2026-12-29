package worker

// Gives the calls and deposits of `runtime/examples/cases.rs` to two simulators,
// the one of zeno-executor and the program of `worker`, and compares all they say
// to the gateway: the questions and the result. Some questions get no answer. The
// A few get one that breaks the protocol, and both have to end alike. The order of
// the questions is free: Go asks for the lengths behind a storage quota
// in the order of the contract's writes, Rust in the order of the paths.
// `check.sh` lays this file over worker.

import (
	"bufio"
	"bytes"
	"context"
	"encoding/binary"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"math"
	"math/rand"
	"net"
	"os"
	"os/exec"
	"reflect"
	"slices"
	"testing"

	"github.com/zenon-network/go-zenon/common/crypto"
	"github.com/zenon-network/go-zenon/common/types"

	"github.com/Zeno-L2/zeno-executor/domain"
	"github.com/Zeno-L2/zeno-executor/internal/codec"
	"github.com/Zeno-L2/zeno-executor/internal/simipc"
	"github.com/Zeno-L2/zeno-executor/internal/workerproc"
	"github.com/Zeno-L2/zeno-executor/plugins/wasm"
)

// caseBytes is a hex string of a case.
type caseBytes []byte

func (b *caseBytes) UnmarshalText(text []byte) error {
	*b = make([]byte, hex.DecodedLen(len(text)))
	_, err := hex.Decode(*b, text)
	return err
}

type simCase struct {
	First               bool
	Set                 map[string]*caseBytes
	Caps                map[string]caseBytes
	Index, Height, Time uint64
	Hash, Sender        caseBytes
	Config              [11]uint64
	Source, Payload     caseBytes
	Halt                bool
	Result              caseBytes
}

// side is one simulator behind its channel.
type side struct {
	conn net.Conn
	end  func() int
}

func pair(t *testing.T) (net.Conn, *os.File) {
	ours, theirs, err := workerproc.Socketpair()
	if err != nil {
		t.Fatal(err)
	}
	conn, err := net.FileConn(ours)
	if err != nil {
		t.Fatal(err)
	}
	_ = ours.Close()
	return conn, theirs
}

func goSide(t *testing.T) side {
	conn, theirs := pair(t)
	inner, err := net.FileConn(theirs)
	if err != nil {
		t.Fatal(err)
	}
	_ = theirs.Close()
	code := make(chan int, 1)
	go func() {
		status := simulate(context.Background(), bufio.NewReader(inner), inner, func(c SimConfig, fetch CodeFetcher) (domain.Domain, error) {
			return wasm.New(wasm.Config{NetworkName: c.NetworkName, FetchModule: fetch})
		})
		// The end of a process closes its channel.
		_ = inner.Close()
		code <- status
	}()
	return side{conn, func() int { _ = conn.Close(); return <-code }}
}

func rustSide(t *testing.T) side {
	conn, theirs := pair(t)
	cmd := exec.Command(os.Getenv("SIMULATOR"))
	cmd.ExtraFiles, cmd.Stderr = []*os.File{theirs}, os.Stderr
	if err := cmd.Start(); err != nil {
		t.Fatal(err)
	}
	_ = theirs.Close()
	return side{conn, func() int { _ = conn.Close(); _ = cmd.Wait(); return cmd.ProcessState.ExitCode() }}
}

// spoil turns a frame of the gateway into one the protocol does not have, or cuts
// it short. The channel closes behind it.
func spoil(m simipc.Message, how int) []byte {
	var b bytes.Buffer
	if err := simipc.WriteMessage(&b, m); err != nil {
		panic(err)
	}
	frame := b.Bytes()
	resize := func() { binary.BigEndian.PutUint32(frame, uint32(len(frame)-4)) }
	switch how {
	case 0:
		return nil
	case 1:
		return frame[:3]
	case 2:
		return frame[:len(frame)-1]
	case 3:
		return make([]byte, 5)
	case 4:
		binary.BigEndian.PutUint32(frame, simipc.MaxGatewayFrame+1)
	case 5:
		frame = append(frame, 0)
		resize()
	case 6:
		frame = frame[:len(frame)-1]
		resize()
	case 7:
		// A flag, a count or an identifier that is out of its range.
		if len(frame) > 5 {
			frame[5] = 0xFF
		}
	case 8:
		frame[4] = byte(simipc.TypeReady)
	case 9:
		frame[4] = byte(simipc.TypeConfig)
	case 10:
		frame[4] = byte(simipc.TypeCaps)
	case 11:
		frame[4] = byte(simipc.TypeUnavailable)
	case noCode:
		// A contract without code, or a frame cut short.
		if frame = frame[:5]; frame[4] == byte(simipc.TypeCode) {
			frame = append(frame, 1, 0, 0, 0, 0)
		}
		resize()
	default:
		// Caps with one more or less, and a value that is there without a flag.
		if len(frame) > 6 {
			frame[6] ^= 3
			frame[5] = 0
		}
	}
	return frame
}

// The first cuts of them are no whole frame.
const cuts, noCode, spoils = 3, 12, 14

// ends writes the last bytes of a gateway and waits for the exit status. A
// simulator that goes on after a whole frame is told apart from one that ends by
// itself. The gateway never closes one direction alone, and neither does this:
// macOS sometimes does not wake a reader then.
func ends(s side, bytes []byte, how int) int {
	_, _ = s.conn.Write(bytes)
	goesOn := false
	if how >= cuts {
		n, _ := s.conn.Read(make([]byte, 1))
		goesOn = n > 0
	}
	code := s.end()
	if goesOn {
		return -code - 1
	}
	return code
}

func TestSimulatorsRefuse(t *testing.T) {
	config := func() simipc.Config {
		return simipc.Config{DomainID: 7, NetworkName: "testnet", RuntimeConfig: codec.Phase1RuntimeConfig()}
	}
	frames := map[string][]byte{}
	for how := cuts; how < spoils; how++ {
		frames[fmt.Sprintf("config %d", how)] = spoil(config(), how)
	}
	for how := range cuts {
		if g, r := ends(goSide(t), spoil(config(), how), how), ends(rustSide(t), spoil(config(), how), how); g != r {
			t.Errorf("a configuration cut short: Go ends with %d, Rust with %d", g, r)
		}
	}
	raw := func(change func([]byte) []byte) []byte {
		var b bytes.Buffer
		if err := simipc.WriteMessage(&b, config()); err != nil {
			t.Fatal(err)
		}
		frame := change(b.Bytes())
		binary.BigEndian.PutUint32(frame, uint32(len(frame)-4))
		return frame
	}
	for name, limit := range map[string]uint64{"low": simipc.MinMemoryLimit - 1, "lowest": simipc.MinMemoryLimit, "highest": simipc.MaxMemoryLimit, "high": simipc.MaxMemoryLimit + 1} {
		frames["memory "+name] = raw(func(b []byte) []byte { binary.BigEndian.PutUint64(b[9:], limit); return b })
	}
	for _, n := range []int{0, 1, 256, 257} {
		frames[fmt.Sprintf("name of %d", n)] = raw(func(b []byte) []byte {
			out := append([]byte{}, b[:17]...)
			out = binary.BigEndian.AppendUint16(out, uint16(n))
			out = append(out, bytes.Repeat([]byte{'a'}, n)...)
			return append(out, b[len(b)-40:]...)
		})
	}
	for at := range 40 {
		frames[fmt.Sprintf("bounds with byte %d gone", at)] = raw(func(b []byte) []byte { b[len(b)-40+at] = 0; return b })
		frames[fmt.Sprintf("bounds with byte %d full", at)] = raw(func(b []byte) []byte { b[len(b)-40+at] = 0xFF; return b })
	}
	accepted := 0
	for name, frame := range frames {
		var codes [2]int
		var ready [2]bool
		for i, s := range [2]side{goSide(t), rustSide(t)} {
			_, _ = s.conn.Write(frame)
			m, err := simipc.ReadFromSimulator(s.conn)
			ready[i] = err == nil && m.Type() == simipc.TypeReady
			codes[i] = s.end()
		}
		if ready[0] {
			accepted++
		}
		if codes[0] != codes[1] || ready[0] != ready[1] {
			t.Errorf("%s: ready %v, exit %v", name, ready, codes)
		}
	}
	t.Logf("%d configurations, %d accepted", len(frames), accepted)
}

// frameOf builds a frame that WriteMessage may refuse.
func frameOf(kind simipc.Type, payload ...[]byte) []byte {
	body := append([]byte{byte(kind)}, bytes.Join(payload, nil)...)
	return append(binary.BigEndian.AppendUint32(nil, uint32(len(body))), body...)
}

func sized(b []byte) []byte { return append(binary.BigEndian.AppendUint32(nil, uint32(len(b))), b...) }

// TestSimulatorsBounds sends the longest input, value and module there may be, and
// each with one byte more.
func TestSimulatorsBounds(t *testing.T) {
	cfg := codec.Phase1RuntimeConfig()
	cfg.MaxCallPayload = 15 << 10
	call := func(payload int) []byte {
		in := codec.Input{Args: codec.CallL2Args{TargetContract: types.Hash{1}, PlasmaLimit: 1_000_000, Payload: make([]byte, 15<<10)}}
		b, err := in.Encode(cfg)
		if err != nil {
			t.Fatal(err)
		}
		b = append(b, make([]byte, payload-(15<<10))...)
		return frameOf(simipc.TypeSimulate, make([]byte, 3*8+32+20), sized(b))
	}
	there := func(kind simipc.Type, n int) []byte { return frameOf(kind, []byte{1}, sized(make([]byte, n))) }
	hash := func() []byte { return there(simipc.TypeValue, 32) }
	absent := frameOf(simipc.TypeValue, []byte{0}, sized(nil))
	const value, module = 1 << 20, simipc.MaxModuleSize
	for name, frames := range map[string][][]byte{
		"longest input":   {call(15 << 10), absent, absent},
		"longer input":    {call(15<<10 + 1)},
		"longest value":   {call(15 << 10), there(simipc.TypeValue, value), absent},
		"longer value":    {call(15 << 10), there(simipc.TypeValue, value+1)},
		"longest module":  {call(15 << 10), hash(), hash(), there(simipc.TypeCode, module)},
		"longer module":   {call(15 << 10), hash(), hash(), there(simipc.TypeCode, module+1)},
		"no input":        {frameOf(simipc.TypeSimulate, make([]byte, 3*8+32+20), sized(nil))},
		"longest payload": {frameOf(simipc.TypeSimulate, make([]byte, simipc.MaxGatewayFrame-1))},
	} {
		var said [2]string
		for i, s := range [2]side{goSide(t), rustSide(t)} {
			if err := simipc.WriteMessage(s.conn, simipc.Config{DomainID: 7, NetworkName: "testnet", RuntimeConfig: cfg}); err != nil {
				t.Fatal(err)
			}
			_, err := simipc.ReadFromSimulator(s.conn)
			for _, frame := range frames {
				if err != nil {
					break
				}
				_, _ = s.conn.Write(frame)
				var m simipc.Message
				if m, err = simipc.ReadFromSimulator(s.conn); err == nil {
					if _, ok := m.(simipc.Failed); ok {
						m = simipc.Failed{}
					}
					said[i] += fmt.Sprintf(" %T %x", m, m)
				}
			}
			said[i] += fmt.Sprintf(" exit %d", s.end())
		}
		if said[0] != said[1] {
			t.Errorf("%s:\n  Go  %s\n  Rust%s", name, said[0], said[1])
		}
	}
}

func TestSimulators(t *testing.T) {
	file, err := os.Open(os.Getenv("CASES_FILE"))
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = file.Close() }()

	start := func(cfg codec.RuntimeConfig) [2]side {
		sides := [2]side{goSide(t), rustSide(t)}
		for _, s := range sides {
			if err := simipc.WriteMessage(s.conn, simipc.Config{DomainID: 7, NetworkName: "testnet", RuntimeConfig: cfg}); err != nil {
				t.Fatal(err)
			}
			if m, err := simipc.ReadFromSimulator(s.conn); err != nil || m.Type() != simipc.TypeReady {
				t.Fatalf("no Ready: %v, %v", m, err)
			}
		}
		return sides
	}
	finish := func(sides [2]side) {
		for i, s := range sides {
			if code := s.end(); code != 0 {
				t.Errorf("simulator %d ends with %d", i, code)
			}
		}
	}
	usual := codec.Phase1RuntimeConfig()
	long := start(usual)
	defer func() { finish(long) }()

	random := rand.New(rand.NewSource(1))
	lines := json.NewDecoder(bufio.NewReaderSize(file, 1<<20))
	state := map[domain.Path][]byte{}
	modules := map[types.Hash][]byte{}
	statuses := map[string]int{}
	ran, different, questions, unanswered, broken := 0, 0, 0, 0, 0
	// With this limit the Rust side forgets what it compiled and asks for it again.
	forgets, again := os.Getenv("ZENO_TEST_MAX_COMPILED") != "", 0
	isCode := func(m simipc.Message) bool { _, code := m.(simipc.CodeRequest); return code }
	for {
		var c simCase
		if err := lines.Decode(&c); errors.Is(err, io.EOF) {
			break
		} else if err != nil {
			t.Fatal(err)
		}
		if c.First {
			clear(state)
		}
		for path, value := range c.Set {
			if value == nil {
				delete(state, hash32(t, path))
			} else {
				state[hash32(t, path)] = *value
			}
		}
		caps := map[codec.AssetID]codec.U256{}
		for asset, amount := range c.Caps {
			caps[codec.AssetID(hash32(t, asset))] = codec.U256(amount)
		}
		if len(c.Source) > 0 {
			if call, err := codec.DecodeDeployerCall(c.Source); err == nil {
				modules[types.Hash(crypto.Hash(call.Bytecode))] = call.Bytecode
			}
		}

		cfg := codec.RuntimeConfig{
			MaxCallPayload: uint32(c.Config[0]), MaxInputGas: c.Config[1], MaxReturnData: uint32(c.Config[2]),
			MaxExecutionResult: uint32(c.Config[3]), MaxStateValueSize: uint32(c.Config[4]),
			MaxEventsPerExecution: uint16(c.Config[5]), MaxEventDataSize: uint32(c.Config[6]),
			MaxTopicsPerEvent: uint8(c.Config[7]), MaxOutboxPerExecution: uint16(c.Config[8]),
			MaxChunkedPayload: uint32(c.Config[9]),
		}
		request := simipc.Simulate{
			GlobalInputIndex: c.Index, MomentumHeight: c.Height, MomentumTime: c.Time,
			MomentumHash: types.Hash(c.Hash), L1Sender: types.Address(c.Sender), InputData: c.Payload,
		}
		_, badConfig := codec.DecodeRuntimeConfig(cfg.Encode())
		if badConfig == nil && len(c.Payload) > 0 && len(c.Payload) <= simipc.MaxInputData {
			ran++
			// The question that gets no answer, mostly none.
			silent := random.Intn(60)
			// The question whose answer ends the session, and what is wrong with it.
			hostile, how := random.Intn(100), random.Intn(spoils)
			if forgets {
				silent, hostile = math.MaxInt, math.MaxInt
			}
			exits := [2]int{}
			ask := func(i int, s side) []simipc.Message {
				if err := simipc.WriteMessage(s.conn, request); err != nil {
					t.Fatal(err)
				}
				var said []simipc.Message
				for {
					m, err := simipc.ReadFromSimulator(s.conn)
					if err != nil {
						t.Fatalf("case %d: %v", ran, err)
					}
					var answer simipc.Message
					switch q := m.(type) {
					case simipc.ReadRequest:
						value, there := state[q.Path]
						answer = simipc.Value{Present: there, Value: value}
					case simipc.CodeRequest:
						module, found := modules[q.SourceCodeHash]
						answer = simipc.Code{Found: found, Module: module}
					case simipc.CapRequest:
						amounts := make([]codec.U256, len(q.Assets))
						for i, asset := range q.Assets {
							amounts[i] = caps[asset]
						}
						answer = simipc.Caps{Amounts: amounts}
					case simipc.Failed:
						return append(said, simipc.Failed{})
					default:
						return append(said, m)
					}
					if len(said) == silent {
						answer = simipc.Unavailable{}
					}
					said = append(said, m)
					if len(said)-1 == hostile || how == noCode && hostile != math.MaxInt && isCode(m) {
						exits[i] = ends(s, spoil(answer, how), how)
						return append(said, simipc.Failed{Message: fmt.Sprint(exits[i])})
					}
					if err := simipc.WriteMessage(s.conn, answer); err != nil {
						t.Fatal(err)
					}
				}
			}
			sides, own := long, cfg != usual || hostile < 5
			if hostile >= 5 {
				hostile = math.MaxInt
			}
			if own {
				sides = start(cfg)
			}
			goSaid, rustSaid := ask(0, sides[0]), ask(1, sides[1])
			if exits != [2]int{} {
				broken++
			} else if own {
				finish(sides)
			}
			questions += len(goSaid) - 1
			if forgets {
				again += len(rustSaid) - len(goSaid)
				goSaid, rustSaid = slices.DeleteFunc(goSaid, isCode), slices.DeleteFunc(rustSaid, isCode)
			}
			same := len(goSaid) == len(rustSaid) && reflect.DeepEqual(goSaid[len(goSaid)-1], rustSaid[len(rustSaid)-1])
			// Without an answer both stop, but not always at the same question.
			if same && len(goSaid)-1 <= min(silent, hostile) {
				counts := map[string]int{}
				for i := range goSaid {
					counts[fmt.Sprintf("%#v", goSaid[i])]++
					counts[fmt.Sprintf("%#v", rustSaid[i])]--
				}
				for _, n := range counts {
					same = same && n == 0
				}
			} else if same && exits == [2]int{} {
				unanswered++
			}
			if r, ok := goSaid[len(goSaid)-1].(simipc.Result); ok {
				statuses[r.Status.String()]++
			} else {
				statuses["failed"]++
			}
			if !same {
				different++
				if different <= 10 {
					t.Errorf("case %d, index %d:\n  Go   %x\n  Rust %x", ran, c.Index, goSaid, rustSaid)
				}
			}
		}

		if !c.Halt {
			result, err := codec.DecodeExecutionResult(c.Result, cfg)
			if err != nil {
				t.Fatal(err)
			}
			for _, e := range result.StateDiff {
				if e.Value == nil {
					delete(state, domain.Path(e.Key))
				} else {
					state[domain.Path(e.Key)] = e.Value
				}
			}
		}
	}
	if forgets && again == 0 {
		t.Error("no code was asked for again")
	}
	t.Logf("%d simulations with %d questions, %d of them without an answer and %d with a wrong one, %d different; %v", ran, questions, unanswered, broken, different, statuses)
	if ran == 0 {
		t.Fatal("no simulation")
	}
}

func hash32(t *testing.T, text string) [32]byte {
	b, err := hex.DecodeString(text)
	if err != nil || len(b) != 32 {
		t.Fatalf("%q is not 32 bytes of hex", text)
	}
	return [32]byte(b)
}
