//! Runs calls on wasmi and compares each with what zeno-executor's engine
//! reported for it: the kind of outcome, the value, the abort code, the gas, the
//! keys paid for, the result and the revert data. The calls are every `call`
//! vector and every module of the bases file.
//!
//! ```text
//! runs <directory with the artifacts of zeno-docs/wasm-vm> <bases file> <file of go/runs_test.go>
//! ```

#[path = "corpus/mod.rs"]
mod corpus;
#[path = "engine/mod.rs"]
mod engine;

use std::{collections::BTreeMap, collections::BTreeSet, env, fmt, fs, path::Path, process::exit};

use serde_json::{Value, json};
use sha3::{Digest, Sha3_256};
use wasmi::{Caller, Error, Extern, Func, Linker, Memory, Module, Store, errors::HostError};
use zeno_wasm_instrument::derive;

const MAX_STATE_KEY_SIZE: u32 = 32;
const MAX_RETURN_DATA: u32 = 4096;

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn unhex(text: &Value) -> Vec<u8> {
    let text = text.as_str().expect("hex text");
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&text[at..at + 2], 16).unwrap())
        .collect()
}

/// `base` and `per_32_bytes` of one host function.
#[derive(Clone, Copy)]
struct Cost(u64, u64);

impl Cost {
    fn of(self, bytes: u64) -> u64 {
        self.0 + self.1 * bytes.div_ceil(32)
    }
}

struct Host {
    contract: Vec<u8>,
    state: BTreeMap<Vec<u8>, Vec<u8>>,
    paid: BTreeSet<Vec<u8>>,
    len: Cost,
    read: Cost,
    abort: Cost,
    key: u64,
}

/// How a host function ends a call.
#[derive(Debug)]
enum Stop {
    OutOfGas,
    Fault,
    Abort { code: i32, data: Vec<u8> },
    AbortTooLarge,
}

impl fmt::Display for Stop {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}

impl HostError for Stop {}

fn helper(caller: &Caller<'_, Host>, name: &str) -> Func {
    caller
        .get_export(name)
        .and_then(Extern::into_func)
        .expect("every instrumented module has it")
}

fn memory(caller: &Caller<'_, Host>) -> Memory {
    caller
        .get_export("memory")
        .and_then(Extern::into_memory)
        .expect("every module has it")
}

fn charge(caller: &mut Caller<'_, Host>, cost: u64) -> Result<(), Error> {
    let get = helper(caller, "__zenon_gas_get").typed::<(), i64>(&*caller)?;
    let set = helper(caller, "__zenon_gas_set").typed::<i64, ()>(&*caller)?;
    let gas = get.call(&mut *caller, ())?;
    if gas < 0 || (gas as u64) < cost {
        set.call(&mut *caller, -1)?;
        return Err(Error::host(Stop::OutOfGas));
    }
    set.call(caller, gas - cost as i64)
}

/// Pays for the key at `at`, once a call, and returns the value stored there.
fn look_up(caller: &mut Caller<'_, Host>, at: u32, len: u32) -> Result<Option<Vec<u8>>, Error> {
    if len > MAX_STATE_KEY_SIZE {
        return Err(Error::host(Stop::Fault));
    }
    let mut key = vec![0; len as usize];
    memory(caller)
        .read(&*caller, at as usize, &mut key)
        .map_err(|_| Error::host(Stop::Fault))?;
    let path = Sha3_256::new()
        .chain_update(&caller.data().contract)
        .chain_update(key)
        .finalize()
        .to_vec();
    if !caller.data().paid.contains(&path) {
        let cost = caller.data().key;
        charge(caller, cost)?;
        caller.data_mut().paid.insert(path.clone());
    }
    Ok(caller.data().state.get(&path).cloned())
}

fn storage_len(mut caller: Caller<'_, Host>, key: u32, key_len: u32) -> Result<i64, Error> {
    let cost = caller.data().len.of(0);
    charge(&mut caller, cost)?;
    Ok(look_up(&mut caller, key, key_len)?.map_or(-1, |value| value.len() as i64))
}

fn storage_read(
    mut caller: Caller<'_, Host>,
    key: u32,
    key_len: u32,
    out: u32,
    out_len: u32,
) -> Result<i64, Error> {
    let cost = caller.data().read;
    charge(&mut caller, cost.of(0))?;
    let Some(value) = look_up(&mut caller, key, key_len)? else {
        return Ok(-1);
    };
    let len = value.len() as u64;
    charge(&mut caller, cost.of(len) - cost.of(0))?;
    if u64::from(out_len) < len {
        return Ok(-2);
    }
    let memory = memory(&caller);
    if u64::from(out) + u64::from(out_len) > memory.data_size(&caller) as u64 {
        return Err(Error::host(Stop::Fault));
    }
    memory
        .write(&mut caller, out as usize, &value)
        .map_err(|_| Error::host(Stop::Fault))?;
    Ok(len as i64)
}

fn abort(mut caller: Caller<'_, Host>, code: i32, at: u32, len: u32) -> Result<(), Error> {
    let cost = caller.data().abort.of(len.into());
    charge(&mut caller, cost)?;
    if len > MAX_RETURN_DATA {
        return Err(Error::host(Stop::AbortTooLarge));
    }
    let mut data = vec![0; len as usize];
    if len > 0 {
        memory(&caller)
            .read(&caller, at as usize, &mut data)
            .map_err(|_| Error::host(Stop::Fault))?;
    }
    Err(Error::host(Stop::Abort { code, data }))
}

