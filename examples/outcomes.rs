//! Writes what the pipeline makes of every module of a corpus, 33 bytes a
//! module: the reason it is refused for or 0, then its `CodeHash`.
//! `go/outcomes_test.go` writes the same file from zeno-executor.
//!
//! ```text
//! outcomes bases <execution-conformance-v1.json> <generated> <bases file>
//! outcomes edges <with unknown operands> <bases file>
//! outcomes refused-by-wasmi <bases file>
//! outcomes run <bases file> <mutants> <outcomes file>
//! outcomes compare <bases file> <outcomes of Rust> <outcomes of Go>
//! outcomes refused <outcomes of Rust> <outcomes of Go>
//! ```

#[path = "corpus/mod.rs"]
mod corpus;
#[path = "engine/mod.rs"]
mod engine;

use std::{collections::BTreeMap, env, fs, process::exit, thread};

use corpus::read_bases;
use sha3::{Digest, Sha3_256};
use zeno_wasm_instrument::{Reject, derive};

const RECORD: usize = 33;

fn write_bases(modules: impl Iterator<Item = Vec<u8>>, path: &str) {
    let mut file = Vec::new();
    for module in modules {
        file.extend((module.len() as u32).to_be_bytes());
        file.extend(module);
    }
    fs::write(path, file).expect("write the bases");
}

fn module(bases: &[Vec<u8>], index: usize) -> Vec<u8> {
    match bases.get(index) {
        Some(base) => base.clone(),
        None => corpus::mutant(bases, index as u64),
    }
}

fn record(module: &[u8]) -> [u8; RECORD] {
    let mut record = [0; RECORD];
    match derive(module, engine::accepts) {
        Ok(out) => record[1..].copy_from_slice(&Sha3_256::digest(&out)),
        Err(reason) => {
            record[0] = 1 + Reject::ALL
                .iter()
                .position(|(known, _)| *known == reason)
                .unwrap() as u8;
        }
    }
    record
}

fn name(code: u8) -> &'static str {
    match code {
        0 => "deployed",
        _ => Reject::ALL
            .get(usize::from(code) - 1)
            .map_or("a reason not in the list", |(_, name)| name),
    }
}

/// Whether every module is refused by the engine in Rust and deployed in Go.
fn refused(rust: &str, go: &str) {
    let (rust, go) = (fs::read(rust).unwrap(), fs::read(go).unwrap());
    assert!(!rust.is_empty() && rust.len() == go.len());
    let mut as_known = true;
    for (left, right) in rust.chunks(RECORD).zip(go.chunks(RECORD)) {
        let (left, right) = (name(left[0]), name(right[0]));
        println!("refused by wasmi: Rust {left}, Go {right}");
        as_known &= (left, right) == ("EngineCompile", "deployed");
    }
    if !as_known {
        println!("the two known differences are not what the README says any more");
    }
    exit(i32::from(!as_known));
}

fn run(bases: &str, mutants: usize, out: &str) {
    let bases = &read_bases(bases);
    let total = bases.len() + mutants;
    let threads = thread::available_parallelism().unwrap().get();
    let mut records = vec![0; total * RECORD];
    let chunk = total.div_ceil(threads * 16);
    let work = std::sync::Mutex::new(records.chunks_mut(chunk * RECORD).enumerate());
    thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                loop {
                    let Some((part, records)) = work.lock().unwrap().next() else {
                        break;
                    };
                    for (offset, slot) in records.chunks_mut(RECORD).enumerate() {
                        slot.copy_from_slice(&record(&module(bases, part * chunk + offset)));
                    }
                }
            });
        }
    });
    fs::write(out, records).expect("write the outcomes");
}

fn compare(bases: &str, rust: &str, go: &str) {
    let bases = read_bases(bases);
    let (rust, go) = (fs::read(rust).unwrap(), fs::read(go).unwrap());
    assert_eq!(
        rust.len(),
        go.len(),
        "the files hold different numbers of modules"
    );
    let mut counts = BTreeMap::new();
    let mut different = 0;
    for (index, (left, right)) in rust.chunks(RECORD).zip(go.chunks(RECORD)).enumerate() {
        *counts.entry(name(left[0])).or_insert(0u64) += 1;
        if left != right {
            different += 1;
            if different <= 20 {
                let hex: String = module(&bases, index)
                    .iter()
                    .take(400)
                    .map(|b| format!("{b:02x}"))
                    .collect();
                println!(
                    "{index}: Rust {} {:02x?}, Go {} {:02x?}\n  {hex}",
                    name(left[0]),
                    &left[1..9],
                    name(right[0]),
                    &right[1..9]
                );
            }
        }
    }
    println!(
        "{} modules, {} of them bases; {different} different",
        rust.len() / RECORD,
        bases.len()
    );
    for (name, count) in &counts {
        println!("{count:>10} {name}");
    }
    let never: Vec<_> = Reject::ALL
        .iter()
        .filter(|(_, name)| !counts.contains_key(name))
        .map(|(_, name)| *name)
        .collect();
    println!("never reached: {}", never.join(" "));
    exit(i32::from(different != 0));
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["bases", vectors, generated, out] => {
            let vectors = corpus::vector_modules(&fs::read(vectors).expect("read the vectors"));
            let generated = (0..generated.parse().unwrap()).map(corpus::generated);
            let modules = vectors.into_iter().map(|(module, _)| module);
            write_bases(modules.chain(generated), out);
        }
        ["edges", unknown, out] => {
            let unknown = (0..unknown.parse().unwrap()).map(corpus::unknown);
            write_bases(corpus::edges().into_iter().chain(unknown), out);
        }
        ["refused-by-wasmi", out] => write_bases(corpus::refused_by_wasmi().into_iter(), out),
        ["run", bases, mutants, out] => run(bases, mutants.parse().unwrap(), out),
        ["compare", bases, rust, go] => compare(bases, rust, go),
        ["refused", rust, go] => refused(rust, go),
        _ => {
            eprintln!("see the head of examples/outcomes.rs for the commands");
            exit(2);
        }
    }
}
