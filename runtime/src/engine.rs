//! One call on wasmi. Follows `internal/engine`: the three host functions, the
//! gas they take from the counter the instrumenter added, and the kind of
//! outcome a call ends with.

use alloc::{collections::BTreeSet, vec::Vec};
use core::{fmt, ops::Range};

use wasmi::{
    Caller, CompilationMode, Config, Engine, Error, Extern, Func, Linker, Memory, Module, Store,
    errors::HostError,
};

use crate::{
    Halt,
    codec::{Hash, MAX_STATE_KEY_SIZE, Path},
    commit::sha3,
    gas,
    state::Observed,
};

const MAX_STACK_DEPTH: usize = 512;
const MAX_OPERAND_STACK_VALUES: usize = 1 << 20;

/// wasmi under the configuration of R14 § 1 in zeno-docs, every setting written out.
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

/// Whether wasmi validates and translates a module.
pub fn accepts(module: &[u8]) -> bool {
    Module::new(&engine(), module).is_ok()
}

/// How a call ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum End {
    /// `run` returned a pointer and a length: these bytes.
    Returned(Vec<u8>),
    /// `run` returned a negative value.
    Refused(i64),
    Aborted {
        code: i32,
        data: Vec<u8>,
    },
    /// `env.abort` with more data than the domain allows.
    AbortTooLarge,
    OutOfGas,
    Trapped,
}

/// The outcome of a call.
#[derive(Clone, Debug)]
pub struct Outcome {
    pub end: End,
    pub gas_used: u64,
    /// The keys the host functions were paid for.
    pub paid: BTreeSet<Path>,
}

struct Host {
    contract: Hash,
    max_return_data: u32,
    state: Observed,
    paid: BTreeSet<Path>,
}

/// How a host function ends a call.
#[derive(Debug)]
enum Stop {
    OutOfGas,
    Fault,
    Abort { code: i32, data: Vec<u8> },
    AbortTooLarge,
    Halt(Halt),
}

impl fmt::Display for Stop {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}

impl HostError for Stop {}

fn stop<T>(stop: Stop) -> Result<T, Error> {
    Err(Error::host(stop))
}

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
        return stop(Stop::OutOfGas);
    }
    set.call(caller, gas - cost as i64)
}

/// The place in memory that a contract names. Its end does not always fit a 32-bit
/// `usize`, and then it is past any memory too.
fn span(at: u32, len: u32) -> Range<usize> {
    let from = at as usize;
    from..from.saturating_add(len as usize)
}

fn copy(caller: &Caller<'_, Host>, at: u32, len: u32) -> Result<Vec<u8>, Error> {
    match memory(caller).data(caller).get(span(at, len)) {
        Some(bytes) => Ok(bytes.to_vec()),
        None => stop(Stop::Fault),
    }
}

/// Pays for the key at `at`, once a call, and looks up the length of its value.
fn look_up(caller: &mut Caller<'_, Host>, at: u32, len: u32) -> Result<(Path, Option<u32>), Error> {
    if len > MAX_STATE_KEY_SIZE {
        return stop(Stop::Fault);
    }
    let key = copy(caller, at, len)?;
    let path = sha3(&[&caller.data().contract, &key]);
    if !caller.data().paid.contains(&path) {
        charge(caller, gas::KEY)?;
        caller.data_mut().paid.insert(path);
    }
    match caller.data_mut().state.len(&path) {
        Ok(found) => Ok((path, found)),
        Err(halt) => stop(Stop::Halt(halt)),
    }
}

fn storage_len(mut caller: Caller<'_, Host>, key: u32, key_len: u32) -> Result<i64, Error> {
    charge(&mut caller, gas::STORAGE_LEN.of(0))?;
    let (_, found) = look_up(&mut caller, key, key_len)?;
    Ok(found.map_or(-1, i64::from))
}

