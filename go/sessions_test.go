package batch

// Drives the worker of `worker` as a domain worker would and compares the batches
// it applies with those of the driver: the commitment, the bundle and the receipts,
// put together from its frames. The inputs are the runs of `cases.rs admitted`, with
// a momentum of their own that has the withdrawal caps in its state. On the way
// batches are cut twice, given up, taken back and accepted late, the worker is
// killed, and L1 is read wrongly. `check.sh` lays this file over internal/batch.

import (
	"bufio"
	"bytes"
	"encoding/binary"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"maps"
	"math/big"
	"math/rand"
	"net"
	"os"
	"os/exec"
	"path/filepath"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/zenon-network/go-zenon/chain/nom"
	"github.com/zenon-network/go-zenon/common/crypto"
	"github.com/zenon-network/go-zenon/common/trie"
	"github.com/zenon-network/go-zenon/common/types"
	"github.com/zenon-network/go-zenon/vm/embedded/definition"

	"github.com/Zeno-L2/zeno-executor/domain"
	"github.com/Zeno-L2/zeno-executor/internal/codec"
	"github.com/Zeno-L2/zeno-executor/internal/ledger"
	"github.com/Zeno-L2/zeno-executor/internal/state"
	"github.com/Zeno-L2/zeno-executor/internal/workerproc"
	"github.com/Zeno-L2/zeno-executor/plugins/wasm"
)

const (
	frameOpen          = 0x01
	frameBegin         = 0x02
	frameInput         = 0x03
	frameL1Read        = 0x04
	frameL1Unavailable = 0x05
	frameEnd           = 0x06
	frameAccept        = 0x07
	frameRead          = 0x08
	frameProve         = 0x09

	frameHello       = 0x81
	frameL1Request   = 0x82
	frameResult      = 0x83
	frameWitness     = 0x84
	frameInputEnd    = 0x85
	frameBatchResult = 0x86
	frameAccepted    = 0x87
	frameValue       = 0x88
	frameProofs      = 0x89
	frameFailed      = 0x8A
	frameProgress    = 0x8B

	unknownRoot = 1
	sessionID   = 7
)

func u16(n int) []byte      { return binary.BigEndian.AppendUint16(nil, uint16(n)) }
func u32(n int) []byte      { return binary.BigEndian.AppendUint32(nil, uint32(n)) }
func u64(n uint64) []byte   { return binary.BigEndian.AppendUint64(nil, n) }
func field(b []byte) []byte { return append(u32(len(b)), b...) }

// fields takes a payload apart. It panics on one that is too short.
type fields []byte

func (f *fields) take(n int) []byte {
	out := (*f)[:n]
	*f = (*f)[n:]
	return out
}
func (f *fields) hash() types.Hash { return types.Hash(f.take(32)) }
func (f *fields) u32() int         { return int(binary.BigEndian.Uint32(f.take(4))) }
func (f *fields) u64() uint64      { return binary.BigEndian.Uint64(f.take(8)) }
func (f *fields) field() []byte    { return f.take(f.u32()) }

// stf is the worker's process.
type stf struct {
	t      *testing.T
	conn   net.Conn
	cmd    *exec.Cmd
	anchor types.Hash
	// How many frames it was sent, and how many times it said that it goes on.
	sent, progress int
}

func startWorker(t *testing.T) *stf {
	ours, theirs, err := workerproc.Socketpair()
	if err != nil {
		t.Fatal(err)
	}
	conn, err := net.FileConn(ours)
	if err != nil {
		t.Fatal(err)
	}
	_ = ours.Close()
	cmd := exec.Command(os.Getenv("WORKER"))
	cmd.ExtraFiles = []*os.File{theirs}
	if err := cmd.Start(); err != nil {
		t.Fatal(err)
	}
	_ = theirs.Close()
	return &stf{t: t, conn: conn, cmd: cmd}
}

func rootOf(t *testing.T, s *state.Store) types.Hash {
	root, err := s.Root()
	if err != nil {
		t.Fatal(err)
	}
	return root
}

func openWorker(t *testing.T, dir string) *stf {
	w := startWorker(t)
	w.send(frameOpen, u32(sessionID), field([]byte("testnet")), field([]byte(dir)))
	hello := fields(w.expect(frameHello))
	if revision := string(hello.field()); revision == "" {
		t.Fatal("Hello without a revision")
	}
	if genesis := hello.hash(); genesis != rootOf(t, state.OpenEmpty()) {
		t.Fatalf("genesis root %s", genesis)
	}
	w.anchor = hello.hash()
	return w
}

