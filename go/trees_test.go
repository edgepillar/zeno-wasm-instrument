package batch

// Gives the trees of `runtime/examples/trees.rs` to `common/trie` of go-zenon and
// compares the roots, the proofs and what the verifier says of altered claims.
// `check.sh` lays this file over internal/batch.

import (
	"bufio"
	"bytes"
	"encoding/json"
	"errors"
	"io"
	"os"
	"testing"

	"github.com/zenon-network/go-zenon/common/trie"
	"github.com/zenon-network/go-zenon/common/types"
)

type treeCase struct {
	Entries, Writes [][2]*runBytes
	Root, After     runBytes
	Proofs          [][2]runBytes
	Claims          []struct {
		Path    runBytes
		Value   *runBytes
		Proof   runBytes
		Verdict string
	}
}

func TestTrees(t *testing.T) {
	file, err := os.Open(os.Getenv("TREES_FILE"))
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = file.Close() }()

	lines := json.NewDecoder(bufio.NewReaderSize(file, 1<<20))
	trees, proofs, claims, different := 0, 0, 0, 0
	for ; ; trees++ {
		var c treeCase
		if err := lines.Decode(&c); errors.Is(err, io.EOF) {
			break
		} else if err != nil {
			t.Fatal(err)
		}
		fail := func(format string, args ...any) {
			different++
			if different <= 20 {
				t.Errorf("tree %d: "+format, append([]any{trees}, args...)...)
			}
		}
		tree := trie.NewCompactTree()
		leaves := map[trie.Path][]byte{}
		write := func(entries [][2]*runBytes) {
			for _, e := range entries {
				path := trie.Path(*e[0])
				if e[1] == nil {
					tree.Delete(path)
					delete(leaves, path)
				} else {
					tree.Insert(path, *e[1])
					leaves[path] = *e[1]
				}
			}
		}
		check := func(name string, want runBytes) {
			var paths []trie.Path
			var values [][]byte
			for path, value := range leaves {
				paths, values = append(paths, path), append(values, value)
			}
			whole, err := trie.RootOfLeaves(paths, values)
			if err != nil {
				t.Fatal(err)
			}
			if root := tree.Root(); root != types.Hash(want) || root != whole {
				fail("%s\n  Go   %x, %x\n  Rust %x", name, root, whole, want)
			}
		}

		write(c.Entries)
		check("root", c.Root)
		for _, p := range c.Proofs {
			proofs++
			if _, _, proof := tree.ProveByPath(trie.Path(p[0])); !bytes.Equal(proof, p[1]) {
				fail("proof of %x\n  Go   %x\n  Rust %x", p[0], proof, p[1])
			}
		}
		for i, claim := range c.Claims {
			claims++
			root, path := types.Hash(c.Root), trie.Path(claim.Path)
			var ok bool
			var err error
			if claim.Value != nil {
				ok, err = trie.VerifyProofByPath(root, path, *claim.Value, claim.Proof)
			} else {
				ok, err = trie.VerifyAbsenceByPath(root, path, claim.Proof)
			}
			verdict := "unproven"
			if err != nil {
				verdict = "malformed"
			} else if ok {
				verdict = "holds"
			}
			if verdict != claim.Verdict {
				fail("claim %d: Go %s, Rust %s", i, verdict, claim.Verdict)
			}
		}
		write(c.Writes)
		check("root after the writes", c.After)
	}
	t.Logf("%d trees, %d proofs, %d altered claims, %d different", trees, proofs, claims, different)
	if trees == 0 {
		t.Fatal("no tree")
	}
}