fn storage_read(
    mut caller: Caller<'_, Host>,
    key: u32,
    key_len: u32,
    out: u32,
    out_len: u32,
) -> Result<i64, Error> {
    charge(&mut caller, gas::STORAGE_READ.of(0))?;
    let (path, Some(len)) = look_up(&mut caller, key, key_len)? else {
        return Ok(-1);
    };
    // The value is read once it is paid for. A call that cannot pay leaves the
    // key in the witness with its length only.
    charge(&mut caller, gas::STORAGE_READ.by_length(len as usize))?;
    let value = match caller.data_mut().state.read(&path) {
        Ok(value) => value.unwrap_or_default(),
        Err(halt) => return stop(Stop::Halt(halt)),
    };
    if out_len < len {
        return Ok(-2);
    }
    // The whole buffer has to lie in memory, not only the part the value fills.
    let memory = memory(&caller);
    match memory.data_mut(&mut caller).get_mut(span(out, out_len)) {
        Some(buffer) => buffer[..value.len()].copy_from_slice(&value),
        None => return stop(Stop::Fault),
    }
    Ok(len.into())
}

fn abort(mut caller: Caller<'_, Host>, code: i32, at: u32, len: u32) -> Result<(), Error> {
    charge(&mut caller, gas::ABORT.of(len as usize))?;
    if len > caller.data().max_return_data {
        return stop(Stop::AbortTooLarge);
    }
    // Without data the pointer may be anything.
    let data = if len == 0 {
        Vec::new()
    } else {
        copy(&caller, at, len)?
    };
    stop(Stop::Abort { code, data })
}

/// Calls `run` of an instrumented module with `frame` at the start of its
/// memory. `budget` is what the call has left after the load charge.
pub fn run(
    module: &Module,
    contract: Hash,
    max_return_data: u32,
    state: &mut Observed,
    frame: &[u8],
    budget: u64,
) -> Result<Outcome, Halt> {
    if budget > i64::MAX as u64 {
        return Err(Halt("the gas budget does not fit the module's counter"));
    }
    let pages = module
        .exports()
        .find_map(|export| export.ty().memory().map(|memory| memory.minimum()))
        .expect("every module has a memory");
    let initial = gas::PAGE * pages;
    let ended = |end, gas_used| Outcome {
        end,
        gas_used,
        paid: BTreeSet::new(),
    };
    if budget < initial {
        return Ok(ended(End::OutOfGas, budget));
    }

    let host = Host {
        contract,
        max_return_data,
        state: state.clone(),
        paid: BTreeSet::new(),
    };
    let mut store = Store::new(module.engine(), host);
    let mut linker = Linker::new(module.engine());
    let instance = linker
        .func_wrap("env", "storage_len", storage_len)
        .and_then(|linker| linker.func_wrap("env", "storage_read", storage_read))
        .and_then(|linker| linker.func_wrap("env", "abort", abort))
        .expect("three names")
        .instantiate_and_start(&mut store, module)
        .expect("the validator checked every segment");
    let get = instance
        .get_typed_func::<(), i64>(&store, "__zenon_gas_get")
        .expect("the instrumenter added it");
    let set = instance
        .get_typed_func::<i64, ()>(&store, "__zenon_gas_set")
        .expect("the instrumenter added it");
    let call = instance
        .get_typed_func::<(i32, i32), i64>(&store, "run")
        .expect("the validator checked it");
    let memory = instance
        .get_memory(&store, "memory")
        .expect("the validator checked it");

    set.call(&mut store, (budget - initial) as i64)
        .expect("it only sets a global");
    if memory.write(&mut store, 0, frame).is_err() {
        return Ok(ended(End::Trapped, initial));
    }
    let result = call.call(&mut store, (0, frame.len() as i32));
    let gas = get.call(&mut store, ()).expect("it only reads a global");
    let gas_used = if gas < 0 { budget } else { budget - gas as u64 };
    let end = match result {
        Ok(ret) if ret < 0 => End::Refused(ret),
        Ok(ret) => {
            let place = span((ret >> 32) as u32, ret as u32);
            match memory.data(&store).get(place) {
                Some(blob) => End::Returned(blob.to_vec()),
                None => End::Trapped,
            }
        }
        Err(error) => match error.downcast::<Stop>() {
            Some(Stop::Halt(halt)) => return Err(halt),
            Some(Stop::Abort { code, data }) => End::Aborted { code, data },
            Some(Stop::AbortTooLarge) => End::AbortTooLarge,
            _ if gas < 0 => End::OutOfGas,
            _ => End::Trapped,
        },
    };
    let Host {
        state: seen, paid, ..
    } = store.into_data();
    *state = seen;
    Ok(Outcome {
        end,
        gas_used,
        paid,
    })
}