func (w *stf) send(kind byte, parts ...[]byte) {
	body := append([]byte{kind}, bytes.Join(parts, nil)...)
	frame := append(u32(len(body)), body...)
	// Now and then a frame comes in two pieces, the first of them a part of its length.
	if w.sent++; w.sent%50 == 0 {
		if _, err := w.conn.Write(frame[:1+w.sent/50%3]); err != nil {
			w.t.Fatalf("send 0x%02x: %v", kind, err)
		}
		time.Sleep(time.Millisecond)
		frame = frame[1+w.sent/50%3:]
	}
	if _, err := w.conn.Write(frame); err != nil {
		w.t.Fatalf("send 0x%02x: %v", kind, err)
	}
}

func (w *stf) receive() (byte, []byte) {
	head := make([]byte, 5)
	if _, err := io.ReadFull(w.conn, head); err != nil {
		w.t.Fatalf("the worker is gone: %v", err)
	}
	body := make([]byte, binary.BigEndian.Uint32(head)-1)
	if _, err := io.ReadFull(w.conn, body); err != nil {
		w.t.Fatal(err)
	}
	return head[4], body
}

func (w *stf) expect(kind byte) []byte {
	w.t.Helper()
	got, body := w.receive()
	for got == frameProgress && len(body) == 0 && (kind == frameHello || kind == frameAccepted) {
		w.progress++
		got, body = w.receive()
	}
	if got != kind {
		w.t.Fatalf("frame 0x%02x %q, want 0x%02x", got, body, kind)
	}
	return body
}

// failed expects a Failed frame of a kind, and the exit status when the worker ends
// with it.
func (w *stf) failed(kind byte, exit int) {
	w.t.Helper()
	body := w.expect(frameFailed)
	if body[0] != kind {
		w.t.Fatalf("failure %d %q, want %d", body[0], body[5:], kind)
	}
	if kind != unknownRoot {
		if code := w.wait(); code != exit {
			w.t.Fatalf("the worker ends with %d after failure %d %q, want %d", code, kind, body[5:], exit)
		}
	}
}

func (w *stf) wait() int {
	_ = w.cmd.Wait()
	_ = w.conn.Close()
	return w.cmd.ProcessState.ExitCode()
}

// l1 is a state of L1 that has the caps of one domain in it.
type l1 struct {
	paths  []trie.Path
	values [][]byte
	root   types.Hash
	caps   runCaps
}

func capKey(asset codec.AssetID) []byte {
	raw := append(append([]byte{0x03}, types.SettlementContract.Bytes()...), 0x04)
	return append(raw, definition.AssetConfigKey(sessionID, types.Hash(asset))...)
}

func newL1(t *testing.T, random *rand.Rand, caps runCaps) *l1 {
	out := &l1{caps: caps}
	for asset, amount := range caps {
		value, err := definition.ABISettlement.PackVariable(definition.AssetConfigVariableName, new(big.Int).SetBytes(amount[:]))
		if err != nil {
			t.Fatal(err)
		}
		out.paths = append(out.paths, trie.Path(types.NewHash(capKey(asset))))
		out.values = append(out.values, value)
	}
	for range random.Intn(12) {
		noise := make([]byte, 32+random.Intn(40))
		random.Read(noise)
		out.paths, out.values = append(out.paths, trie.Path(noise[:32])), append(out.values, append([]byte{1}, noise[32:]...))
	}
	var err error
	if out.root, err = trie.RootOfLeaves(out.paths, out.values); err != nil {
		t.Fatal(err)
	}
	return out
}

func encodeHeader(h *nom.SignedMomentumHeader) []byte {
	return bytes.Join([][]byte{
		u64(h.Version), u64(h.ChainIdentifier), h.PreviousHash[:], u64(h.Height), u64(h.TimestampUnix),
		h.DataHash[:], h.ContentHash[:], h.ChangesHash[:], u64(h.NextFusionPrice), u64(h.NextWorkPrice),
		h.StateRoot[:], h.NextScheduleHash[:],
	}, nil)
}

// sessionInput is an input as the domain worker has it.
type sessionInput struct {
	in     ledger.Input
	record codec.InputRecord
	header *nom.SignedMomentumHeader
	l1     *l1
}

func (i *sessionInput) frame() [][]byte {
	return [][]byte{field(i.record.Encode()), i.in.Ctx.RuntimeConfig.Encode(), field(i.in.Ctx.SourceData)}
}

const (
	honest = iota
	otherCap
	otherHeader
	otherProof
	oldVersion
	absentCap
	noAnswer
	lies = noAnswer
)

