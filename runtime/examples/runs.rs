//! Runs calls on wasmi and compares each with what zeno-executor's engine
//! reported for it: the kind of outcome, a negative value, the abort code, the
//! gas, the number of keys paid for, the result and the revert data. The calls
//! are every `call` vector and every module of the bases file.
//!
//! ```text
//! runs <execution-conformance-v1.json> <bases file> <file of go/runs_test.go>
//! ```

#[path = "../../examples/corpus/mod.rs"]
mod corpus;

use std::{collections::BTreeMap, env, fs, process::exit, rc::Rc};

use serde_json::{Value, json};
use zeno_wasm_instrument::derive;
use zeno_wasm_runtime::{
    Observed,
    engine::{self, End, Outcome},
    sha3,
};

const MAX_RETURN_DATA: u32 = 4096;

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn unhex(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&text[at..at + 2], 16).unwrap())
        .collect()
}

fn hash(text: &str) -> [u8; 32] {
    unhex(text).try_into().expect("32 bytes")
}

/// The outcome as `go/runs_test.go` writes one.
fn describe(outcome: &Outcome) -> Value {
    let (kind, ret, code, result, revert) = match &outcome.end {
        End::Returned(blob) => ("returned", 0, 0, &blob[..], &[][..]),
        End::Refused(value) => ("returned", *value, 0, &[][..], &[][..]),
        End::Aborted { code, data } => ("aborted", 0, *code, &[][..], &data[..]),
        End::AbortTooLarge => ("abort too large", 0, 0, &[][..], &[][..]),
        End::OutOfGas => ("out of gas", 0, 0, &[][..], &[][..]),
        End::Trapped => ("trapped", 0, 0, &[][..], &[][..]),
    };
    json!({
        "kind": kind, "ret": ret, "abort_code": code, "gas_used": outcome.gas_used,
        "keys": outcome.paid.len(), "result": hex(result), "revert": hex(revert),
    })
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let [vectors, bases, go] = &args[..] else {
        eprintln!("runs <execution-conformance-v1.json> <bases file> <file of go/runs_test.go>");
        exit(2);
    };
    let vectors: Value =
        serde_json::from_slice(&fs::read(vectors).expect("read the vectors")).unwrap();
    let vectors: BTreeMap<_, _> = vectors["vectors"]
        .as_array()
        .unwrap()
        .iter()
        .map(|vector| (vector["id"].as_str().unwrap(), vector))
        .collect();
    let bases = corpus::read_bases(bases);

    let mut kinds = [BTreeMap::new(), BTreeMap::new()];
    let mut different = 0;
    for line in fs::read_to_string(go)
        .expect("read the outcomes of the executor")
        .lines()
    {
        let mut expected: Value = serde_json::from_str(line).unwrap();
        // The pointer and the length of a result are seen in its bytes.
        if expected["ret"].as_i64().unwrap() > 0 {
            expected["ret"] = json!(0);
        }
        let fields = expected.as_object_mut().unwrap();
        let id = fields.remove("id").unwrap();
        let budget = fields.remove("budget").unwrap().as_u64().unwrap();
        let mut contract = [0; 32];
        let mut leaves: BTreeMap<[u8; 32], Vec<u8>> = BTreeMap::new();
        let (module, frame) = if let Some(number) = id.as_u64() {
            let frame = sha3(&[number.to_string().as_bytes()]).to_vec();
            (bases[number as usize].clone(), frame)
        } else {
            let vector = vectors[id.as_str().unwrap()];
            let bytes = |name: &str| unhex(vector[name].as_str().unwrap());
            contract = hash(vector["input"]["target_contract"].as_str().unwrap());
            for (path, value) in vector["pre_state"].as_object().into_iter().flatten() {
                leaves.insert(hash(path), unhex(value.as_str().unwrap()));
            }
            (bytes("module_wasm_hex"), bytes("input_frame_hex"))
        };
        let instrumented = derive(&module, engine::accepts).expect("the executor deployed it");
        let module = wasmi::Module::new(&engine::engine(), instrumented).unwrap();
        let mut state = Observed::new(Rc::new(leaves));
        let found = engine::run(
            &module,
            contract,
            MAX_RETURN_DATA,
            &mut state,
            &frame,
            budget,
        );
        let found = describe(&found.expect("the budget fits"));
        let kind = found["kind"].as_str().unwrap().to_owned();
        *kinds[usize::from(id.is_u64())].entry(kind).or_insert(0) += 1;
        if found != expected {
            different += 1;
            if different <= 20 {
                println!("{id}: wasmi {found}, wazero {expected}");
            }
        }
    }
    let [vectors, modules] = kinds;
    let count = |kinds: &BTreeMap<String, i32>| kinds.values().sum::<i32>();
    println!("{} calls of the vectors: {vectors:?}", count(&vectors));
    println!("{} calls of the modules: {modules:?}", count(&modules));
    println!("{different} different");
    exit(i32::from(different != 0));
}
