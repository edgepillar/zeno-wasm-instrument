# zeno-wasm-runtime

What [zeno-executor](https://github.com/Zeno-L2/zeno-executor) does with one input of the WASM domain, in Rust: from the canonical encoding of the input to the receipt, the `ExecutionResult` and the keys the witness has to prove. It follows `plugins/wasm` of release 0.1.1 with `metering_version = 1`, with wasmi in the place of wazero.

```rust
let mut runtime = Runtime::new("testnet");
let mut state = Observed::new(Rc::new(leaves));
let (effects, input_hash) = runtime.apply(&mut state, &context, &caps, &payload)?;
let receipt = receipt(context.input_index, &input_hash, batch_id, &effects);
```

`apply` returns the effects of every input that ends in a receipt, the failed ones included. `Err(Halt)` is the other case: a fault of the node, where the executor stops the batch.

| File | Follows |
|---|---|
| `src/lib.rs` | `wasm.go`, `call.go` and the storage purchase of `quota.go` |
| `src/deployer.rs` | `deployer.go`, `deploy.go` |
| `src/engine.rs` | `internal/engine`: the host functions, the gas they take, the kind of outcome |
| `src/settle.rs` | `effects.go`, `custody.go`, `quota.go`, `deposit.go` |
| `src/codec.rs` | the parts of `internal/codec` an input passes through |
| `src/commit.rs` | the `smt-v2` root of go-zenon's `common/trie`, the list roots, the receipt of `internal/batch` |
| `src/gas.rs` | the charges outside a contract's own instructions, from `wasm-gas-table-v1.json` |

The batch driver, state proofs, the data availability bundle and the execution of a batch from its witness alone are not here.

## What is compared

**The published vectors.** `tests/vectors.rs` runs all 275 vectors of `execution-conformance-v1.json` and compares gas, receipt, `ExecutionResult`, both state roots, the witness keys and their forms byte for byte.

**Sequences of inputs.** `examples/cases.rs` writes sequences, and `go/cases_test.go` gives each input to the plugin and compares the same values. A sequence deploys two contracts and then calls, upgrades, transfers and buys storage on the state that results. The contract, `examples/script.wat`, does what its payload tells it: it reads storage, aborts, burns gas, grows its memory and returns any blob. The generator aims at the edge of each rule. It runs many inputs once on a copy of the state, and then sets the gas limit, a bound of the domain or the storage quota to exactly what the input needs, or to one less.

[This run](https://github.com/edgepillar/zeno-wasm-instrument/actions/runs/51950878748) on GitHub compared 100 000 sequences with 1 344 916 inputs: 1 230 552 ended in a receipt, 468 317 of these with `SUCCESS`, and 114 364 in a halt. No difference. `./check.sh` at the root of the repository runs the same comparison on 10 000 sequences and prints how many inputs of each kind ended in which status.

**Deliberate faults.** To see what the two checks notice, 81 single faults were put into this crate, one at a time: a limit moved by one, a check left out, a charge forgotten, a key not read. The sequences of 1 500 worlds differ from the Go code for 79 of them. The other two change nothing that can be observed.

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

This crate gives the receipt of all 286 vectors there, and with them the vectors notice the nine faults too.

## A bound to know about

A deployment and an upgrade return 64 bytes, two hashes. Settlement accepts a `max_return_data` from 1 byte up, and under one below 64 the driver cannot encode such a result and halts. No domain is configured like that: the default is 4 KiB. `apply` returns `Halt` for it, as the executor does.