// answer answers an L1Request, truly or not.
func (i *sessionInput) answer(t *testing.T, request []byte, how int) (byte, []byte) {
	if how == noAnswer {
		return frameL1Unavailable, nil
	}
	ask := fields(request)
	if momentum := ask.hash(); momentum != i.header.ComputeHash() {
		t.Fatal("the request names another momentum")
	}
	count := int(binary.BigEndian.Uint16(ask.take(2)))
	header := *i.header
	switch how {
	case otherHeader:
		header.ContentHash[31] ^= 1
	case oldVersion:
		header.Version = 2
	}
	out := encodeHeader(&header)
	for n := range count {
		path := trie.Path(types.NewHash(capKey(codec.AssetID(ask.hash()))))
		present, value, proof, err := trie.ProveByPath(i.l1.paths, i.l1.values, path)
		if err != nil {
			t.Fatal(err)
		}
		if n == count-1 {
			// An asset without a cap has one now, or the other way round.
			switch how {
			case otherCap:
				if present {
					value = slices.Clone(value)
					value[31] ^= 1
				} else {
					present, value = true, make([]byte, 32)
				}
			case otherProof:
				proof = slices.Clone(proof)
				proof[len(proof)-1] ^= 1
			case absentCap:
				if present {
					present = false
				} else {
					present, value = true, bytes.Repeat([]byte{0xFF}, 32)
				}
			}
		}
		if present {
			out = append(append(out, 1), value...)
		} else {
			out = append(out, 0)
		}
		out = append(out, field(proof)...)
	}
	return frameL1Read, out
}

// answered is what the worker said about one input.
type answered struct {
	bundle, receipt []byte
}

// apply sends an input and collects the answer. The L1 read is answered as `how`
// says. It returns nil when that made the worker fail.
func (w *stf) apply(i *sessionInput, how int, asked *int) *answered {
	w.send(frameInput, i.frame()...)
	kind, body := w.receive()
	if kind == frameL1Request {
		*asked++
		reply, payload := i.answer(w.t, body, how)
		w.send(reply, payload)
		if how == noAnswer {
			w.failed(4, 1)
			return nil
		} else if how != honest {
			w.failed(3, 3)
			return nil
		}
		kind, body = w.receive()
	}
	if kind != frameResult {
		w.t.Fatalf("frame 0x%02x %q instead of a result", kind, body)
	}
	result := fields(body)
	index := result.u64()
	encoded, receipt := result.field(), result.field()
	if index != i.record.GlobalInputIndex || len(result) != 0 {
		w.t.Fatal("the result is of another input")
	}
	var witnesses []byte
	for n := 0; ; n++ {
		kind, body := w.receive()
		if kind == frameWitness {
			witnesses = append(witnesses, body...)
			continue
		}
		end := fields(body)
		if kind != frameInputEnd || end.u64() != index || end.u32() != n {
			w.t.Fatal("the witnesses end otherwise")
		}
		bundle := bytes.Join([][]byte{u64(index), field(i.record.InputEncoding), u32(n), witnesses, field(encoded)}, nil)
		if codec.HasChunkData(i.record.InputEncoding) {
			bundle = append(bundle, field(i.in.Ctx.SourceData)...)
		}
		return &answered{bundle, receipt}
	}
}

// batch puts together the batch the worker ended.
func (w *stf) batch(id uint64, before types.Hash, inputs []*sessionInput, done []*answered, chain types.Hash) (codec.BatchCommitment, []byte, []byte) {
	result := fields(w.expect(frameBatchResult))
	c := codec.BatchCommitment{
		Versions:     codec.Versions{ProtocolVersion: codec.ProtocolVersion, OutboxVersion: codec.OutboxVersion, DAModeVersion: codec.DAModeVersion},
		DomainID:     sessionID,
		BatchID:      id,
		PreStateRoot: before, PostStateRoot: result.hash(), ReceiptRoot: result.hash(), OutboxRoot: result.hash(),
		DAMode: DAMode, ExecutorID: types.Address(bytes.Repeat([]byte{3}, 20)),
		FirstInputSeq: inputs[0].record.GlobalInputIndex, LastInputSeq: inputs[len(inputs)-1].record.GlobalInputIndex,
	}
	c.AssetFlowSummary = codec.AssetFlowSummary{}
	for range result.u32() {
		c.AssetFlowSummary = append(c.AssetFlowSummary, codec.AssetFlowEntry{
			Asset: codec.AssetID(result.hash()), DepositCredit: codec.U256(result.hash()), WithdrawalDebit: codec.U256(result.hash()),
		})
	}
	c.FeeTotal = codec.U256(result.hash())
	for _, i := range inputs {
		chain = codec.NextInputChainValue(chain, i.record)
	}
	if after := result.hash(); after != chain || len(result) != 0 {
		w.t.Fatalf("batch %d: input chain %s, want %s", id, after, chain)
	}
	var bundle []byte
	receipts := u32(len(done))
	for _, d := range done {
		bundle = append(bundle, d.bundle...)
		receipts = append(receipts, field(d.receipt)...)
	}
	c.DAHash = types.Hash(crypto.Hash(bundle))
	return c, bundle, receipts
}

