//! The simulator the gateway asks what an input would do: `worker/simulate.go` and
//! `internal/simipc` of zeno-executor. State, code and withdrawal caps stay with
//! the gateway, which answers one question at a time, and nothing is kept on disk.

use std::{
    cell::RefCell,
    collections::BTreeMap,
    io::{Read, Write},
    rc::Rc,
};

use zeno_wasm_runtime::{
    AssetId, Caps, Context, Halt, Hash, Malformed, Observed, Path, Reader, Runtime, RuntimeConfig,
    Sources, State, U256,
};

use crate::{
    EXIT_BROKEN, EXIT_CONFIG,
    channel::{Channel, ensure, whole},
    frame::Broken,
    max_compiled, network,
};

pub const CONFIG: u8 = 0x41;
const SIMULATE: u8 = 0x42;
const VALUE: u8 = 0x43;
const CODE: u8 = 0x44;
const CAPS: u8 = 0x45;
const UNAVAILABLE: u8 = 0x46;
const READY: u8 = 0xC1;
const READ_REQUEST: u8 = 0xC2;
const CODE_REQUEST: u8 = 0xC3;
const CAP_REQUEST: u8 = 0xC4;
const RESULT: u8 = 0xC5;
const FAILED: u8 = 0xC6;

/// The longest value or result of any domain, and room for what stands before it.
const MAX_VALUE: u32 = 1 << 20;
pub const MAX_FRAME: usize = (1 << 20) + (1 << 10);
const MAX_MODULE: u32 = 256 << 10;
/// A call with the longest payload any domain admits.
const MAX_INPUT: u32 = 141 + (15 << 10);
const MAX_NETWORK_NAME: usize = 256;
const MEMORY_LIMITS: std::ops::RangeInclusive<u64> = 768 << 20..=8 << 30;

/// The gateway's end of one simulation.
struct Gateway<R, W> {
    channel: Channel<R, W>,
    /// Every value of this simulation, so that no path is asked for twice.
    values: RefCell<BTreeMap<Path, Option<Vec<u8>>>>,
}

/// Bytes behind a flag that says whether there are any.
fn optional(reader: &mut Reader<'_>, max: u32) -> Result<Option<Vec<u8>>, Malformed> {
    let there = reader.u8()?;
    let bytes = reader.bytes(max)?;
    ensure(there == 1 || there == 0 && bytes.is_empty())?;
    Ok((there == 1).then(|| bytes.to_vec()))
}

impl<R: Read, W: Write> State for Gateway<R, W> {
    fn len(&self, path: &Path) -> Result<Option<u32>, Halt> {
        Ok(self.read(path)?.map(|value| value.len() as u32))
    }

    fn read(&self, path: &Path) -> Result<Option<Vec<u8>>, Halt> {
        if let Some(value) = self.values.borrow().get(path) {
            return Ok(value.clone());
        }
        let decode = |reader: &mut Reader<'_>| optional(reader, MAX_VALUE);
        let value = (self.channel)
            .ask((READ_REQUEST, path), (VALUE, UNAVAILABLE), decode)?
            .ok_or(Halt("a state read is unavailable"))?;
        self.values.borrow_mut().insert(*path, value.clone());
        Ok(value)
    }
}

impl<R: Read, W: Write> Sources for Gateway<R, W> {
    fn module(&self, hash: &Hash) -> Result<Option<Vec<u8>>, Halt> {
        let decode = |reader: &mut Reader<'_>| {
            let module = optional(reader, MAX_MODULE)?;
            ensure(module.as_ref().is_none_or(|module| !module.is_empty()))?;
            Ok(module)
        };
        (self.channel)
            .ask((CODE_REQUEST, hash), (CODE, UNAVAILABLE), decode)?
            .ok_or(Halt("the code of a contract is unavailable"))
    }
}

impl<R: Read, W: Write> Caps for Gateway<R, W> {
    fn max_batch_withdrawals(&self, assets: &[AssetId]) -> Result<Vec<U256>, Halt> {
        let count = assets.len() as u16;
        let question = [&count.to_be_bytes()[..], &assets.concat()].concat();
        let decode = |reader: &mut Reader<'_>| {
            ensure(reader.u16()? == count)?;
            assets.iter().map(|_| reader.array()).collect()
        };
        (self.channel)
            .ask((CAP_REQUEST, &question), (CAPS, UNAVAILABLE), decode)?
            .ok_or(Halt("the withdrawal caps are unavailable"))
    }
}