fn run(instrumented: &[u8], host: Host, frame: &[u8], budget: u64, page: u64) -> Value {
    let engine = engine::engine();
    let module = Module::new(&engine, instrumented).expect("derive ran the engine on it");
    let pages = module
        .exports()
        .find_map(|export| export.ty().memory().map(|memory| memory.minimum()));
    let outcome = |kind: &str,
                   ret: i64,
                   abort_code: i32,
                   gas_used: u64,
                   keys: usize,
                   result: &[u8],
                   revert: &[u8]| {
        json!({
            "kind": kind, "ret": ret, "abort_code": abort_code, "gas_used": gas_used, "keys": keys,
            "result": hex(result), "revert": hex(revert),
        })
    };
    let initial = pages.expect("every module has a memory") * page;
    if budget < initial {
        return outcome("out of gas", 0, 0, budget, 0, &[], &[]);
    }

    let mut store = Store::new(&engine, host);
    let mut linker = Linker::new(&engine);
    linker.func_wrap("env", "storage_len", storage_len).unwrap();
    linker
        .func_wrap("env", "storage_read", storage_read)
        .unwrap();
    linker.func_wrap("env", "abort", abort).unwrap();
    let instance = linker
        .instantiate_and_start(&mut store, &module)
        .expect("the validator checked every segment");
    let get = instance
        .get_typed_func::<(), i64>(&store, "__zenon_gas_get")
        .unwrap();
    let set = instance
        .get_typed_func::<i64, ()>(&store, "__zenon_gas_set")
        .unwrap();
    let call = instance
        .get_typed_func::<(i32, i32), i64>(&store, "run")
        .unwrap();
    let memory = instance.get_memory(&store, "memory").unwrap();

    set.call(&mut store, (budget - initial) as i64).unwrap();
    if memory.write(&mut store, 0, frame).is_err() {
        return outcome("trapped", 0, 0, initial, 0, &[], &[]);
    }
    let result = call.call(&mut store, (0, frame.len() as i32));
    let gas = get.call(&mut store, ()).unwrap();
    let used = if gas < 0 { budget } else { budget - gas as u64 };
    let keys = store.data().paid.len();
    match result {
        Ok(ret) if ret < 0 => outcome("returned", ret, 0, used, keys, &[], &[]),
        Ok(ret) => {
            let (at, len) = ((ret >> 32) as usize, ret as u32 as usize);
            match memory.data(&store).get(at..at + len) {
                Some(blob) => outcome("returned", ret, 0, used, keys, blob, &[]),
                None => outcome("trapped", 0, 0, used, keys, &[], &[]),
            }
        }
        Err(error) => match error.downcast_ref::<Stop>() {
            Some(Stop::Abort { code, data }) => outcome("aborted", 0, *code, used, keys, &[], data),
            Some(Stop::AbortTooLarge) => outcome("abort too large", 0, 0, used, keys, &[], &[]),
            _ if gas < 0 => outcome("out of gas", 0, 0, used, keys, &[], &[]),
            _ => outcome("trapped", 0, 0, used, keys, &[], &[]),
        },
    }
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let [artifacts, bases, go] = &args[..] else {
        eprintln!("runs <directory with the artifacts> <bases file> <file of go/runs_test.go>");
        exit(2);
    };
    let json = |name: &str| -> Value {
        let file = fs::read(Path::new(artifacts).join(name)).expect("read the artifact");
        serde_json::from_slice(&file).unwrap()
    };
    let gas = json("wasm-gas-table-v1.json");
    let cost = |name: &str| {
        let host = &gas["host_functions"][name];
        Cost(
            host["base"].as_u64().unwrap(),
            host["per_32_bytes"].as_u64().unwrap_or(0),
        )
    };
    let page = gas["memory_model"]["memory_grow_per_page"]
        .as_u64()
        .unwrap();
    let vectors = json("execution-conformance-v1.json");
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
        let expected = expected.as_object_mut().unwrap();
        let id = expected.remove("id").unwrap();
        let budget = expected.remove("budget").unwrap().as_u64().unwrap();
        let mut host = Host {
            contract: vec![0; 32],
            state: BTreeMap::new(),
            paid: BTreeSet::new(),
            len: cost("storage_len"),
            read: cost("storage_read"),
            abort: cost("abort"),
            key: gas["witness_key"]["cost"].as_u64().unwrap(),
        };
        let (module, frame) = if let Some(number) = id.as_u64() {
            let frame = Sha3_256::digest(number.to_string()).to_vec();
            (bases[number as usize].clone(), frame)
        } else {
            let vector = vectors[id.as_str().unwrap()];
            host.contract = unhex(&vector["input"]["target_contract"]);
            for (path, value) in vector["pre_state"].as_object().into_iter().flatten() {
                host.state.insert(unhex(&json!(path)), unhex(value));
            }
            (
                unhex(&vector["module_wasm_hex"]),
                unhex(&vector["input_frame_hex"]),
            )
        };
        let instrumented = derive(&module, engine::accepts).expect("the executor deployed it");
        let found = run(&instrumented, host, &frame, budget, page);
        let kind = found["kind"].as_str().unwrap().to_owned();
        *kinds[usize::from(id.is_u64())].entry(kind).or_insert(0) += 1;
        if found.as_object().unwrap() != expected {
            different += 1;
            if different <= 20 {
                println!("{id}: wasmi {found}, wazero {}", json!(expected));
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