func TestSessions(t *testing.T) {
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

	random := rand.New(rand.NewSource(1))
	chance := func(percent int) bool { return random.Intn(100) < percent }
	lines := json.NewDecoder(bufio.NewReaderSize(file, 1<<20))
	var store *state.Store
	var w *stf
	var dir string
	leaves := map[trie.Path][]byte{}
	counts := map[string]int{}
	inputs, batches := 0, 0
	stop := func() {
		if w != nil {
			_ = w.conn.Close()
			if code := w.wait(); code != 0 {
				t.Fatalf("the worker ends with %d", code)
			}
			w = nil
		}
	}
	for world := 0; ; {
		var run batchRun
		if err := lines.Decode(&run); errors.Is(err, io.EOF) {
			break
		} else if err != nil {
			t.Fatal(err)
		}
		if run.First {
			stop()
			world++
			store, dir = state.OpenEmpty(), filepath.Join(t.TempDir(), fmt.Sprint(world))
			clear(leaves)
			w = openWorker(t, dir)
		}
		if len(run.Set) != 0 {
			t.Fatal("only inputs may change the state")
		}

		// The inputs, each with a momentum that has its caps.
		var source runInputs
		var all []*sessionInput
		var at *l1
		for _, in := range run.Inputs {
			if in.Caps != nil {
				caps := runCaps{}
				for asset, amount := range in.Caps {
					caps[codec.AssetID(runHash(t, asset))] = codec.U256(amount)
				}
				at = newL1(t, random, caps)
			}
			cfg := runConfig(in.Config)
			header := &nom.SignedMomentumHeader{
				Version: 3 + uint64(random.Intn(2)), ChainIdentifier: random.Uint64(), Height: in.Height, TimestampUnix: in.Time,
				NextFusionPrice: random.Uint64(), NextWorkPrice: random.Uint64(), StateRoot: at.root,
			}
			for _, hash := range []*types.Hash{&header.PreviousHash, &header.DataHash, &header.ContentHash, &header.ChangesHash, &header.NextScheduleHash} {
				random.Read(hash[:])
			}
			one := &sessionInput{header: header, l1: at, in: ledger.Input{
				Ctx: domain.InputContext{
					GlobalInputIndex: in.Index, MomentumHeight: in.Height, MomentumTime: in.Time, MomentumHash: header.ComputeHash(),
					L1Sender: types.Address(in.Sender), RuntimeConfig: cfg, SourceData: in.Source, Caps: at.caps,
				},
				Payload: in.Payload, Fee: codec.U256(in.Fee),
			}}
			canonical, err := codec.CanonicalInput(in.Payload, cfg)
			if err != nil {
				t.Fatal(err)
			}
			one.record = codec.InputRecord{
				InputEncoding: canonical, GlobalInputIndex: in.Index, MomentumInputOrdinal: in.Ordinal, MomentumHeight: in.Height,
				MomentumTime: in.Time, MomentumHash: one.in.Ctx.MomentumHash, L1Sender: types.Address(in.Sender), UsedPlasma: in.Plasma,
				Fee: codec.U256(in.Fee), RuntimeConfigHash: types.Hash(crypto.Hash(cfg.Encode())),
			}
			all, source.inputs = append(all, one), append(source.inputs, one.in)
		}
		inputs += len(all)

		// The batches of the driver, and the state after each.
		receipts := runReceipts{}
		driver, err := New(Config{
			DomainID: sessionID, ExecutorID: types.Address(bytes.Repeat([]byte{3}, 20)), Domain: p, Store: store,
			Inputs: &source, Bundles: runStore{}, Receipts: receipts, FirstBatchID: run.Batch,
		})
		if err != nil {
			t.Fatal(err)
		}
		driver.maxCheckBytes = run.Check
		type step struct {
			batch       Batch
			first, last int
			chain       types.Hash // before it
			leaves      map[trie.Path][]byte
		}
		var steps []step
		held := map[types.Hash]map[trie.Path][]byte{rootOf(t, store): maps.Clone(leaves)}
		var chain types.Hash
		random.Read(chain[:])
		for first := 0; ; {
			b, ok, err := driver.NextBatch()
			if err != nil {
				t.Fatal(err)
			}
			if !ok {
				break
			}
			s := step{batch: b, first: first, last: first + len(b.Receipts) - 1, chain: chain}
			records, err := codec.DecodeBundle(b.Bundle, codec.WidestRuntimeConfig())
			if err != nil {
				t.Fatal(err)
			}
			for n, r := range records {
				chain = codec.NextInputChainValue(chain, all[first+n].record)
				result, err := codec.DecodeExecutionResult(r.ExecutionResult, codec.WidestRuntimeConfig())
				if err != nil {
					t.Fatal(err)
				}
				for _, e := range result.StateDiff {
					if e.Value == nil {
						delete(leaves, e.Key)
					} else {
						leaves[e.Key] = e.Value
					}
				}
			}
			s.leaves = maps.Clone(leaves)
			steps, first = append(steps, s), s.last+1
		}

		// The same through the worker.
		pending := []types.Hash{}
		anchorAt := 0 // the first step after the anchor
		// Every batch the worker made on top of the anchor, from root to root. One
		// can bring an earlier state back, so a root is held as long as some run of
		// them leads to it, whichever batch it once was.
		var made [][2]types.Hash
		reached := func(root types.Hash) map[types.Hash]bool {
			seen := map[types.Hash]bool{root: true}
			for grew := true; grew; {
				grew = false
				for _, b := range made {
					if seen[b[0]] && !seen[b[1]] {
						seen[b[1]], grew = true, true
					}
				}
			}
			return seen
		}
		asked := 0
		for k := 0; k < len(steps); {
			s := steps[k]
			c := s.batch.Commitment
			begin := func(before, chain types.Hash) {
				w.send(frameBegin, u64(c.BatchID), before[:], c.ExecutorID[:], chain[:])
			}
			if chance(8) {
				// A batch that is given up.
				begin(c.PreStateRoot, s.chain)
				for _, i := range all[s.first : s.first+random.Intn(s.last-s.first+2)] {
					w.apply(i, honest, &asked)
				}
				counts["given up"]++
			}
			if s.last > s.first && chance(10) {
				// The same inputs as two batches lead to the same root.
				cut := s.first + random.Intn(s.last-s.first)
				root, inner := c.PreStateRoot, s.chain
				for _, part := range [][]*sessionInput{all[s.first : cut+1], all[cut+1 : s.last+1]} {
					start := inner
					begin(root, start)
					var done []*answered
					for _, i := range part {
						done = append(done, w.apply(i, honest, &asked))
						inner = codec.NextInputChainValue(inner, i.record)
					}
					w.send(frameEnd, u64(part[len(part)-1].record.GlobalInputIndex))
					got, _, _ := w.batch(c.BatchID, root, part, done, start)
					made = append(made, [2]types.Hash{root, got.PostStateRoot})
					root = got.PostStateRoot
				}
				if root != c.PostStateRoot {
					t.Fatalf("batch %d in two parts ends at %s, not at %s", c.BatchID, root, c.PostStateRoot)
				}
				counts["cut in two"]++
			}

			before := asked
			begin(c.PreStateRoot, s.chain)
			var done []*answered
			for _, i := range all[s.first : s.last+1] {
				done = append(done, w.apply(i, honest, &asked))
			}
			asks := asked > before
			if room := MaxBatchInputs - len(done); room > 0 && chance(40) {
				for _, i := range all[s.last+1 : min(len(all), s.last+1+min(room, 1+random.Intn(3)))] {
					w.apply(i, honest, &asked)
					counts["inputs taken back"]++
				}
			}
			w.send(frameEnd, u64(c.LastInputSeq))
			got, bundle, sidecar := w.batch(c.BatchID, c.PreStateRoot, all[s.first:s.last+1], done, s.chain)
			gotBytes, err := got.Encode()
			if err != nil {
				t.Fatal(err)
			}
			want, err := c.Encode()
			if err != nil {
				t.Fatal(err)
			}
			switch {
			case !bytes.Equal(bundle, s.batch.Bundle):
				t.Fatalf("batch %d: the bundles differ", c.BatchID)
			case !bytes.Equal(sidecar, receipts[c.DAHash]):
				t.Fatalf("batch %d: the receipts differ", c.BatchID)
			case !bytes.Equal(gotBytes, want):
				t.Fatalf("batch %d: commitment\n  Go   %x\n  Rust %x", c.BatchID, want, gotBytes)
			}
			batches++
			if asks && chance(50) {
				// The same batch with a wrong answer, which ends the worker.
				begin(c.PreStateRoot, s.chain)
				how := otherCap + random.Intn(lies)
				lie := how
				for _, i := range all[s.first : s.last+1] {
					if w.apply(i, how, &asked) == nil {
						how = honest
						break
					}
				}
				if how != honest {
					t.Fatalf("batch %d: the worker took an L1 read that is wrong in way %d", c.BatchID, how)
				}
				counts[fmt.Sprintf("L1 read wrong, way %d", lie)]++
				w = openWorker(t, dir)
				if want := steps[anchorAt].batch.Commitment.PreStateRoot; w.anchor != want {
					t.Fatalf("anchor %s after a failure, want %s", w.anchor, want)
				}
				pending, made, k = nil, nil, anchorAt
				continue
			}
			held[c.PostStateRoot] = s.leaves
			pending = append(pending, c.PostStateRoot)
			made = append(made, [2]types.Hash{c.PreStateRoot, c.PostStateRoot})
			k++

			// Reads and proofs under any root the worker holds.
			roots := append([]types.Hash{steps[anchorAt].batch.Commitment.PreStateRoot}, pending...)
			w.look(random, roots[random.Intn(len(roots))], held, counts)

			if chance(50) || k == len(steps) {
				to := random.Intn(len(pending))
				if k == len(steps) && chance(70) {
					to = len(pending) - 1
				}
				before := steps[anchorAt].batch.Commitment.PreStateRoot
				root := pending[to]
				w.send(frameAccept, root[:])
				went := w.progress
				if got := types.Hash(w.expect(frameAccepted)); got != root {
					t.Fatalf("accepted %s", got)
				}
				if w.progress > went {
					counts["log written anew"]++
				}
				pending, anchorAt = pending[to+1:], anchorAt+to+1
				counts["accepted"]++
				still := reached(root)
				made = slices.DeleteFunc(made, func(b [2]types.Hash) bool { return !still[b[0]] })
				if before != root && still[before] {
					w.look(random, before, held, counts)
					counts["an earlier root still held"]++
				}
				if !still[before] {
					kind := []byte{frameBegin, frameAccept, frameRead, frameProve}[random.Intn(4)]
					switch kind {
					case frameBegin:
						begin(before, chain)
					case frameAccept:
						w.send(kind, before[:])
					case frameRead:
						w.send(kind, before[:], make([]byte, 32))
					case frameProve:
						w.send(kind, before[:], u16(1), make([]byte, 32))
					}
					w.failed(unknownRoot, 0)
					counts["asked for a root that is gone"]++
				}
			}
			if chance(10) || k == len(steps) && len(pending) > 0 {
				// The process dies. What was accepted is still there.
				if chance(50) {
					_ = w.cmd.Process.Kill()
				} else {
					_ = w.conn.Close()
				}
				w.wait()
				w = openWorker(t, dir)
				want := c.PostStateRoot
				if anchorAt < len(steps) {
					want = steps[anchorAt].batch.Commitment.PreStateRoot
				}
				if w.anchor != want {
					t.Fatalf("anchor %s after a restart, want %s", w.anchor, want)
				}
				pending, made, k = nil, nil, anchorAt
				counts["started again"]++
			}
		}
		counts["L1 reads"] += asked
	}
	stop()
	t.Logf("%d inputs, %d batches equal; %v", inputs, batches, counts)
	if batches == 0 {
		t.Fatal("no batch")
	}
	if os.Getenv("ZENO_TEST_COMPACT_ABOVE") != "" && counts["log written anew"] == 0 {
		t.Fatal("no log was written anew")
	}
}

