//! The vector files of zeno-docs, and the bytes in them.
#![allow(dead_code)] // no test uses all of it

use std::{collections::BTreeMap, path::PathBuf};

use serde_json::Value;
use zeno_wasm_runtime::RuntimeConfig;

pub fn vectors(file: &str) -> Value {
    let docs = std::env::var_os("ZENO_DOCS").expect("set ZENO_DOCS to a checkout of zeno-docs");
    let path = PathBuf::from(docs).join(file);
    serde_json::from_slice(&std::fs::read(path).expect("read the vectors")).expect("they are JSON")
}

pub fn unhex(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&text[at..at + 2], 16).unwrap())
        .collect()
}

/// The bytes of a hex field. An absent one is empty.
pub fn bytes(vector: &Value, name: &str) -> Vec<u8> {
    unhex(vector[name].as_str().unwrap_or_default())
}

pub fn array<const N: usize>(bytes: Vec<u8>) -> [u8; N] {
    bytes.try_into().expect("the field has its length")
}

pub fn map<const N: usize, T>(value: &Value, of: fn(Vec<u8>) -> T) -> BTreeMap<[u8; N], T> {
    let entries = value.as_object().unwrap().iter();
    entries
        .map(|(key, value)| (array(unhex(key)), of(unhex(value.as_str().unwrap()))))
        .collect()
}

pub fn list(value: &Value) -> &[Value] {
    value.as_array().unwrap()
}

/// The bounds a vector file names.
pub fn config(bounds: &Value) -> RuntimeConfig {
    let bound = |name: &str| bounds[name].as_u64().unwrap();
    RuntimeConfig {
        max_call_payload: bound("max_call_payload") as u32,
        max_input_gas: bound("max_input_gas"),
        max_return_data: bound("max_return_data") as u32,
        max_execution_result: bound("max_execution_result") as u32,
        max_state_value_size: bound("max_state_value_size") as u32,
        max_events_per_execution: bound("max_events_per_execution") as u16,
        max_event_data_size: bound("max_event_data_size") as u32,
        max_topics_per_event: bound("max_topics_per_event") as u8,
        max_outbox_per_execution: bound("max_outbox_per_execution") as u16,
        max_chunked_payload: bound("max_chunked_payload") as u32,
        storage_fees: bound("storage_fees") as u8,
    }
}
