//! Writes encodings at the edge of what a decoder takes, one JSON object a line,
//! each with whether this crate accepts it. `go/encodings_test.go` asks the
//! decoders of zeno-executor and compares.
//!
//! ```text
//! encodings <first> <number of encodings> > <file or pipe>
//! ```

#[path = "../../examples/corpus/mod.rs"]
mod corpus;

use std::{
    collections::BTreeMap,
    env,
    fmt::Write as _,
    io::{BufWriter, Write, stdout},
};

use corpus::Random;
use zeno_wasm_runtime::{
    Admitted, Bounds, Commitment, Context, Event, ExecutionResult, Flow, Held, Message, Record,
    RuntimeConfig, Target, Witness, in_list, list_proofs, sha3,
};

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut text, byte| {
        let _ = write!(text, "{byte:02x}");
        text
    })
}

/// The bound, one next to it, or something below.
fn near(random: &mut Random, bound: usize) -> usize {
    match random.below(8) {
        0..=2 => bound,
        3 => bound + 1,
        4 => bound.saturating_sub(1),
        _ => random.below(bound + 1),
    }
}

fn bytes(random: &mut Random, len: usize) -> Vec<u8> {
    let first = random.next() as u8;
    (0..len).map(|at| first.wrapping_add(at as u8)).collect()
}

fn hash(random: &mut Random) -> [u8; 32] {
    sha3(&[&random.next().to_be_bytes()])
}

fn asset(random: &mut Random) -> [u8; 32] {
    let mut asset = [0; 32];
    asset[31] = random.below(30) as u8;
    if random.chance(2) {
        asset[21] = 1;
    }
    asset
}

/// Sorted without a pair that is equal, except now and then.
fn order<T: Clone, K: Ord>(random: &mut Random, list: &mut Vec<T>, key: impl Fn(&T) -> K) {
    list.sort_by_key(&key);
    if random.chance(95) {
        list.dedup_by_key(|item| key(item));
    } else if list.len() > 1 {
        let at = random.below(list.len() - 1);
        if random.chance(50) {
            list.swap(at, at + 1);
        } else {
            list[at + 1] = list[at].clone();
        }
    }
}

/// Bounds small enough to reach.
fn small(random: &mut Random) -> RuntimeConfig {
    RuntimeConfig {
        max_call_payload: random.below(60) as u32,
        max_input_gas: random.below(60) as u64 + [0, 0, 16_000, 48_000][random.below(4)],
        max_return_data: random.below(60) as u32,
        max_execution_result: random.below(300) as u32,
        max_state_value_size: random.below(80) as u32,
        max_events_per_execution: random.below(4) as u16,
        max_event_data_size: random.below(40) as u32,
        max_topics_per_event: random.below(4) as u8,
        max_outbox_per_execution: random.below(4) as u16,
        max_chunked_payload: random.below(80) as u32,
        storage_fees: 0,
    }
}

