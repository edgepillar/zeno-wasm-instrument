//! Moves the anchor in every way there is and says after each when it is done.
//! `worker/durable.py` watches what this asks of the system until then.
//!
//! ```text
//! durable <empty directory>
//! ```

use std::{env, fs::OpenOptions, io::Write, iter, path::Path};

use zeno_wasm_runtime::{Writes, sha3};
use zeno_wasm_worker::log::Log;

fn done(what: &str) {
    println!("done: {what}");
}

fn main() {
    let directory = env::args().nth(1).expect("an empty directory");
    let directory = Path::new(&directory);
    let open = || Log::open(directory, 7, "testnet", || {}).expect("the log opens");

    let (mut log, contents) = open();
    done("a new log");
    let mut state = contents.state;
    let mut append = |log: &mut Log, n: u8| {
        let write = (sha3(&[&[n]]), Some(vec![n; 5000]));
        let root = state.apply(std::slice::from_ref(&write)).unwrap();
        log.append(&root, &Writes::from([write]), &[]).unwrap();
        done("an entry");
        state.clone()
    };
    append(&mut log, 1);
    append(&mut log, 2);
    drop(log);
    // The process before may have ended without the last sync.
    drop(open());
    done("a log opened again");

    // What a crash can leave.
    let mut file = OpenOptions::new()
        .append(true)
        .open(directory.join("state.log"))
        .unwrap();
    file.write_all(&[0; 5000]).unwrap();
    file.sync_all().unwrap();
    drop(file);
    let (mut log, contents) = open();
    assert_eq!(contents.dropped, 5000);
    done("a log with a loose end");
    append(&mut log, 3);
    let state = append(&mut log, 4);

    log.compact(&state, iter::empty(), || {}).unwrap();
    done("a log written anew");
    append(&mut log, 5);
}
