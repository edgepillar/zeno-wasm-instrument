//! What a state of a given size costs: `size <leaves> <bytes per value> <directory>`.
//! Prints the memory and the time for the first load, a move of the anchor by a batch
//! of 64 inputs with 16 writes each, a new log and a second load.

use std::{env, path::Path, process::Command, time::Instant};

use zeno_wasm_runtime::{Hash, Store, sha3};
use zeno_wasm_worker::log::Log;

/// The memory this process holds, in MiB.
fn memory() -> u64 {
    let id = std::process::id().to_string();
    let out = Command::new("ps").args(["-o", "rss=", "-p", &id]).output();
    let text = String::from_utf8(out.expect("ps runs").stdout).expect("a number");
    text.trim().parse::<u64>().expect("a number") / 1024
}

fn leaf(n: u32, size: usize) -> (Hash, Option<Vec<u8>>) {
    (sha3(&[&n.to_be_bytes()]), Some(vec![n as u8; size]))
}

fn main() {
    let arguments: Vec<String> = env::args().collect();
    let [_, leaves, size, directory] = &arguments[..] else {
        panic!("size <leaves> <bytes per value> <directory>");
    };
    let (leaves, size) = (leaves.parse().unwrap(), size.parse().unwrap());
    let directory = Path::new(directory);
    let open = || Log::open(directory, 7, "testnet", || {}).unwrap();

    let start = Instant::now();
    let (mut log, _) = open();
    let mut state = Store::default();
    let mut slowest = 0.0f64;
    for from in (0..leaves).step_by(1024) {
        let writes: Vec<_> = (from..(from + 1024).min(leaves))
            .map(|n| leaf(n, size))
            .collect();
        let step = Instant::now();
        let root = state.apply(&writes).unwrap();
        log.append(&root, &writes.into_iter().collect(), &[])
            .unwrap();
        slowest = slowest.max(step.elapsed().as_secs_f64());
    }
    println!("built in {:.1?}, {} MiB", start.elapsed(), memory());

    let mut took = Vec::new();
    for round in 0..20u32 {
        let writes: Vec<_> = (0..1024)
            .map(|n| leaf((n * 7919 + round * 104_729) % leaves, size + 1))
            .collect();
        let step = Instant::now();
        let root = state.apply(&writes).unwrap();
        log.append(&root, &writes.into_iter().collect(), &[])
            .unwrap();
        took.push(step.elapsed().as_secs_f64() * 1e3);
    }
    took.sort_by(f64::total_cmp);
    println!("a batch: {:.1} ms, at most {:.1} ms", took[10], took[19]);

    let step = Instant::now();
    log.compact(&state, [].iter(), || {}).unwrap();
    println!("written anew in {:.1?}, {} MiB", step.elapsed(), memory());
    let length = std::fs::metadata(directory.join("state.log"))
        .unwrap()
        .len();
    drop((log, state));

    let step = Instant::now();
    let (_log, contents) = open();
    println!("loaded {} MiB in {:.1?}", length >> 20, step.elapsed());
    drop(contents);
}