fn record(random: &mut Random, config: &RuntimeConfig, index: u64, full: bool) -> Record {
    let mut input = bytes(random, 33);
    let mut chunks = None;
    if !full {
        // As many records as a bundle may have, or a few more, with nothing in
        // them to refuse.
        input[0] = 0;
    } else if random.chance(30) {
        input[0] = 8;
        let total = near(random, config.max_chunked_payload as usize);
        let len = if random.chance(5) {
            near(random, total)
        } else {
            total
        };
        input.extend(bytes(random, 32 + 8 + 32));
        input.extend((total as u64).to_be_bytes());
        input.extend(bytes(random, 32));
        if random.chance(3) {
            input.pop();
        }
        chunks = Some(bytes(random, len));
    } else {
        let len = near(random, 141 + config.max_call_payload as usize);
        input = bytes(random, len);
        if input.first() == Some(&8) {
            input[0] = 0;
        }
    }
    let mut witnesses = Vec::new();
    let mut result = 0;
    if full {
        // The three bounds of a whole record: how many witnesses, how many bytes
        // in their values, and the result.
        let own = usize::from(config.max_outbox_per_execution) + 1;
        let writes = (config.max_execution_result as usize).saturating_sub(58) / 36;
        let most = (config.max_input_gas / 16_000) as usize + 5 + own + writes;
        let count = near(random, most);
        let mut left = 32 * (config.max_input_gas / 10) as usize + 113 + 32 * own;
        let values = random.chance(50);
        for _ in 0..count {
            let size = config.max_state_value_size as usize;
            let held = match random.below(3) {
                _ if values => {
                    // All of the bytes there may be, and now and then one more.
                    let len = if left <= size {
                        near(random, left)
                    } else {
                        size
                    };
                    left = left.saturating_sub(len);
                    Held::Value(bytes(random, len))
                }
                0 => Held::Absent,
                1 if random.chance(20) => {
                    let len = near(random, size);
                    Held::Value(bytes(random, len))
                }
                _ => Held::Digest {
                    len: if random.chance(20) {
                        near(random, size)
                    } else {
                        0
                    } as u32,
                    hash: hash(random),
                },
            };
            let proof = if random.chance(3) {
                near(random, 8293)
            } else {
                random.below(40)
            };
            witnesses.push(Witness {
                path: hash(random),
                held,
                proof: bytes(random, proof),
            });
        }
        order(random, &mut witnesses, |witness| witness.path);
        result = near(random, config.max_execution_result as usize);
    }
    Record {
        input_index: index,
        input,
        witnesses,
        result: bytes(random, result),
        chunks,
    }
}

fn bundle(random: &mut Random, config: &RuntimeConfig) -> Vec<u8> {
    let full = random.chance(90);
    let count = if full {
        1 + random.below(3)
    } else {
        62 + random.below(5)
    };
    let mut records: Vec<Record> = (0..count)
        .map(|index| record(random, config, 5 + index as u64, full))
        .collect();
    order(random, &mut records, |record| record.input_index);
    records.iter().flat_map(Record::encode).collect()
}

fn result(random: &mut Random, config: &RuntimeConfig) -> Vec<u8> {
    let index = random.next();
    let number = |random: &mut Random, at: usize| at as u32 + u32::from(random.chance(1));
    let mut writes: Vec<([u8; 32], Option<Vec<u8>>)> = (0..random.below(4))
        .map(|_| {
            let len = near(random, config.max_state_value_size as usize);
            (hash(random), random.chance(70).then(|| bytes(random, len)))
        })
        .collect();
    order(random, &mut writes, |(path, _)| *path);
    let events = (0..near(random, config.max_events_per_execution.into()))
        .map(|at| {
            let topics = near(random, config.max_topics_per_event.into());
            let len = near(random, config.max_event_data_size as usize);
            Event {
                contract: hash(random),
                input_index: index ^ u64::from(random.chance(1)),
                index: number(random, at),
                topics: (0..topics).map(|_| hash(random)).collect(),
                data: bytes(random, len),
            }
        })
        .collect();
    let outbox = (0..near(random, usize::from(config.max_outbox_per_execution) + 1))
        .map(|at| {
            let (asset, amount) = (asset(random), hash(random));
            let target = match random.below(3) {
                0 => Target::Delivery {
                    contract: hash(random),
                },
                1 => Target::Withdrawal {
                    recipient: [4; 20],
                    asset,
                    amount,
                },
                _ => Target::Burn { asset, amount },
            };
            let payload = match target {
                Target::Delivery { .. } if random.chance(3) => near(random, 8192),
                Target::Delivery { .. } => random.below(40),
                _ => usize::from(random.chance(2)),
            };
            Message {
                source: hash(random),
                input_index: index ^ u64::from(random.chance(1)),
                index: number(random, at),
                target,
                payload: bytes(random, payload),
            }
        })
        .collect();
    let returned = near(random, config.max_return_data as usize);
    ExecutionResult {
        input_index: index,
        roots: [hash(random), hash(random)],
        writes,
        events,
        outbox,
        return_data: bytes(random, returned),
        claimed: hash(random),
    }
    .encode()
}

