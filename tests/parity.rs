//! What the release publishes, reproduced: the gas table, every `CodeHash` of
//! the execution vectors, and frame sizes against wasmparser's own operand
//! stack. Set `ZENO_DOCS` to a checkout of zeno-docs.

#[path = "../examples/corpus/mod.rs"]
mod corpus;
#[path = "../examples/engine/mod.rs"]
mod engine;

use std::{fs, path::PathBuf};

use sha3::{Digest, Sha3_256};
use wasmparser::{Operator, Parser, Payload, ValidPayload, Validator, WasmFeatures};
use zeno_wasm_instrument::{Reject, derive};

fn artifact(name: &str) -> Vec<u8> {
    let docs = std::env::var_os("ZENO_DOCS").expect("set ZENO_DOCS to a checkout of zeno-docs");
    let path = PathBuf::from(docs).join("wasm-vm").join(name);
    fs::read(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

#[test]
fn every_code_hash_of_the_vectors() {
    let modules = corpus::vector_modules(&artifact("execution-conformance-v1.json"));
    let mut deployed = 0;
    for (module, expected) in &modules {
        let found = derive(module, engine::accepts).ok().map(|out| {
            Sha3_256::digest(&out)
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>()
        });
        assert_eq!(found, *expected, "module of {} bytes", module.len());
        deployed += usize::from(found.is_some());
    }
    assert_eq!((modules.len(), deployed), (233, 189));
}

/// The frame a function passes to the entry helper, for each function.
fn frames(instrumented: &[u8], helpers: usize) -> Vec<u64> {
    let mut frames = Vec::new();
    for payload in Parser::new(0).parse_all(instrumented) {
        if let Payload::CodeSectionEntry(body) = payload.unwrap() {
            let first = body.get_operators_reader().unwrap().read().unwrap();
            frames.push(if let Operator::I32Const { value } = first {
                value as u64
            } else {
                u64::MAX
            });
        }
    }
    frames.truncate(frames.len() - helpers);
    frames
}

/// The parameters, the locals and the highest operand stack wasmparser sees.
fn expected_frames(source: &[u8]) -> Vec<u64> {
    let mut validator =
        Validator::new_with_features(WasmFeatures::WASM1.difference(WasmFeatures::FLOATS));
    let mut frames = Vec::new();
    for payload in Parser::new(0).parse_all(source) {
        if let ValidPayload::Func(function, body) = validator.payload(&payload.unwrap()).unwrap() {
            let mut function = function.into_validator(Default::default());
            let mut reader = body.get_binary_reader();
            function.read_locals(&mut reader).unwrap();
            let mut highest = 0;
            while !reader.eof() {
                let offset = reader.original_position();
                function
                    .op(offset, &reader.read_operator().unwrap())
                    .unwrap();
                highest = highest.max(function.operand_stack_height());
            }
            frames.push(u64::from(function.len_locals() + highest));
        }
    }
    frames
}

#[test]
fn frames_match_the_operand_stack_of_wasmparser() {
    let mut functions = 0;
    let vectors = corpus::vector_modules(&artifact("execution-conformance-v1.json"));
    let modules = vectors
        .into_iter()
        .map(|(module, _)| module)
        .chain((0..4000).map(corpus::generated));
    for module in modules {
        let Ok(instrumented) = derive(&module, engine::accepts) else {
            continue;
        };
        let expected = expected_frames(&module);
        assert_eq!(frames(&instrumented, 6), expected);
        functions += expected.len();
    }
    assert!(functions > 10_000, "{functions} functions");
}

#[test]
fn every_generated_module_is_deployed() {
    for number in 0..4000 {
        let outcome = derive(&corpus::generated(number), engine::accepts);
        assert!(outcome.is_ok(), "module {number}: {outcome:?}");
    }
}

/// wazero refuses this module and wasmi accepts it, so the port has to check.
#[test]
fn the_labels_of_a_branch_table_have_one_type() {
    let module = corpus::mixed_branch_table();
    assert!(engine::accepts(&module), "wasmi checks it by itself now");
    assert_eq!(derive(&module, engine::accepts), Err(Reject::EngineCompile));
}

#[test]
fn wasmi_accepts_every_module_with_unknown_operands() {
    for number in 0..4000 {
        assert!(engine::accepts(&corpus::unknown(number)), "module {number}");
    }
}

/// Go deploys these two. `check.sh` runs that side.
#[test]
fn wasmi_refuses_two_kinds_of_module_by_its_own_limits() {
    for module in corpus::refused_by_wasmi() {
        assert_eq!(
            derive(&module, |_| true).map(|_| ()),
            Ok(()),
            "a rule of the executor refuses it now"
        );
        assert_eq!(derive(&module, engine::accepts), Err(Reject::EngineCompile));
    }
}
