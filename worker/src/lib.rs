//! The process that runs contracts: for the gateway of zeno-executor one input at a
//! time (`simulate`), for a domain worker in batches (`session`).

pub mod channel;
pub mod frame;
pub mod log;
pub mod roots;
pub mod session;
pub mod simulate;

use std::{
    env,
    io::{BufReader, Read, Write},
};

use channel::Channel;

/// How much code a runtime compiles before a new one takes its place.
const MAX_COMPILED: u64 = 16 << 20;

/// A limit, or the lower one a test sets, which else takes megabytes to get there. The
/// domain worker and the gateway start this program with an empty environment.
fn limit(name: &str, limit: u64) -> u64 {
    let set = env::var(name).ok().and_then(|value| value.parse().ok());
    set.map_or(limit, |lower: u64| lower.min(limit))
}

fn max_compiled() -> usize {
    limit("ZENO_TEST_MAX_COMPILED", MAX_COMPILED) as usize
}

/// The channel is at its end, a batch halted, or the configuration is one this
/// program refuses. The numbers are those of `internal/ipc/exit.go`.
const EXIT_BROKEN: u8 = 1;
const EXIT_HALTED: u8 = 3;
const EXIT_CONFIG: u8 = 78;

/// Serves the parent until it closes the channel. Its first frame says for what.
/// Returns the exit status of the process.
pub fn serve(from: impl Read + 'static, to: impl Write + 'static) -> u8 {
    let mut from = BufReader::new(from);
    let max_of = |kind| match kind {
        session::OPEN => session::MAX_FRAME,
        _ => simulate::MAX_FRAME,
    };
    match frame::read_first(&mut from, session::MAX_FRAME, max_of) {
        Ok((simulate::CONFIG, config)) => {
            simulate::serve(Channel::new(from, to, simulate::MAX_FRAME), &config)
        }
        Ok((session::OPEN, open)) => {
            session::serve(Channel::new(from, to, session::MAX_FRAME), &open)
        }
        first => {
            eprintln!(
                "worker: no configuration: {:?}",
                first.map(|(kind, _)| kind)
            );
            EXIT_BROKEN
        }
    }
}

/// The name of a network. Nobody has reviewed this program, so not mainnet's.
fn network(name: Vec<u8>) -> Option<String> {
    let name = String::from_utf8(name).ok()?;
    (name != "mainnet").then_some(name)
}