fn commitment(random: &mut Random) -> Vec<u8> {
    let count = [0, 1, 2, 3, 16, 17][random.below(6)];
    let mut flows: Vec<Flow> = (0..count)
        .map(|at| {
            let mut flow = Flow {
                asset: asset(random),
                deposited: hash(random),
                withdrawn: hash(random),
            };
            if count > 3 {
                flow.asset = [0; 32];
                flow.asset[31] = at;
            }
            if random.chance(20) {
                flow.deposited = [0; 32];
            }
            if random.chance(20) {
                flow.withdrawn = [0; 32];
            }
            flow
        })
        .collect();
    order(random, &mut flows, |flow| flow.asset);
    Commitment {
        domain: random.next() as u32,
        batch: random.next(),
        first_input: random.next(),
        last_input: random.next(),
        state_before: hash(random),
        state_after: hash(random),
        receipts: hash(random),
        outbox: hash(random),
        bundle: hash(random),
        executor: [6; 20],
        flows,
        fees: hash(random),
    }
    .encode()
}

/// Each bound at its lowest or its highest, or one past it.
fn runtime_config(random: &mut Random) -> Vec<u8> {
    let mut between = |most: u64| match random.below(24) {
        0 => 0,
        1 => most + 1,
        2..=8 => 1,
        9..=15 => most,
        _ => 1 + random.next() % most,
    };
    let size = 1 << 20;
    let max_execution_result = between(size) as u32;
    RuntimeConfig {
        max_call_payload: between(15 << 10) as u32,
        max_input_gas: between(i64::MAX as u64 - 1),
        max_return_data: between(u64::from(max_execution_result.max(1))) as u32,
        max_execution_result,
        max_state_value_size: between(size) as u32,
        max_events_per_execution: between(u16::MAX.into()) as u16,
        max_event_data_size: between(size) as u32,
        max_topics_per_event: between(u8::MAX.into()) as u8,
        max_outbox_per_execution: between(255) as u16,
        max_chunked_payload: between(size) as u32,
        storage_fees: between(1) as u8,
    }
    .encode()
}

fn input(random: &mut Random, config: &RuntimeConfig) -> Vec<u8> {
    let kind = [0, 0, 1, 7, 7, 8, 8, 2, 9][random.below(9)];
    let mut out = vec![kind];
    out.extend(hash(random));
    match kind {
        0 | 1 => {
            out.extend(hash(random));
            out.extend(random.next().to_be_bytes());
            out.extend(asset(random));
            out.extend(hash(random));
            if kind == 0 {
                let len = near(random, config.max_call_payload as usize);
                out.extend((len as u32).to_be_bytes());
                out.extend(bytes(random, len));
            }
        }
        7 => {
            out.extend(hash(random));
            out.extend((random.below(3) as u64).to_be_bytes());
        }
        8 => {
            out.extend(hash(random));
            out.extend(random.next().to_be_bytes());
            out.extend(hash(random));
            let total = near(random, config.max_chunked_payload as usize);
            out.extend((total as u64).to_be_bytes());
            out.extend(hash(random));
        }
        _ => {
            let len = random.below(40);
            out.extend(bytes(random, len));
        }
    }
    out
}

/// The canonical part of an input L1 admitted.
fn canonical(payload: &[u8], config: &RuntimeConfig) -> Option<Vec<u8>> {
    let admitted = Admitted {
        context: Context {
            input_index: 0,
            momentum_height: 0,
            momentum_time: 0,
            momentum_hash: [0; 32],
            sender: [0; 20],
            config: *config,
            source_data: Vec::new(),
        },
        payload: payload.to_vec(),
        ordinal: 0,
        used_plasma: 0,
        fee: [0; 32],
        caps: BTreeMap::new(),
    };
    admitted.record().ok().map(|record| record.input)
}

/// A byte changed, or a few gone or added.
fn alter(random: &mut Random, bytes: &mut Vec<u8>) {
    let at = random.below(bytes.len().max(1));
    match random.below(4) {
        _ if bytes.is_empty() => bytes.push(0),
        0 => bytes.truncate(at),
        1 => bytes.push(random.next() as u8),
        // The lengths and the kinds have small numbers.
        2 => bytes[at] = random.below(10) as u8,
        _ => bytes[at] ^= 1 << random.below(8),
    }
}

