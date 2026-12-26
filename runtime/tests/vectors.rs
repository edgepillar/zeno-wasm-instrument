//! Every vector of `execution-conformance-v1.json`, from its input to its
//! receipt, byte for byte.

use std::{collections::BTreeMap, path::PathBuf, rc::Rc};

use serde_json::Value;
use zeno_wasm_runtime::{Context, Observed, Runtime, RuntimeConfig, receipt, state_root};

fn unhex(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&text[at..at + 2], 16).unwrap())
        .collect()
}

/// The bytes of a hex field. An absent one is empty.
fn bytes(vector: &Value, name: &str) -> Vec<u8> {
    unhex(vector[name].as_str().unwrap_or_default())
}

fn array<const N: usize>(bytes: Vec<u8>) -> [u8; N] {
    bytes.try_into().expect("the field has its length")
}

fn map<const N: usize, T>(value: &Value, of: fn(Vec<u8>) -> T) -> BTreeMap<[u8; N], T> {
    let entries = value.as_object().unwrap().iter();
    entries
        .map(|(key, value)| (array(unhex(key)), of(unhex(value.as_str().unwrap()))))
        .collect()
}

#[test]
fn every_vector_ends_in_its_receipt() {
    let docs = std::env::var_os("ZENO_DOCS").expect("set ZENO_DOCS to a checkout of zeno-docs");
    let path = PathBuf::from(docs).join("wasm-vm/execution-conformance-v1.json");
    let file: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    let bound = |name: &str| file["runtime_config"][name].as_u64().unwrap();
    let config = RuntimeConfig {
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
    };

    let vectors = file["vectors"].as_array().unwrap();
    for vector in vectors {
        let id = vector["id"].as_str().unwrap();
        let number = |name: &str| vector[name].as_u64().unwrap();
        // Each vector starts without code, as a node does that has only its input.
        let mut runtime = Runtime::new(file["network_name"].as_str().unwrap());
        runtime.add_source(bytes(vector, "module_wasm_hex"));
        let context = Context {
            input_index: number("global_input_index"),
            momentum_height: number("momentum_height"),
            momentum_time: number("momentum_time"),
            momentum_hash: array(bytes(vector, "momentum_hash")),
            sender: array(bytes(vector, "l1_sender")),
            config,
            source_data: bytes(vector, "source_data_hex"),
        };
        let mut leaves: BTreeMap<[u8; 32], Vec<u8>> = map(&vector["pre_state"], |value| value);
        let caps: BTreeMap<[u8; 32], [u8; 32]> = map(&vector["withdrawal_caps"], array);
        let mut state = Observed::new(Rc::new(leaves.clone()));

        let before = state_root(&leaves);
        assert_eq!(before.to_vec(), bytes(vector, "pre_state_root"), "{id}");
        let input = bytes(vector, "canonical_input_hex");
        let (effects, input_hash) = runtime
            .apply(&mut state, &context, &caps, &input)
            .unwrap_or_else(|halt| panic!("{id}: {halt:?}"));

        // 0: absent before the input. 1: the value. 2: its length and hash.
        let forms: BTreeMap<_, u64> = state
            .seen()
            .iter()
            .map(|(path, read)| (*path, *read))
            .chain(effects.writes.iter().map(|(path, _)| {
                let read = state.seen().get(path).copied();
                (*path, read.unwrap_or(false))
            }))
            .map(|(path, read)| {
                let form = match (leaves.contains_key(&path), read) {
                    (false, _) => 0,
                    (true, true) => 1,
                    (true, false) => 2,
                };
                (path, form)
            })
            .collect();
        for (path, value) in &effects.writes {
            match value {
                Some(value) => leaves.insert(*path, value.clone()),
                None => leaves.remove(path),
            };
        }
        let after = state_root(&leaves);

        assert_eq!(effects.gas_used, number("gas_used"), "{id}: gas");
        let result = effects.result(context.input_index, [before, after]);
        assert_eq!(
            result,
            bytes(vector, "execution_result_blob_hex"),
            "{id}: result"
        );
        assert_eq!(
            after.to_vec(),
            bytes(vector, "post_state_root"),
            "{id}: state"
        );
        let found = receipt(
            context.input_index,
            &input_hash,
            number("batch_id"),
            &effects,
        );
        assert_eq!(found, bytes(vector, "receipt_hex"), "{id}: receipt");
        let keys: Vec<_> = vector["witness_keys"].as_array().unwrap().iter().collect();
        let wanted: Vec<_> = vector["witness_forms"].as_array().unwrap().iter().collect();
        let wanted: BTreeMap<[u8; 32], u64> = keys
            .into_iter()
            .zip(wanted)
            .map(|(key, form)| (array(unhex(key.as_str().unwrap())), form.as_u64().unwrap()))
            .collect();
        assert_eq!(forms, wanted, "{id}: witness");
    }
    assert_eq!(vectors.len(), 275);
}
