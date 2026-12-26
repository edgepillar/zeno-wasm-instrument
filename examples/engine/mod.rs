//! wasmi under the configuration of R14 § 1 in zeno-docs, every setting written out.

use wasmi::{CompilationMode, Config, Engine, Module};

pub const MAX_STACK_DEPTH: usize = 512;
pub const MAX_OPERAND_STACK_VALUES: usize = 1 << 20;

pub fn engine() -> Engine {
    let mut config = Config::default();
    config
        .wasm_mutable_global(true)
        .wasm_sign_extension(false)
        .wasm_saturating_float_to_int(false)
        .wasm_multi_value(false)
        .wasm_multi_memory(false)
        .wasm_bulk_memory(false)
        .wasm_reference_types(false)
        .wasm_tail_call(false)
        .wasm_extended_const(false)
        .wasm_custom_page_sizes(false)
        .wasm_wide_arithmetic(false)
        .floats(false)
        .consume_fuel(false)
        .compilation_mode(CompilationMode::Eager)
        .allow_start_fn(false)
        .ignore_custom_sections(true)
        .set_max_recursion_depth(2 * MAX_STACK_DEPTH)
        .set_max_stack_height(2 * 8 * MAX_OPERAND_STACK_VALUES);
    Engine::new(&config)
}

pub fn accepts(module: &[u8]) -> bool {
    Module::new(&engine(), module).is_ok()
}
