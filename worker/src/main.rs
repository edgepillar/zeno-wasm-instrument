//! Started by the gateway in the place of `worker-wasm`, or by a domain worker. The
//! channel is descriptor 3.

use std::{
    os::{fd::FromRawFd, unix::net::UnixStream},
    process::ExitCode,
};

fn main() -> ExitCode {
    // SAFETY: the parent leaves descriptor 3 to this process, and nothing else here
    // knows of it.
    let channel = unsafe { UnixStream::from_raw_fd(3) };
    match channel.try_clone() {
        Ok(to) => zeno_wasm_worker::serve(channel, to).into(),
        Err(error) => {
            eprintln!("worker: descriptor 3 is no channel: {error}");
            // Closing a descriptor that is not open would abort.
            std::mem::forget(channel);
            ExitCode::FAILURE
        }
    }
}
