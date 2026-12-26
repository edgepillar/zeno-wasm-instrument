//! The deployment pipeline of zeno-executor's WASM plugin: the structural
//! validator and the instrumenter, without the engine.
//!
//! It follows `plugins/wasm/internal/module` of zeno-executor at `f229340`
//! (release 0.1.1, `metering_version = 1`) rule for rule. `CodeHash` is the
//! SHA3-256 of the instrumented module, so every byte of the output counts.
//!
//! The library is `no_std`, needs an allocator and has no dependency.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

mod error;
mod frame;
mod gas;
mod instrument;
mod reader;
mod shape;
mod validate;

use alloc::vec::Vec;

pub use error::Reject;
pub use shape::Shape;
pub use validate::{Module, validate};

/// Derives a deployed module as the executor does: Zeno's own validator, the
/// engine on the raw module, the instrumenter, then the engine again on its
/// output. `engine_accepts` is the engine's own validation and translation. One
/// check of wazero that wasmi 2.0.6 does not make is added to it.
///
/// Every `Err` is `VALIDATION_FAILED` in a receipt. The reason is for people
/// and for the parity checks. The executor also turns a panic of its engine into
/// `VALIDATION_FAILED`; here a panic of `engine_accepts` reaches the caller.
pub fn derive(source: &[u8], engine_accepts: impl Fn(&[u8]) -> bool) -> Result<Vec<u8>, Reject> {
    let module = validate(source)?;
    if !engine_accepts(source) || !module.branch_tables_agree() {
        return Err(Reject::EngineCompile);
    }
    let instrumented = module.instrument()?;
    if !engine_accepts(&instrumented) {
        return Err(Reject::EngineCompile);
    }
    Ok(instrumented)
}
