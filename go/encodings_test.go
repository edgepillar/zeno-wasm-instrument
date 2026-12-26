package batch

// Gives the encodings of `runtime/examples/encodings.rs` to the decoders of
// internal/codec and compares which ones they accept. What they accept they have
// to encode the same way again. `check.sh` lays this file over internal/batch.

import (
	"bufio"
	"bytes"
	"encoding/json"
	"errors"
	"io"
	"os"
	"testing"

	"github.com/zenon-network/go-zenon/common/types"

	"github.com/Zeno-L2/zeno-executor/internal/codec"
)

type encodingCase struct {
	Kind          string
	Config        [11]uint64
	Bytes         runBytes
	Root, Element runBytes
	Accepts       bool
}

func TestEncodings(t *testing.T) {
	file, err := os.Open(os.Getenv("ENCODINGS_FILE"))
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = file.Close() }()

	lines := json.NewDecoder(bufio.NewReaderSize(file, 1<<20))
	encodings, accepted, different := 0, 0, 0
	for ; ; encodings++ {
		var c encodingCase
		if err := lines.Decode(&c); errors.Is(err, io.EOF) {
			break
		} else if err != nil {
			t.Fatal(err)
		}
		cfg := runConfig(c.Config)
		var again []byte
		var err error
		switch c.Kind {
		case "bundle":
			var records []codec.BundleInputRecord
			if records, err = codec.DecodeBundleBounded(c.Bytes, cfg, max(145, 141+cfg.MaxCallPayload), cfg.MaxExecutionResult); err == nil {
				again, err = codec.EncodeBundle(records, cfg)
			}
		case "result":
			var result codec.ExecutionResult
			if result, err = codec.DecodeExecutionResult(c.Bytes, cfg); err == nil {
				again, err = result.Encode(cfg)
			}
		case "commitment":
			var commitment codec.BatchCommitment
			if commitment, err = codec.DecodeBatchCommitment(c.Bytes); err == nil {
				again, err = commitment.Encode()
			}
		case "config":
			var config codec.RuntimeConfig
			if config, err = codec.DecodeRuntimeConfig(c.Bytes); err == nil {
				again = config.Encode()
			}
		case "input":
			if again, err = codec.CanonicalInput(c.Bytes, cfg); err == nil {
				c.Bytes = c.Bytes[:len(again)]
			}
		case "list":
			err = codec.VerifyMerkleProof(types.Hash(c.Root), c.Element, c.Bytes)
			again = c.Bytes
		default:
			t.Fatalf("no kind %q", c.Kind)
		}
		if err == nil {
			accepted++
		}
		if (err == nil) != c.Accepts || err == nil && !bytes.Equal(again, c.Bytes) {
			if different++; different <= 20 {
				t.Errorf("encoding %d, %s: Go %v, Rust accepts: %v\n  %v\n  %x", encodings, c.Kind, err, c.Accepts, c.Config, []byte(c.Bytes))
			}
		}
	}
	t.Logf("%d encodings, %d accepted, %d different", encodings, accepted, different)
	if encodings == 0 {
		t.Fatal("no encoding")
	}
}
