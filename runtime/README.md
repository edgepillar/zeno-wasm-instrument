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

`./check.sh` at the root of the repository runs both, and prints how many inputs of each kind ended in which status.

**Deliberate faults.** To see what the two checks notice, 81 single faults were put into this crate, one at a time: a limit moved by one, a check left out, a charge forgotten, a key not read. The sequences of 1 500 worlds differ from the Go code for 79 of them. The other two change nothing that can be observed.

The vectors notice 60 of the 79. Seven of the 19 they miss end in a halt, which has no receipt and so no vector, and two need a state no input leads to. The other ten are rules that no published vector pins:

| Rule | A vector for it |
|---|---|
| A returned blob may have 64 KiB | A blob of exactly 65 536 bytes. `RUNTIME_FAULT` when it does not decode, not `RESULT_TOO_LARGE` |
| Step 5a: a withdrawal and the refund in the same asset together stay below 2^256 | A sum of exactly 2^256 |
| Step 6: a budget that covers the effects exactly is enough | `plasma_limit` equal to the `gas_used` of a call that writes without changing its quota |
| Step 6a: the same for the key of the quota | `plasma_limit` equal to the `gas_used` of a call that grows |
| Step 7: return data may have `max_return_data` bytes | 4 096 bytes |
| Step 8: a result may have `max_execution_result` bytes | 32 768 bytes |
| A host function may take the last unit of gas | A budget that ends with a host function's charge |
| `plasma_limit` may be `max_input_gas` | 100 000 000 |
| A chunked call whose bytes do not match `total_size` or `payload_hash` is `VALIDATION_FAILED` | One of each. zeno-docs plans them in ticket E02-07 |
| The input hash of an unknown kind covers its first 33 bytes | An unknown kind with bytes behind its source hash |

## A bound to know about

A deployment and an upgrade return 64 bytes, two hashes. Settlement accepts a `max_return_data` from 1 byte up, and under one below 64 the driver cannot encode such a result and halts. No domain is configured like that: the default is 4 KiB. `apply` returns `Halt` for it, as the executor does.