fn main() {
    let args: Vec<u64> = (env::args().skip(1))
        .map(|arg| arg.parse().expect("a number"))
        .collect();
    let [first, count] = args[..] else {
        eprintln!("encodings <first> <number of encodings>");
        std::process::exit(2);
    };
    let mut out = BufWriter::with_capacity(1 << 20, stdout().lock());
    let mut counts = BTreeMap::new();
    for seed in first..first + count {
        let random = &mut Random(seed);
        let config = small(random);
        let kinds = [
            "bundle",
            "bundle",
            "result",
            "commitment",
            "config",
            "input",
            "list",
        ];
        let kind = kinds[random.below(kinds.len())];
        let (mut root, mut element) = ([0; 32], Vec::new());
        let mut encoding = match kind {
            "bundle" => bundle(random, &config),
            "result" => result(random, &config),
            "commitment" => commitment(random),
            "config" => runtime_config(random),
            "input" => input(random, &config),
            _ => {
                let elements: Vec<Vec<u8>> = (0..1 + random.below(9))
                    .map(|at| vec![at as u8; at])
                    .collect();
                let at = random.below(elements.len());
                let (all, proofs) = list_proofs(&elements);
                (root, element) = (all, elements[at].clone());
                let mut proof = proofs[at].clone();
                if random.chance(10) {
                    // Deeper than Settlement follows, or just as deep.
                    let steps = 21 + random.below(3);
                    proof = (steps as u32).to_be_bytes().to_vec();
                    root = sha3(&[&[0], &element]);
                    for _ in 0..steps {
                        proof.push(1);
                        proof.extend([9; 32]);
                        root = sha3(&[&[1], &root, &[9; 32]]);
                    }
                }
                if random.chance(10) {
                    // One more step, on a side that may not be one.
                    let steps = (proof.len() - 4) / 33 + 1;
                    proof[..4].copy_from_slice(&(steps as u32).to_be_bytes());
                    proof.push(random.below(4) as u8);
                    proof.extend(hash(random));
                }
                proof
            }
        };
        if random.chance(20) {
            alter(random, &mut encoding);
        }
        let again: Option<Vec<u8>> = match kind {
            "bundle" => (Bounds::of(&config).decode(&encoding).ok())
                .map(|records| records.iter().flat_map(Record::encode).collect()),
            "result" => {
                (ExecutionResult::decode(&encoding, &config).ok()).map(|result| result.encode())
            }
            "commitment" => {
                (Commitment::decode(&encoding).ok()).map(|commitment| commitment.encode())
            }
            "config" => (RuntimeConfig::decode(&encoding).ok()).map(|config| config.encode()),
            "input" => canonical(&encoding, &config),
            _ => in_list(&root, &element, &encoding).then(|| encoding.clone()),
        };
        // What a kind the domain does not serve carries is no part of the input.
        if let Some(again) = &again {
            let short = kind == "input" && ![0, 1, 7, 8].contains(&encoding[0]);
            assert_eq!(
                again[..],
                encoding[..if short { 33 } else { encoding.len() }]
            );
        }
        let accepts = again.is_some();
        *counts.entry((kind, accepts)).or_insert(0) += 1;
        let bounds = [
            config.max_call_payload.into(),
            config.max_input_gas,
            config.max_return_data.into(),
            config.max_execution_result.into(),
            config.max_state_value_size.into(),
            config.max_events_per_execution.into(),
            config.max_event_data_size.into(),
            config.max_topics_per_event.into(),
            config.max_outbox_per_execution.into(),
            config.max_chunked_payload.into(),
            u64::from(config.storage_fees),
        ];
        writeln!(
            out,
            "{{\"kind\":\"{kind}\",\"config\":{bounds:?},\"bytes\":\"{}\",\"root\":\"{}\",\"element\":\"{}\",\"accepts\":{accepts}}}",
            hex(&encoding),
            hex(&root),
            hex(&element),
        )
        .expect("write an encoding");
    }
    out.flush().expect("write the encodings");
    eprintln!("{count} encodings: {counts:?}");
}