// look reads and proves a few paths under a root and checks both against the leaves
// the driver has there.
func (w *stf) look(random *rand.Rand, root types.Hash, held map[types.Hash]map[trie.Path][]byte, counts map[string]int) {
	leaves := held[root]
	keys := slices.SortedFunc(maps.Keys(leaves), func(a, b trie.Path) int { return bytes.Compare(a[:], b[:]) })
	paths := make([]trie.Path, 1+random.Intn(5))
	for n := range paths {
		if len(keys) > 0 && random.Intn(4) > 0 {
			paths[n] = keys[random.Intn(len(keys))]
		} else {
			random.Read(paths[n][:])
		}
	}
	w.send(frameRead, root[:], paths[0][:])
	value := fields(w.expect(frameValue))
	want, there := leaves[paths[0]]
	if value.take(1)[0] != 0 != there || !bytes.Equal(value.field(), want) || len(value) != 0 {
		w.t.Fatalf("a read under %s differs", root)
	}
	w.send(frameProve, root[:], u16(len(paths)), bytes.Join(func() (out [][]byte) {
		for _, p := range paths {
			out = append(out, p[:])
		}
		return
	}(), nil))
	proofs := fields(w.expect(frameProofs))
	if n := binary.BigEndian.Uint16(proofs.take(2)); int(n) != len(paths) {
		w.t.Fatalf("%d proofs for %d paths", n, len(paths))
	}
	for _, path := range paths {
		want, there := leaves[path]
		var ok bool
		var err error
		if proofs.take(1)[0] == 1 {
			length, hash := proofs.u32(), proofs.hash()
			if !there || length != len(want) || hash != types.Hash(crypto.Hash(want)) {
				w.t.Fatal("a leaf differs")
			}
			ok, err = trie.VerifyProofByPath(root, path, want, proofs.field())
		} else if there {
			w.t.Fatal("a leaf is missing")
		} else {
			ok, err = trie.VerifyAbsenceByPath(root, path, proofs.field())
		}
		if !ok || err != nil {
			w.t.Fatalf("a proof under %s does not hold: %v", root, err)
		}
	}
	counts["proofs"] += len(paths)
}

