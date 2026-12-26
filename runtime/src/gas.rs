//! What a call pays outside its own instructions, from `wasm-gas-table-v1.json`
//! (`metering_version = 1`). The test below compares it with the artifact.

use zeno_wasm_instrument::Shape;

/// A charge that grows with every 32 bytes or part of them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Cost {
    base: u64,
    per_32_bytes: u64,
}

impl Cost {
    const fn new(base: u64, per_32_bytes: u64) -> Self {
        Self { base, per_32_bytes }
    }

    pub(crate) fn of(self, bytes: usize) -> u64 {
        self.base + self.by_length(bytes)
    }

    /// The part above the base.
    pub(crate) fn by_length(self, bytes: usize) -> u64 {
        self.per_32_bytes * (bytes as u64).div_ceil(32)
    }
}

pub(crate) const STORAGE_LEN: Cost = Cost::new(100, 0);
pub(crate) const STORAGE_READ: Cost = Cost::new(200, 10);
pub(crate) const ABORT: Cost = Cost::new(1, 10);
pub(crate) const WRITE: Cost = Cost::new(500, 20);
pub(crate) const EVENT: Cost = Cost::new(100, 10);
pub(crate) const MESSAGE: Cost = Cost::new(200, 5);
pub(crate) const RETURN_DATA: Cost = Cost::new(10, 2);
pub(crate) const RESULT_BLOB: Cost = Cost::new(0, 370);
/// One state key an input proves, paid the first time.
pub(crate) const KEY: u64 = 16_000;
/// One page of the memory a module starts with.
pub(crate) const PAGE: u64 = 1000;

const MIN_CALL: u64 = 5200;
const CODE: Cost = Cost::new(0, 150);
/// The keys the runtime itself proves on every call.
const RUNTIME_KEYS: u64 = 2;
const PER_GLOBAL: u64 = 9;
const PER_FUNCTION: u64 = 3;
const PER_DATA_SEGMENT: u64 = 4;
const PER_ELEMENT_ENTRY: u64 = 1;
const PER_TABLE_ENTRY: u64 = 1;

/// The charge before a module is loaded.
pub(crate) fn load(shape: &Shape) -> u64 {
    MIN_CALL
        + PER_GLOBAL * u64::from(shape.globals)
        + PER_FUNCTION * u64::from(shape.functions)
        + PER_DATA_SEGMENT * u64::from(shape.data_segments)
        + PER_ELEMENT_ENTRY * u64::from(shape.element_entries)
        + PER_TABLE_ENTRY * u64::from(shape.table_entries)
        + CODE.of(shape.instrumented_bytes as usize)
        + RUNTIME_KEYS * KEY
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_charges_are_those_of_the_artifact() {
        let docs = std::env::var_os("ZENO_DOCS").expect("set ZENO_DOCS to a checkout of zeno-docs");
        let path = std::path::PathBuf::from(docs).join("wasm-vm/wasm-gas-table-v1.json");
        let table: serde_json::Value =
            serde_json::from_slice(&std::fs::read(path).expect("read the gas table")).unwrap();
        let cost = |entry: &serde_json::Value| {
            let part = |name: &str| entry.get(name).map_or(0, |part| part.as_u64().unwrap());
            Cost::new(part("base"), part("per_32_bytes"))
        };

        let host = &table["host_functions"];
        assert_eq!(STORAGE_LEN, cost(&host["storage_len"]));
        assert_eq!(STORAGE_READ, cost(&host["storage_read"]));
        assert_eq!(ABORT, cost(&host["abort"]));
        let effects = &table["post_execution_effect_charges"];
        assert_eq!(WRITE, cost(&effects["state_diff_entry"]));
        assert_eq!(EVENT, cost(&effects["event"]));
        assert_eq!(MESSAGE, cost(&effects["outbox_message"]));
        assert_eq!(RETURN_DATA, cost(&effects["return_data"]));
        assert_eq!(RESULT_BLOB, cost(&table["result_blob"]));
        assert_eq!(KEY, table["witness_key"]["cost"]);
        assert_eq!(PAGE, table["memory_model"]["memory_grow_per_page"]);
        let input = &table["per_input_charges"];
        assert_eq!(MIN_CALL, input["min_call"]);
        assert_eq!(CODE, cost(&input["code"]));
        assert_eq!(RUNTIME_KEYS, input["runtime_witness_keys"]);
        let instantiate = &input["instantiate"];
        assert_eq!(PER_GLOBAL, instantiate["per_global"]);
        assert_eq!(PER_FUNCTION, instantiate["per_function"]);
        assert_eq!(PER_DATA_SEGMENT, instantiate["per_data_segment"]);
        assert_eq!(PER_ELEMENT_ENTRY, instantiate["per_element_entry"]);
        assert_eq!(PER_TABLE_ENTRY, instantiate["per_table_entry"]);
        assert_eq!(table["metering_version"], 1);
    }
}
