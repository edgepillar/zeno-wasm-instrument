# zeno-wasm-instrument, with the proposed caps

> This branch follows a proposal to zeno-executor that is not merged: https://github.com/Zeno-L2/zeno-executor/pull/5. It adds `MaxExports`, `MaxBrTableTargets` and the type of a `br_table`'s labels to the validator. The branch `main` follows release 0.1.1.

The module validator and the instrumenter of [zeno-executor](https://github.com/Zeno-L2/zeno-executor) in Rust, with the checks that compare them with the Go code byte for byte.

[`runtime/`](runtime/README.md) is the next layer on top of it: what the executor does with a whole input, from its encoding to its receipt, and with a batch of them, whether it has the whole state or only the proofs in a bundle. [`worker/`](worker/README.md) is the process around it: a simulator for the released gateway, and a worker that applies batches for a domain worker, with a durable state.

A deployed contract's `CodeHash` is the SHA3-256 of its instrumented module. A Rust state transition function, in a worker or in a zkVM guest, therefore has to produce the same instrumented bytes as the Go executor. [R14 § 7](https://github.com/Zeno-L2/zeno-docs/blob/main/research/proving/R14-wasmi-runtime-configuration.md) in zeno-docs lists what fixes those bytes. This is the port it asks for, for release 0.1.1 and `metering_version = 1`.

```rust
let instrumented = zeno_wasm_instrument::derive(source, |module| engine_accepts(module))?;
```

`derive` runs the pipeline of `plugins/wasm/deploy.go`: Zeno's structural validator, the engine on the raw module, the instrumenter, the engine on the result. The engine is the caller's. The library is `no_std`, needs an allocator and has no dependency.

| File | Follows |
|---|---|
| `src/validate.rs` | `validate.go` and the caps of `limits.go` |
| `src/reader.rs` | `leb128.go` and `binary.go` |
| `src/frame.rs` | `frame.go` |
| `src/instrument.rs` | `instrument.go` |
| `src/shape.rs` | `ShapeOf` of `instrument.go`: the counts a call pays for before its module loads |
| `src/gas.rs` | the opcode costs of `wasm-gas-table-v1.json` |

## What is compared

Everything below is against that proposal and its vectors, with wasmi 2.0.6 as the engine under the configuration of R14 § 1.

| Check | Result |
|---|---|
| `CodeHash` of every module in the proposal's `execution-conformance-v1.json`, or its refusal | all 239: 192 get a `CodeHash`, 47 are refused |
| The pipeline on the modules of the vectors, on 3 000 generated ones and on 60 000 mutants of both: the `CodeHash`, or the reason for the refusal | 63 239 modules, 11 470 of them deployed, no difference |
| The same on modules built by hand at the edge of each rule, and on 40 000 generated ones whose unreachable code uses operands of unknown type | 44 353 modules, 27 965 of them deployed, no difference |
| Every `call` vector that reaches the engine, and `run` of every deployed module of the vectors and of the 3 000 generated ones, on wasmi and on wazero: the kind of outcome, the value, the gas, the number of keys paid for, the result and the revert data | 3 371 calls, no difference |
| Frame sizes against the operand stack of wasmparser's own validator | equal for every function of the deployed vector modules and of 4 000 generated ones |

The `call` vectors include `CV-STACK-1`, which fills `MaxOperandStackValues` exactly and succeeds, and `CV-STACK-2`, which is one slot above it and faults.

A generated module is valid by construction. It has blocks, loops, branches with and without a value, branch tables, calls, unreachable code and indices on both sides of the one-byte LEB128 limit. A mutant has one to three bytes of such a module or of a vector's module replaced.

## Where wasmi and the Go pipeline differ

The three differences of release 0.1.1, which `main` describes, are closed: each of these modules is refused by a rule of the validator, on both sides, before an engine sees it.

**The same refusal for another reason.** A function that keeps about 65 000 operands on its stack is refused by the frame rule in Go and by wasmi's own limit in Rust.

## Run it

```sh
export ZENO_EXECUTOR=<checkout of the proposal>
export ZENO_DOCS=<directory with wasm-vm/execution-conformance-v1.json and wasm-vm/wasm-gas-table-v1.json of the proposal>

cargo test --release --workspace   # the vectors, the gas table and the frame sizes
./check.sh             # both pipelines, both engines and both runtimes, a few minutes
./check.sh 60000 3000 40000   # the numbers above
```

`check.sh` needs Go, Python 3 and go-zenon at the place the executor's `go.mod` names. It only reads the checkouts. [The workflow](.github/workflows/check.yml) does the same on GitHub.

## Limits

- The checks say that both sides agree on these modules. They do not prove it for every module.
- Nothing here has run in SP1. Both libraries build for targets without a standard library, and give the same bytes on 32 and 64 bits. The cost of the pipeline in a guest is not measured.
- wasmi is pinned at 2.0.6 for the checks: crates.io lists 2.0.0, 2.0.1 and 2.0.2 as yanked. Another version, or another engine, needs the checks again.
- `metering_version = 2` needs its own gas table.

## Licence

Both libraries and the worker are ports of code in zeno-executor, which has no licence file yet. Whatever licence that repository gets applies to the ports as well. The generator, the checks and everything else here may be used under the MIT licence.
