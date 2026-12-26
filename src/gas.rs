//! What instrumentation charges, from `wasm-gas-table-v1.json`
//! (`metering_version = 1`). The test below compares it with the artifact.

/// The cost of each opcode. 0 marks an opcode the table does not name, which
/// no module may contain. Every named one costs at least 1.
#[rustfmt::skip]
pub(crate) const OPCODE: [u64; 256] = [
    1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 1, 2, 2, 2, 2, // 0x00
    78, 79, 0, 0, 0, 0, 0, 0, 0, 0, 1, 2, 0, 0, 0, 0, // 0x10
    1, 1, 1, 2, 2, 0, 0, 0, 2, 2, 0, 0, 2, 2, 2, 2, // 0x20
    2, 2, 2, 2, 2, 2, 2, 2, 0, 0, 2, 2, 2, 2, 2, 2, // 0x30
    5, 1, 1, 0, 0, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, // 0x40
    1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, // 0x50
    0, 0, 0, 0, 0, 0, 0, 2, 2, 2, 1, 1, 2, 5, 5, 5, // 0x60
    5, 1, 1, 1, 1, 1, 1, 1, 1, 2, 2, 2, 1, 1, 2, 5, // 0x70
    5, 5, 5, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, // 0x80
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, // 0x90
    0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 1, 0, 0, // 0xA0
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, // 0xB0
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, // 0xC0
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, // 0xD0
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, // 0xE0
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, // 0xF0
];
pub(crate) const PER_BR_TABLE_TARGET: u64 = 1;
pub(crate) const PER_DECLARED_LOCAL: u64 = 2;
pub(crate) const PER_GROWN_PAGE: u64 = 1000;

#[cfg(test)]
mod tests {
    extern crate std;

    #[test]
    fn the_costs_are_those_of_the_artifact() {
        let docs = std::env::var_os("ZENO_DOCS").expect("set ZENO_DOCS to a checkout of zeno-docs");
        let path = std::path::PathBuf::from(docs).join("wasm-vm/wasm-gas-table-v1.json");
        let table: serde_json::Value =
            serde_json::from_slice(&std::fs::read(path).expect("read the gas table")).unwrap();

        let mut opcodes = [0; 256];
        for entry in table["opcodes"].as_array().unwrap() {
            let opcode = entry["opcode"].as_str().unwrap().trim_start_matches("0x");
            opcodes[usize::from_str_radix(opcode, 16).unwrap()] = entry["cost"].as_u64().unwrap();
        }
        assert_eq!(super::OPCODE, opcodes);
        assert_eq!(
            super::PER_BR_TABLE_TARGET,
            table["surcharges"]["br_table"]["per_target_entry"]
        );
        assert_eq!(
            super::PER_DECLARED_LOCAL,
            table["function_entry"]["gas_per_local"]
        );
        assert_eq!(
            super::PER_GROWN_PAGE,
            table["memory_model"]["memory_grow_per_page"]
        );
        assert_eq!(table["metering_version"], 1);
    }
}
