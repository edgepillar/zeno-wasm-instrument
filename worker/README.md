# zeno-wasm-worker

A simulator for the gateway of [zeno-executor](https://github.com/Zeno-L2/zeno-executor) 0.1.1 that runs contracts on the Rust [runtime](../runtime/README.md).

For `zeno_simulate` the gateway starts a process and asks it what an input would do. Until now that is `worker-wasm`, in Go. This program speaks the same protocol, `internal/simipc`, on the same descriptor, so the released gateway can start it in the place of `worker-wasm` without a change. The design of the Rust STF worker ([EXECUTOR.md § 3](https://github.com/Zeno-L2/zeno-docs/blob/main/phase-2/EXECUTOR.md)) keeps this protocol for its simulate mode. The other mode, in which the worker applies batches, is not here.

State, code and withdrawal caps stay with the gateway. The program asks for one at a time and keeps nothing on disk.

| File | Follows |
|---|---|
| `src/frame.rs` | `internal/simipc/frame.go` |
| `src/simulate.rs` | `internal/simipc/messages.go`, `worker/simulate.go` |

## What is compared

- **Behind the released gateway.** `go/simulator_gateway_test.go` runs two tests of the gateway itself with this program: it starts the process, answers it from an indexed domain, and each preview has to equal the batch of the same input.
- **Against the Go simulator.** `go/simulator_test.go` gives every call and deposit of the [sequences](../runtime/README.md#what-is-compared) to both simulators and compares the questions and the results. In some simulations one question gets no answer, and in some a wrong one: a frame cut short, a field out of its range, the answer to another question. Both have to end alike, with the same exit status.
- **The configuration.** 101 first frames, good and bad, with the same comparison.

`./check.sh` at the root of the repository runs all three.

## Differences

- Go asks for the lengths behind a storage quota in the order of the contract's writes, this program in the order of the paths. No result depends on it.
- The text of a `Failed` message is another one.
- `Config` carries a memory limit for Go's garbage collector. Rust has none, so the limit is only checked. The gateway limits the memory of the process itself.
- wasmi keeps all code it compiled until its engine goes. After 16 MiB of code, about 100 MiB of memory in the worst module measured, the program starts with a new engine.
- Nobody has reviewed this program, so it refuses the network `mainnet`.
