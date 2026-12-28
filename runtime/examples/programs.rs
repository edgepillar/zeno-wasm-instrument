//! Runs programs on wasmi and writes each with how it ended, for
//! `go/programs_test.go` to run it on zeno-executor's engine and compare. A
//! program that returns gives its whole memory, so what an engine computes shows.
//! Every fourth one has a few bytes changed.
//!
//! ```text
//! programs <first program> <number of programs> > <file or pipe>
//! programs <operators, accesses, growth or choices> > <file or pipe>
//! ```
//!
//! The words name the sets of `examples/corpus/grid.rs`.

#[path = "../../examples/corpus/mod.rs"]
mod corpus;

use std::{
    collections::BTreeMap,
    env,
    io::{Write, stdout},
    rc::Rc,
    sync::atomic::{AtomicU64, Ordering},
    thread,
};

use corpus::{
    Random, grid, mutant,
    programs::{edge, program},
};
use zeno_wasm_instrument::derive;
use zeno_wasm_runtime::{
    Observed,
    engine::{self, End},
    sha3,
};

const MAX_RETURN_DATA: u32 = 4096;

fn sized(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend((bytes.len() as u32).to_be_bytes());
    out.extend(bytes);
}

/// A program with something to run it on.
fn random_record(number: u64) -> Vec<u8> {
    let random = &mut Random(!number ^ 0x5255_4E53);
    let whole = program(number);
    let changed = number % 4 == 3;
    // A change mostly leaves nothing to deploy.
    let (module, instrumented) = (0..if changed { 40 } else { 0 })
        .map(|_| mutant(std::slice::from_ref(&whole), random.next()))
        .find_map(|module| Some((derive(&module, engine::accepts).ok()?, module)))
        .map(|(instrumented, module)| (module, instrumented))
        .unwrap_or_else(|| {
            let instrumented = derive(&whole, engine::accepts).expect("a program can be deployed");
            (whole, instrumented)
        });

    let mut frame: Vec<u8> = Vec::new();
    for _ in 0..4 + random.below(12) {
        let value = if random.chance(50) {
            edge(random)
        } else {
            random.next() as i64
        };
        frame.extend(value.to_le_bytes());
    }
    // Keys that a program can meet: a few zeros, and how the frame begins.
    let mut leaves: BTreeMap<[u8; 32], Vec<u8>> = BTreeMap::new();
    for key in (0..4)
        .map(|len| vec![0; len])
        .chain((1..4).map(|len| frame[..len].to_vec()))
    {
        if random.chance(60) {
            let value = (0..random.below(200)).map(|_| random.next() as u8);
            leaves.insert(sha3(&[&[0; 32], &key]), value.collect());
        }
    }
    let budget = match random.below(10) {
        0 | 1 => random.next() % 300_000,
        _ if changed => 300_000,
        _ => 3_000_000,
    };

    record(number, &module, instrumented, &frame, leaves, budget)
}

/// The record of one run: everything it needs, then what came of it.
fn record(
    number: u64,
    module: &[u8],
    instrumented: Vec<u8>,
    frame: &[u8],
    leaves: BTreeMap<[u8; 32], Vec<u8>>,
    budget: u64,
) -> Vec<u8> {
    let mut out = number.to_be_bytes().to_vec();
    sized(&mut out, module);
    sized(&mut out, frame);
    out.extend((leaves.len() as u32).to_be_bytes());
    for (path, value) in &leaves {
        out.extend(path);
        sized(&mut out, value);
    }
    out.extend(budget.to_be_bytes());

    let module = wasmi::Module::new(&engine::engine(), instrumented).unwrap();
    let mut state = Observed::new(Rc::new(leaves));
    let outcome = engine::run(&module, [0; 32], MAX_RETURN_DATA, &mut state, frame, budget)
        .expect("the budget fits");
    // The number is the one of zeno-executor's `OutcomeKind`.
    let (kind, value, data) = match outcome.end {
        End::Returned(blob) => (0, 0, blob),
        End::Refused(value) => (0, value, Vec::new()),
        End::Aborted { code, data } => (1, code.into(), data),
        End::OutOfGas => (2, 0, Vec::new()),
        End::Trapped => (3, 0, Vec::new()),
        End::AbortTooLarge => (4, 0, Vec::new()),
    };
    out.push(kind);
    out.extend(value.to_be_bytes());
    out.extend(outcome.gas_used.to_be_bytes());
    out.extend((outcome.paid.len() as u32).to_be_bytes());
    for path in &outcome.paid {
        out.extend(path);
    }
    out.extend((data.len() as u32).to_be_bytes());
    out.extend(sha3(&[&data]));
    out
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let set = match args[..] {
        ["operators"] => grid::operators(),
        ["accesses"] => grid::accesses(),
        ["growth"] => grid::growth(),
        ["choices"] => grid::choices(),
        _ => Vec::new(),
    };
    let (first, count) = match args[..] {
        [_] if !set.is_empty() => (0, set.len() as u64),
        [first, count] => (first.parse().unwrap(), count.parse().unwrap()),
        _ => panic!("see the head of this file for what to give"),
    };
    let made = |number: u64| match set.get(number as usize) {
        None => random_record(number),
        Some(module) => {
            let instrumented = derive(module, engine::accepts).expect("it can be deployed");
            record(
                number,
                module,
                instrumented,
                &[],
                BTreeMap::new(),
                3_000_000,
            )
        }
    };
    let next = AtomicU64::new(first);
    thread::scope(|scope| {
        for _ in 0..thread::available_parallelism().unwrap().get() {
            scope.spawn(|| {
                loop {
                    let from = next.fetch_add(64, Ordering::Relaxed);
                    if from >= first + count {
                        break;
                    }
                    let mut part = Vec::new();
                    for number in from..(from + 64).min(first + count) {
                        sized(&mut part, &made(number));
                    }
                    stdout().lock().write_all(&part).expect("write the records");
                }
            });
        }
    });
}