struct Config {
    domain: u32,
    network: Vec<u8>,
    runtime: RuntimeConfig,
}

impl Config {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Malformed> {
        let domain = reader.u32()?;
        // A limit for a collector of garbage, which this program does not have. The
        // gateway limits the memory of the process itself.
        let memory = reader.u64()?;
        ensure(memory == 0 || MEMORY_LIMITS.contains(&memory))?;
        let len = usize::from(reader.u16()?);
        ensure((1..=MAX_NETWORK_NAME).contains(&len))?;
        Ok(Self {
            domain,
            network: reader.take(len)?.to_vec(),
            runtime: RuntimeConfig::decode(reader.take(40)?)?,
        })
    }
}

/// The context of an input, and the input.
fn decode_input(
    reader: &mut Reader<'_>,
    config: RuntimeConfig,
) -> Result<(Context, Vec<u8>), Malformed> {
    let context = Context {
        input_index: reader.u64()?,
        momentum_height: reader.u64()?,
        momentum_time: reader.u64()?,
        momentum_hash: reader.array()?,
        sender: reader.array()?,
        config,
        source_data: Vec::new(),
    };
    let input = reader.bytes(MAX_INPUT)?.to_vec();
    ensure(!input.is_empty())?;
    Ok((context, input))
}

/// Runs one input. What comes out is the payload of a `Result` frame.
fn simulate<R: Read + 'static, W: Write + 'static>(
    runtime: &mut Runtime,
    gateway: &Rc<Gateway<R, W>>,
    context: &Context,
    input: &[u8],
) -> Result<Vec<u8>, Halt> {
    if !matches!(input[0], 0 | 1) {
        return Err(Halt("only a call and a deposit can be simulated"));
    }
    let mut state = Observed::new(gateway.clone());
    let (effects, _) = runtime.apply(&mut state, context, &**gateway, input)?;
    let result = effects.result(&context.config, context.input_index, [[0; 32]; 2])?;
    if result.len() > MAX_VALUE as usize {
        return Err(Halt("the result is longer than a frame can carry"));
    }
    let mut out = vec![effects.status as u8];
    out.extend(effects.gas_used.to_be_bytes());
    out.extend([effects.contract, effects.code_hash].concat());
    out.extend(effects.abort_code.to_be_bytes());
    out.extend((result.len() as u32).to_be_bytes());
    out.extend(result);
    Ok(out)
}

/// Serves simulations until the gateway closes the channel. `config` is the first
/// frame. Returns the exit status of the process.
pub fn serve(channel: Channel<impl Read + 'static, impl Write + 'static>, config: &[u8]) -> u8 {
    let config = match whole(config, Config::decode) {
        Ok(config) => config,
        Err(broken) => {
            eprintln!("simulator: no configuration: {broken:?}");
            return EXIT_BROKEN;
        }
    };
    let name = format!("simulator {}", config.domain);
    let Some(network) = network(config.network) else {
        eprintln!("{name}: this program refuses the network");
        return EXIT_CONFIG;
    };

    let gateway = Rc::new(Gateway {
        channel,
        values: RefCell::new(BTreeMap::new()),
    });
    let channel = &gateway.channel;
    let new_runtime = || Runtime::new(&network).with_sources(gateway.clone());
    let mut runtime = new_runtime();
    let max_compiled = max_compiled();
    let mut session = || -> Result<(), Broken> {
        channel.send(READY, &[])?;
        loop {
            let (context, input) = match channel.receive()? {
                (SIMULATE, payload) => {
                    whole(&payload, |reader| decode_input(reader, config.runtime))?
                }
                _ => return Err(Broken::Malformed("a frame between two simulations")),
            };
            gateway.values.borrow_mut().clear();
            let outcome = simulate(&mut runtime, &gateway, &context, &input);
            if let Some(broken) = channel.take_broken() {
                return Err(broken);
            }
            match outcome {
                Ok(result) => channel.send(RESULT, &result)?,
                Err(Halt(reason)) => {
                    let len = (reason.len() as u16).to_be_bytes();
                    channel.send(FAILED, &[&len, reason.as_bytes()].concat())?;
                }
            }
            if runtime.compiled_bytes() > max_compiled {
                runtime = new_runtime();
            }
        }
    };
    match session() {
        Ok(()) | Err(Broken::Closed) => 0,
        Err(broken) => {
            eprintln!("{name}: {broken:?}");
            EXIT_BROKEN
        }
    }
}