// TestSessionsRefuse asks for what a worker cannot do and compares the failure and
// the exit status.
func TestSessionsRefuse(t *testing.T) {
	cfg := codec.Phase1RuntimeConfig()
	purchase := func(index uint64) *sessionInput {
		encoded, err := codec.Input{Args: codec.BuyStorageArgs{ContractID: types.Hash{1}, Bytes: 1}}.Encode(cfg)
		if err != nil {
			t.Fatal(err)
		}
		return &sessionInput{
			in:     ledger.Input{Ctx: domain.InputContext{RuntimeConfig: cfg}},
			record: codec.InputRecord{InputEncoding: encoded, GlobalInputIndex: index, RuntimeConfigHash: types.Hash(crypto.Hash(cfg.Encode()))},
		}
	}
	empty := rootOf(t, state.OpenEmpty())
	begin := func(w *stf) { w.send(frameBegin, u64(1), empty[:], make([]byte, 20), make([]byte, 32)) }
	// An input of a kind nobody knows, as long as a call with a payload of size bytes.
	long := func(size int) func(*stf) {
		return func(w *stf) {
			i := purchase(1)
			i.record.InputEncoding = append([]byte{99}, make([]byte, 32+32+8+32+32+4+size)...)
			begin(w)
			w.send(frameInput, i.frame()...)
		}
	}
	// An input that has no payload, with one.
	loaded := func(size int) func(*stf) {
		return func(w *stf) {
			i := purchase(1)
			i.in.Ctx.SourceData = make([]byte, size)
			begin(w)
			w.send(frameInput, i.frame()...)
		}
	}
	run := func(w *stf, indices ...uint64) {
		for _, index := range indices {
			if w.apply(purchase(index), honest, new(int)) == nil {
				t.Fatal("no answer")
			}
		}
	}
	const gone = 0 // no Failed frame, only the end
	for name, c := range map[string]struct {
		do   func(*stf)
		kind byte
		exit int
	}{
		"an input without a batch":  {func(w *stf) { w.send(frameInput, purchase(1).frame()...) }, 2, 1},
		"the end of no batch":       {func(w *stf) { w.send(frameEnd, u64(1)) }, 2, 1},
		"the end of an empty batch": {func(w *stf) { begin(w); w.send(frameEnd, u64(0)) }, 2, 1},
		"an end at another input":   {func(w *stf) { begin(w); run(w, 1, 3); w.send(frameEnd, u64(2)) }, 2, 1},
		"a second end": {func(w *stf) {
			begin(w)
			run(w, 1)
			w.send(frameEnd, u64(1))
			w.expect(frameBatchResult)
			w.send(frameEnd, u64(1))
		}, 2, 1},
		"Accept inside a batch":       {func(w *stf) { begin(w); w.send(frameAccept, empty[:]) }, 2, 1},
		"an index that does not rise": {func(w *stf) { begin(w); run(w, 5); w.send(frameInput, purchase(5).frame()...) }, 3, 3},
		"another config than recorded": {func(w *stf) {
			i := purchase(1)
			i.record.RuntimeConfigHash[0] ^= 1
			begin(w)
			w.send(frameInput, i.frame()...)
		}, 2, 1},
		"an input that is not canonical": {func(w *stf) {
			i := purchase(1)
			i.record.InputEncoding = append([]byte{99}, make([]byte, 40)...)
			begin(w)
			w.send(frameInput, i.frame()...)
		}, 2, 1},
		"a payload with an input that has none": {loaded(1), 3, 3},
		"a payload of 1 MiB":                    {loaded(1 << 20), 3, 3},
		"a payload above 1 MiB":                 {loaded(1<<20 + 1), gone, 1},
		"the longest input":                     {long(15 << 10), 2, 1},
		"an input that is longer":               {long(15<<10 + 1), gone, 1},
		"an input after a batch that did not begin": {func(w *stf) {
			begin(w)
			run(w, 1)
			w.send(frameBegin, u64(1), bytes.Repeat([]byte{1}, 32), make([]byte, 20), make([]byte, 32))
			w.failed(unknownRoot, 0)
			w.send(frameInput, purchase(2).frame()...)
		}, 2, 1},
		"65 inputs": {func(w *stf) {
			begin(w)
			for index := range uint64(64) {
				run(w, index+1)
			}
			w.send(frameInput, purchase(65).frame()...)
		}, 2, 1},
		"an answer nobody asked for": {func(w *stf) { begin(w); w.send(frameL1Unavailable) }, gone, 1},
		"a second Open":              {func(w *stf) { w.send(frameOpen, u32(sessionID), field([]byte("testnet")), field([]byte("x"))) }, gone, 1},
		"an unknown frame":           {func(w *stf) { w.send(0x33) }, gone, 1},
		"a record cut short":         {func(w *stf) { begin(w); w.send(frameInput, field([]byte{1, 2}), cfg.Encode(), field(nil)) }, gone, 1},
		"bytes behind a root":        {func(w *stf) { w.send(frameAccept, empty[:], []byte{0}) }, gone, 1},
		"a proof of nothing":         {func(w *stf) { w.send(frameProve, empty[:], u16(0)) }, gone, 1},
		"129 proofs":                 {func(w *stf) { w.send(frameProve, empty[:], u16(129), make([]byte, 129*32)) }, gone, 1},
		"a frame that breaks off": {func(w *stf) {
			_, _ = w.conn.Write(u32(9)[:3])
			_ = w.conn.(*net.UnixConn).CloseWrite()
		}, gone, 1},
		"a frame above 2 MiB": {func(w *stf) { _, _ = w.conn.Write(append(u32(2<<20+1), frameRead)) }, gone, 1},
	} {
		w := openWorker(t, t.TempDir())
		c.do(w)
		if c.kind != gone {
			w.failed(c.kind, c.exit)
		} else if n, _ := w.conn.Read(make([]byte, 1)); n != 0 {
			t.Errorf("%s: the worker answers", name)
		} else if code := w.wait(); code != c.exit {
			t.Errorf("%s: the worker ends with %d", name, code)
		}
	}

	// As much as it takes.
	most := startWorker(t)
	most.send(frameOpen, u32(sessionID), field(bytes.Repeat([]byte("a"), 256)), field([]byte(t.TempDir())))
	most.expect(frameHello)
	most.send(frameProve, empty[:], u16(128), make([]byte, 128*32))
	if n := len(most.expect(frameProofs)); n < 128 {
		t.Errorf("%d bytes for 128 proofs", n)
	}
	_ = most.conn.Close()
	if code := most.wait(); code != 0 {
		t.Errorf("the worker with the longest name ends with %d", code)
	}

	// What it does not open. Another try can help when somebody has the state open or
	// the file system fails, and in no other case.
	dir, damaged := t.TempDir(), t.TempDir()
	first := openWorker(t, dir)
	if err := os.WriteFile(filepath.Join(damaged, "state.log"), make([]byte, 100), 0o600); err != nil {
		t.Fatal(err)
	}
	for name, c := range map[string]struct {
		network, directory string
		exit               int
	}{
		"a state somebody has open": {"testnet", dir, 1},
		"a file as directory":       {"testnet", os.Args[0], 1},
		"mainnet":                   {"mainnet", t.TempDir(), 78},
		"no network":                {"", t.TempDir(), 1},
		"a name of 257 bytes":       {strings.Repeat("a", 257), t.TempDir(), 1},
		"no directory":              {"testnet", "", 1},
		"a damaged state":           {"testnet", damaged, 78},
	} {
		w := startWorker(t)
		w.send(frameOpen, u32(sessionID), field([]byte(c.network)), field([]byte(c.directory)))
		if n, _ := w.conn.Read(make([]byte, 1)); n != 0 {
			t.Errorf("%s: the worker answers", name)
		} else if code := w.wait(); code != c.exit {
			t.Errorf("%s: the worker ends with %d", name, code)
		}
	}
	_ = first.conn.Close()
	first.wait()
	w := startWorker(t)
	w.send(frameOpen, u32(sessionID+1), field([]byte("testnet")), field([]byte(dir)))
	if n, _ := w.conn.Read(make([]byte, 1)); n != 0 || w.wait() != 78 {
		t.Error("the state of another domain: the worker does not refuse it")
	}
}
