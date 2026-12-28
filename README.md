# zeno-wasm-instrument

The module validator and the instrumenter of [zeno-executor](https://github.com/Zeno-L2/zeno-executor) in Rust, with the checks that compare them with the Go code byte for byte.

[`runtime/`](runtime/README.md) is the next layer on top of it: what the executor does with a whole input, from its encoding to its receipt, and with a batch of them, whether it has the whole state or only the proofs in a bundle. [`worker/`](worker/README.md) is the process around it: a simulator for the released gateway, and a worker that applies batches for a domain worker, with a durable state. [A prototype of the executor](https://github.com/edgepillar/zeno-executor/blob/stf-worker/docs/stf-worker.md) runs on it.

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

Everything below is against zeno-executor `f229340` (tag `zeno-exec-v0.1.1`) and the artifacts of zeno-docs `dfd12b8`, with wasmi 2.0.6 as the engine under the configuration of R14 § 1. The counts are from [this run](https://github.com/edgepillar/zeno-wasm-instrument/actions/runs/51933370197) on GitHub, at `b5cd086`. The library has got `Shape` since and has not changed otherwise.

| Check | Result |
|---|---|
| `CodeHash` of every module in `execution-conformance-v1.json`, or its refusal | all 233: 189 get a `CodeHash`, 44 are refused |
| The pipeline on the modules of the vectors, on 20 000 generated ones and on 1 500 000 mutants of both: the `CodeHash`, or the reason for the refusal | 1 520 233 modules, 204 258 of them deployed, no difference |
| The same on modules built by hand at the edge of each rule, and on 500 000 generated ones whose unreachable code uses operands of unknown type | 504 347 modules, 335 735 of them deployed, no difference |
| Every `call` vector that reaches the engine, run on wasmi and on wazero: the kind of outcome, the value, the gas, the number of keys paid for, the result and the revert data | 179 calls, no difference |
| `run` of every deployed module of the vectors and of the 20 000 generated ones, compared the same way | 20 189 calls, 5 262 of them return a value, no difference |
| Frame sizes against the operand stack of wasmparser's own validator | equal for every function of the deployed vector modules and of 4 000 generated ones |

The `call` vectors include `CV-STACK-1`, which fills `MaxOperandStackValues` exactly and succeeds, and `CV-STACK-2`, which is one slot above it and faults.

A generated module is valid by construction. It has blocks, loops, branches with and without a value, branch tables, calls, unreachable code and indices on both sides of the one-byte LEB128 limit. A mutant has one to three bytes of such a module or of a vector's module replaced.

### What the engines compute

A module of the table above mostly traps at its first load. These run to their end, and a module that returns gives its whole memory. Each side instruments with its own pipeline.

| Check | Result |
|---|---|
| Every integer operator on every pair of 36 edge values. Each operand is just computed, in a local or a constant, and the result is stored, tested, branched on or selected by | 8 361 modules with 3 762 153 results, no difference |
| Every load and store at 22 addresses around the end of the page and of the address space, under 7 offsets | 5 852 modules, no difference |
| `memory.grow` twice under 17 declared limits | 4 896 modules, no difference |
| `br_table` and `call_indirect` with indices on both sides of their ends | 1 728 modules, no difference |
| Random programs with calls, loops, memory, globals and host functions. In every fourth one to three bytes are changed | 64 000 000 programs, 55 005 002 of them return, no difference |

The first four are in [this run](https://github.com/edgepillar/zeno-wasm-instrument/actions/runs/52355791431), the programs in [two](https://github.com/edgepillar/zeno-wasm-instrument/actions/runs/52342241708) [others](https://github.com/edgepillar/zeno-wasm-instrument/actions/runs/52352810753). `./programs.sh` runs more of them.

wasmi has a line of a table for most ways to translate an operator. To see whether these modules notice an error, I made one in a copy of wasmi: in one such line (7 tried) or in one operator at one edge (18 tried). Some modules ended in another way each time but one, and that one was in a function wasmi does not call.

## Where wasmi and the Go pipeline differ

**wasmi accepts more: one case, closed here.** Go refuses a `br_table` whose labels have different types, as Core 1.0 wants. wasmi accepts it where the code is unreachable, because its validator follows a later rule:

```text
block (result i32)
  block (result i64)
    unreachable
    br_table 0 1
  end
  i32.wrap_i64
end
i64.extend_i32_s
```

`derive` checks this itself. Without the check, 165 463 of the 500 000 generated modules in the third row would deploy in Rust and not in Go. (The run prints 165 573 `EngineCompile` for that row. The other 110 are modules built by hand.)

**wasmi accepts less: two cases, open.** Go deploys these and wasmi refuses them, by limits of its validator that no rule of the executor covers. A check in Rust cannot help, so they need a deploy rule in Go, or another engine.

| Module | Smallest one found |
|---|---|
| A `br_table` with more than 131 072 targets | 131 139 bytes |
| Imports and exports that add up to 999 999 or more, where a function counts 2 plus its parameters and results, and anything else 1. The two exports the instrumenter adds count too | 6 938 bytes: one function with 1 000 parameters under 997 names |

`check.sh` runs both modules on both sides and fails when one of them ends another way. All other limits of wasmparser 0.228.0 and of wasmi's translator lie outside what the executor's caps let through.

**The same refusal for another reason.** A function that keeps about 65 000 operands on its stack is refused by the frame rule in Go and by wasmi's own limit in Rust.

## Run it

```sh
export ZENO_DOCS=<checkout of zeno-docs>
export ZENO_EXECUTOR=<checkout of zeno-executor at f229340>

cargo test --release --workspace   # the published hashes and vectors, the gas table, the frame sizes
./check.sh             # both pipelines, both engines and both runtimes, a few minutes
./check.sh 1500000 20000 500000   # the numbers of the first table
./programs.sh 1000000 100000      # programs 1 000 000 to 1 099 999
```

`check.sh` needs Go, Python 3 and go-zenon at the place the executor's `go.mod` names. It only reads the checkouts. [The workflow](.github/workflows/check.yml) does the same on GitHub.

## Limits

- The checks say that both sides agree on these modules. They do not prove it for every module.
- Nothing here has run in SP1. Both libraries build for targets without a standard library, and give the same bytes on 32 and 64 bits. The cost of the pipeline in a guest is not measured.
- wasmi is pinned at 2.0.6 for the checks: crates.io lists 2.0.0, 2.0.1 and 2.0.2 as yanked. Another version, or another engine, needs the checks again.
- `metering_version = 2` needs its own gas table.

## Licence

Both libraries and the worker are ports of code in zeno-executor, which has no licence file yet. Whatever licence that repository gets applies to the ports as well. The generator, the checks and everything else here may be used under the MIT licence.
