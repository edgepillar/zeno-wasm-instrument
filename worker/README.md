# zeno-wasm-worker

The process that runs contracts, on the Rust [runtime](../runtime/README.md). It takes the place of the Go code of [zeno-executor](https://github.com/Zeno-L2/zeno-executor) 0.1.1 in two roles, and the first frame on its channel, descriptor 3, says which:

- **A simulator for the gateway.** For `zeno_simulate` the gateway starts a process and asks it what an input would do. That is `worker-wasm`, in Go. This program speaks the same protocol, `internal/simipc`, so the released gateway can start it instead without a change.
- **The STF worker of a domain.** It applies batches for a domain worker and keeps the state. zeno-docs decided this boundary in [R13](https://github.com/Zeno-L2/zeno-docs/blob/main/research/proving/R13-stf-worker-boundary.md) and states it in [EXECUTOR.md § 3](https://github.com/Zeno-L2/zeno-docs/blob/main/phase-2/EXECUTOR.md). The executor of 0.1.1 has no such boundary yet. [A branch of it](https://github.com/edgepillar/zeno-executor/blob/stf-worker/docs/stf-worker.md) has, as a prototype.

| File | Holds |
|---|---|
| `src/frame.rs`, `src/channel.rs` | the frames, and a question asked while a contract runs |
| `src/simulate.rs` | the simulator: `internal/simipc/messages.go`, `worker/simulate.go` |
| `src/session.rs` | the batches: every message of R13, one frame group per input |
| `src/roots.rs` | the roots the worker holds: the durable one, and those of batches nobody accepted yet |
| `src/log.rs` | the durable state |

## Batches

The domain worker sends the inputs one by one and learns at once what each did. So it can end the batch wherever its own rules say, and inputs it sent too much leave no trace. Then:

- **Caps are proven.** A contract that withdraws makes the worker ask for the withdrawal caps. It takes the answer only with the momentum's header, whose hash the input's record has, and a proof of each cap against the state root in it (`runtime/src/l1.rs`). A momentum before version 3 proves nothing: its hash does not cover a state root.
- **Roots stay pending** until the domain worker accepts one. That one is durable when the worker answers, and every root not built on it is gone.
- **After a crash** the worker is at the last accepted root, and the domain worker applies the batches after it again, from L1. What a crash can leave at the end of the log is dropped. Damage before the end is not: the worker does not open such a log and ends with status 78, as for a log of another domain or network.

Four things R13 leaves open came up here, and more [on the executor's side](https://github.com/edgepillar/zeno-executor/blob/stf-worker/docs/stf-worker.md#where-the-documents-leave-something-open):

- `Hello` cannot be the first frame. The worker has to know its domain, its network and where its state is, so the domain worker speaks first, with a frame called `Open` here.
- `Accept` needs an answer, or the domain worker does not know when the root is durable.
- A root does not name a batch. A batch that takes back what an earlier one wrote leads to a root that was there before, even to the durable one. So the pending roots are a graph and not a chain. Otherwise accepting a root in between would drop a state that later batches stand on.
- A large state takes a while to load, and whoever watches over the worker ends one that is silent for too long. So it sends an empty `Progress` frame before `Hello` and `Accepted`, after every 8 MiB.

Not here: `PublicOutputs` and the witness file for a guest, the submitter's share of layer-two fees, which the WASM runtime does not have, and a state that is larger than memory.

**Size.** `cargo run --release -p zeno-wasm-worker --example size -- <leaves> <bytes per value> <directory>` measures what a state costs. With 500 000 leaves of 32 bytes on a laptop:

| | This worker | The Go executor |
|---|---|---|
| Memory | 214 MiB | 194 MiB live, before the garbage collector's share |
| Loading it | 4.1 s | 6.3 s |
| Making a batch durable | what the batch wrote | the whole state, 0.5 s per commit |

So the state is in memory in both, and a database can wait until a domain has several million leaves.

## What is compared

- **Batches.** `go/sessions_test.go` is a small domain worker. It takes the [sequences of admitted inputs](../runtime/README.md#what-is-compared), gives each input a momentum of its own with the caps in its state, and lets the Go driver make the batches. The worker has to give the same commitment, bundle and receipts, put together from its frames. On the way batches are given up, cut in two, sent too many inputs, accepted late, and begun on roots that are gone. The process is killed and has to come back at the last accepted root. Values and proofs under any held root have to hold for `common/trie`. When L1 is read wrongly, in any of six ways, the worker has to refuse it.
- **Under an executor.** The [prototype](https://github.com/edgepillar/zeno-executor/blob/stf-worker/docs/stf-worker.md#tests) runs release 0.1.1 with this worker as the child of its domain workers. It follows random chains with contracts, another member's batches, restarts, killed workers and reorgs, and has to end with exactly the batches the Go STF makes. In [this run](https://github.com/edgepillar/zeno-wasm-instrument/actions/runs/52486454678) it did so on 3 200 chains with 402 330 inputs, 2 115 killed workers and 14 210 reorgs, 6 394 of them ahead of an executor that had fallen behind. Twice it had to sync anew first. Two gateways followed half of these chains and gave 2.9 million answers, all of them those of a new gateway over the same files. The executor's own tests of its loop run on it as well, and so does [its test on a live devnet](https://github.com/edgepillar/zeno-wasm-instrument/actions/runs/52486454678/job/162373602756), with two executors and two gateways.
- **Behind the released gateway.** `go/simulator_gateway_test.go` runs two tests of the gateway itself with this program: it starts the process, answers it from an indexed domain, and each preview has to equal the batch of the same input.
- **Against the Go simulator.** `go/simulator_test.go` gives every call and deposit of the sequences to both simulators and compares the questions and the results. In some simulations one question gets no answer, and in some a wrong one: a frame cut short, a field out of its range, the answer to another question. Both have to end alike, with the same exit status. The same goes for 101 first frames, good and bad.
- **The log** is cut at every length and changed in every byte, and no change goes unnoticed (`tests/log.rs`). `durable.py` watches the system calls of nine steps on Linux. What a step wrote has to be on the disk before the step says that it is done, and so has the name of a new file. Without `durable.py`, taking out every `fsync` went unnoticed. A log that is opened gets its last entry written again and is synced, because the process before may have ended between a write and its sync, or its sync may have failed. Without that, such an entry was taken for durable, and a power loss after the next one left a log that did not open, or an earlier state than the executor knew. Random chains of the prototype found the missing sync, and a review that a sync alone is not enough.
- **What takes megabytes to happen**, a log written anew and a runtime given up for a new one, happens all the time in a second pass of the same tests. `ZENO_TEST_COMPACT_ABOVE` and `ZENO_TEST_MAX_COMPILED` lower the two limits, and cannot raise them. The executor starts the worker with an empty environment.
- The graph of roots is compared with a list of whole states (`tests/roots.rs`).

`./check.sh` at the root of the repository runs the comparisons with the driver, the gateway and the Go simulator, and [another workflow](../.github/workflows/executor.yml) runs the executor. For the first three, [this run](https://github.com/edgepillar/zeno-wasm-instrument/actions/runs/52083180011) on GitHub, at `7963748`, found no difference:

| Comparison | Size |
|---|---|
| Batches through the worker | 53 445 batches of 628 168 inputs, 15 418 L1 reads and 4 070 wrong ones, 34 954 accepted roots, 5 478 restarts, 147 997 proofs |
| Simulations | 242 241 with 429 592 questions, 7 270 of them without an answer and 4 537 with a wrong one |

## Differences to the Go simulator

- Go asks for the lengths behind a storage quota in the order of the contract's writes, this program in the order of the paths. No result depends on it.
- The text of a `Failed` message is another one.
- `Config` carries a memory limit for Go's garbage collector. Rust has none, so the limit is only checked. The gateway limits the memory of the process itself.
- wasmi keeps all code it compiled until its engine goes. After 16 MiB of code, about 100 MiB of memory in the worst module measured, the program starts with a new engine.
- Nobody has reviewed this program, so it refuses the network `mainnet`.
