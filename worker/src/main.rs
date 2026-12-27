//! Started by the gateway in the place of `worker-wasm`, for simulations only. The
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
        Ok(to) => zeno_wasm_worker::simulate::serve(channel, to).into(),
        Err(error) => {
            eprintln!("simulator: descriptor 3 is no channel: {error}");
            ExitCode::FAILURE
        }
    }
}
