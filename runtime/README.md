# zeno-wasm-runtime

What [zeno-executor](https://github.com/Zeno-L2/zeno-executor) does with the inputs of the WASM domain, in Rust: from the canonical encoding of an input to its receipt, and from a run of inputs to the batch with its commitment and its bundle. It follows `plugins/wasm` and `internal/batch` of release 0.1.1 with `metering_version = 1`, with wasmi in the place of wazero.

One input:

```rust
let mut runtime = Runtime::new("testnet");
let mut state = Observed::new(Rc::new(leaves));
let (effects, input_hash) = runtime.apply(&mut state, &context, &caps, &payload)?;
let receipt = receipt(context.input_index, &input_hash, batch_id, &effects);
```

`apply` returns the effects of every input that ends in a receipt, the failed ones included. `Err(Halt)` is the other case: a fault of the node, where the executor stops the batch.

A batch, by a node that has the whole state, and the same batch by one that has only the root before it:

```rust
let mut driver = Driver::new(runtime, store, domain, executor, first_batch);
let batch = driver.next_batch(&mut admitted.iter().cloned())?.expect("there are inputs");

let head = (domain, executor, batch.commitment.batch);
let again = replay(&mut other_runtime, head, &root_before, &admitted, &batch.bundle)?;
assert_eq!(again.commitment, batch.commitment);
```

`next_batch` ends a batch when it is full. Once L1 has accepted a batch of another executor, `next_batch_to` makes the one that ends at the same input, whatever the limits and the withdrawal caps say.

`replay` checks each witness in the bundle against the root, runs the inputs on what the witnesses show, applies the writes to the part of the tree the proofs open, and compares the bundle that comes out with the one it got. It needs two things a bundle does not have: the inputs as L1 admitted them, which `InputRecord::chain` binds to the domain's input chain, and the modules of the contracts they call (`Runtime::add_source` or `with_sources`), which are in the bundles of the batches that deployed them.

The library is `no_std` and needs an allocator. It builds for `riscv64imac-unknown-none-elf` and `wasm32v1-none`, with wasmi 2.0.6 in it, and it gives the same bytes where a pointer has 32 bits (see [below](#on-32-bits)).

| File | Follows |
|---|---|
| `src/lib.rs` | `wasm.go`, `call.go` and the storage purchase of `quota.go` |
| `src/deployer.rs` | `deployer.go`, `deploy.go` |
| `src/engine.rs` | `internal/engine`: the host functions, the gas they take, the kind of outcome |
| `src/settle.rs` | `effects.go`, `custody.go`, `quota.go`, `deposit.go` |
| `src/batch.rs` | `driver.go`, `builder.go` and `withdrawals.go` of `internal/batch`: where a batch ends, its commitment, the proofs of its withdrawals. `Session`, a batch that somebody else ends, and `replay` have no counterpart in Go |
| `src/l1.rs` | the withdrawal caps in the state of L1, and the momentum hash that vouches for them: `chain/nom/momentum_header.go` of go-zenon, `internal/settlement` |
| `src/tree.rs` | `common/trie` of go-zenon: the `smt-v2` tree, its proofs, and the part of a tree a set of proofs opens |
| `src/state.rs` | `internal/state`: the store, what an input observed, and a state made of witnesses |
| `src/bundle.rs` | `bundle.go` of `internal/codec` |
| `src/codec.rs` | the rest of `internal/codec` |
| `src/commit.rs` | the root of a whole state, the list roots with their proofs, the receipt of `internal/batch` |
| `src/gas.rs` | the charges outside a contract's own instructions, from `wasm-gas-table-v1.json` |

Not here: the public outputs of a validity proof, and `recut.go`, which cuts batches an executor has already made in other places without running their inputs again.

## What is compared

**The published vectors.** Three files of zeno-docs, byte for byte:

- `execution-conformance-v1.json`, all 275 vectors. Each is a batch of one input: the receipt, the `ExecutionResult`, both state roots, the witness keys and their forms. The same batch then runs again from its bundle alone. One vector has no batch, `CV-DEPLOY-SIZE-1`: its payload is one byte shorter than the `total_size` that L1 recorded. The runtime has a status for that, but L1 checks the length of every chunk and admits no such input, and a bundle cannot hold it.
- `smt-v2-test-vectors.json`, all 29: the roots, nodes and proofs, the proofs that must be refused, and `CV-STATELESS-1` to `-3`, the writes of an input from its witnesses alone.
- `serialization-conformance-v1.json`, 36 of 41. The other five are the public outputs of a proof.

**Sequences of inputs.** `examples/cases.rs` writes sequences, and `go/cases_test.go` gives each input to the plugin and compares the same values. A sequence deploys two contracts and then calls, upgrades, transfers and buys storage on the state that results. The contract, `examples/script.wat`, does what its payload tells it: it reads storage, aborts, burns gas, grows its memory and returns any blob. The generator aims at the edge of each rule. It runs many inputs once on a copy of the state, and then sets the gas limit, a bound of the domain or the storage quota to exactly what the input needs, or to one less.

[This run](https://github.com/edgepillar/zeno-wasm-instrument/actions/runs/51950878748) on GitHub compared 100 000 sequences with 1 344 916 inputs: 1 230 552 ended in a receipt, 468 317 of these with `SUCCESS`, and 114 364 in a halt. No difference. `./check.sh` at the root of the repository runs the same comparison on 10 000 sequences and prints how many inputs of each kind ended in which status.

**Batches.** `examples/cases.rs batches` gives longer sequences to the driver, and `go/batches_test.go` gives them to the driver of the executor over its own plugin. They compare each commitment, bundle and list of receipts, the messages for L1 with their proofs, the domain's input chain, and where a halt ends the run. The generator fills batches up to each limit: 64 inputs, 16 assets, the withdrawal caps, sums past 2^256, 2 112 messages for L1 and the bytes a check hashes. In half of the sequences a second executor ends its batches after any number of inputs, and the driver has to follow it in most of its own: also when L1 runs out of inputs in the middle of a batch, when an input past the caps is in it, and when no batch can end where it is told to. Every batch runs again from its bundle alone, and an altered bundle never passes. No published vector covers where a batch ends, so this comparison is all that pins it.

`examples/cases.rs admitted` writes the same with nothing in it that L1 would refuse: the state starts empty and only inputs change it, each of them passes the checks of Settlement, and the bounds of the domain are any that Settlement registers. No such input may halt, because a halt stops the domain. None does, apart from the two bounds at the end of this page.

**State trees.** `examples/trees.rs` builds trees whose paths share prefixes of any length, and `go/trees_test.go` compares roots, proofs and the verdict on altered claims with `common/trie`. Inside the generator, a set of proofs has to give the root after a list of writes that the whole tree gives.

**Encodings.** `examples/encodings.rs` writes bundles, results, commitments, configurations, inputs and list proofs at the edge of every bound, and `go/encodings_test.go` compares which of them the decoders accept.

[This run](https://github.com/edgepillar/zeno-wasm-instrument/actions/runs/52068232960) on GitHub, at `8eb9e8f`, found no difference in any of the three:

| Comparison | Size |
|---|---|
| Batches, with every kind of input and state | 710 365 inputs in 110 746 batches, 24 176 of them to a given end, 8 862 halts, 31 552 altered bundles |
| Batches of admitted inputs only | 628 168 inputs in 44 196 batches, 15 359 of them to a given end, no halt, 11 081 altered bundles |
| Trees | 20 000 trees, 69 829 proofs, 104 802 altered claims |
| Encodings | 200 000, of which 97 151 are accepted |

**Deliberate faults.** To see what the vectors and the sequences notice, 81 single faults were put into the code that runs one input, one at a time: a limit moved by one, a check left out, a charge forgotten, a key not read. The sequences of 1 500 worlds differ from the Go code for 79 of them. The other two change nothing that can be observed.

The vectors notice 60 of the 79. Seven of the 19 they miss end in a halt, which has no receipt and so no vector, and two need a state no input leads to. The other ten are rules that no published vector pins. [zeno-executor#6](https://github.com/Zeno-L2/zeno-executor/pull/6) proposes vectors for nine of them:

| Rule | Vector in zeno-executor#6 |
|---|---|
| A returned blob may have 64 KiB | `CV-RTL-BLOB-3` |
| Step 5a: a withdrawal and the refund in the same asset together stay below 2^256 | `CV-REFUND-1`, `CV-REFUND-2` |
| Step 6: a budget that pays the effects exactly is enough | `CV-GAS-LAST-1` |
| Step 6a: the same with the charge for the quota's key | `CV-GAS-LAST-2` |
| Step 7: return data may have `max_return_data` bytes | `CV-RTL-RETURN-2` |
| Step 8: a result may have `max_execution_result` bytes | `CV-RTL-RESULT-2` |
| A host function may take the last unit of gas | `CV-GAS-LAST-3` |
| `plasma_limit` may be `max_input_gas` | `CV-GAS-LIMIT-1` |
| A chunked call whose bytes do not match `total_size` or `payload_hash` is `VALIDATION_FAILED` | `CV-CHUNKED-CALL-2`, `CV-CHUNKED-CALL-3` |
| The input hash of an unknown kind covers its first 33 bytes | none: the file stores only those |


Another 130 faults went into the batches, the tree and the encodings. The tests and the three comparisons notice 126 of them. The other four change nothing that can be observed: `replay` compares the whole bundle in the end, for example, so it refuses a missing witness even when nothing else does.

**Every place.** All these faults were chosen by hand. `mutants.py` changes the code of both libraries in one place at a time instead: every comparison, number, operator and statement, 1 970 changes. [In this run](https://github.com/edgepillar/zeno-wasm-instrument/actions/runs/52377708321) 70 of them do not compile, 1 732 change what the examples write for Go, and 20 more fail a test. 148 change neither. Most of these cannot be seen: a limit of the engine that nothing reaches, a flag for what the validator refused before, a bound that only saves memory. The session of a batch and the L1 reads are the worker's, so the examples do not show them. Go's session test, tried on 72 changes of these, notices 61, and two do not compile.

Nine changes did not show at first for want of a case. The comparisons have these now: what a call pays for the globals, the table and the segments of its module, `run` returning 0, an index that is exactly the number of types or functions, long forms of integers in constant expressions, one of two functions with a bad `br_table`, and the byte that tells an embedded contract's address.

The same changes against the execution vectors alone turned up fourteen more rules that none pins, and [zeno-executor#6](https://github.com/Zeno-L2/zeno-executor/pull/6) has vectors for them now: `CV-FRAME-4`, `CV-RTL-BLOB-4`, `CV-LEN-1` to `-3`, `CV-READ-8`, `CV-GAS-LAST-4`, `CV-GLOBALS-1`, `CV-OPCODES-1`, `CV-CUSTODY-12`, `CV-MEM-MAX-2`, `CV-EXPORT-OTHER-1`, `CV-LEB-PADDED-2`, `CV-LEB-WIDE-1` and `CV-QUOTA-10`. The charge for globals matters most: no vector had a contract with one, and every contract of the SDK has. This crate gives the receipt of all 301 vectors there. [With them](https://github.com/edgepillar/zeno-wasm-instrument/actions/runs/52398226552), 1 202 of the changes fail a vector, a changed cost of any opcode among them. What the vectors do not see is mostly how a batch is made, which they are not about, and why a module is refused, which they do not say.

## On 32 bits

The CI builds both libraries for two targets without a standard library, so no clock, file or map with a random order can be in them, in wasmi neither. It then runs the tests and the three generators on 32-bit Linux and compares every byte they write with the 64-bit build: receipts, results, batches, proofs, verdicts.

This found one fault. A contract gives a host function a pointer and a length, both of 32 bits, and their sum can need 33. On 64 bits the end is behind the memory and the call faults. On 32 bits the sum overflowed, and with overflow checks the runtime panicked. Any contract could do that with an argument of `storage_read`. A 64-bit build was never affected, and SP1's present target, `riscv64im-succinct-zkvm-elf`, is one.

## Two bounds to know about

Settlement registers a `max_return_data` and a `max_state_value_size` from 1 byte up. The WASM runtime needs 64 bytes of the first and 32 of the second:

- A deployment and an upgrade return 64 bytes, two hashes. With a lower `max_return_data` the driver cannot encode such a result and halts.
- The runtime's own leaves have up to 32 bytes. With a lower `max_state_value_size` the plugin refuses every input, which is a halt too.

No domain is configured like that: the defaults are 4 KiB and 16 KiB. This crate halts in both cases, and at the same point: the first one closes the batch before it when the deployment does not fit there any more.
