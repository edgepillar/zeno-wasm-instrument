//! The simulator the gateway asks what an input would do: `worker/simulate.go` and
//! `internal/simipc` of zeno-executor. State, code and withdrawal caps stay with
//! the gateway, which answers one question at a time, and nothing is kept on disk.

use std::{
    cell::RefCell,
    collections::BTreeMap,
    io::{self, BufReader, Read, Write},
    rc::Rc,
};

use zeno_wasm_runtime::{
    AssetId, Caps, Context, Halt, Hash, Malformed, Observed, Path, Reader, Runtime, RuntimeConfig,
    Sources, State, U256,
};

use crate::frame::{self, Broken};

const CONFIG: u8 = 0x41;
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
const MAX_FRAME: usize = (1 << 20) + (1 << 10);
const MAX_MODULE: u32 = 256 << 10;
/// A call with the longest payload any domain admits.
const MAX_INPUT: u32 = 141 + (15 << 10);
const MAX_NETWORK_NAME: usize = 256;
const MEMORY_LIMITS: std::ops::RangeInclusive<u64> = 768 << 20..=8 << 30;
/// How much code a runtime compiles before a new one takes its place.
const MAX_COMPILED: usize = 16 << 20;

/// The channel is at its end, or the configuration is one this program refuses.
const EXIT_BROKEN: u8 = 1;
const EXIT_CONFIG: u8 = 78;

const GONE: Halt = Halt("the channel to the gateway is broken");

/// The gateway's end of one simulation.
struct Gateway<R, W> {
    from: RefCell<R>,
    to: RefCell<W>,
    /// What went wrong. The halt that follows ends the simulation, so there is only
    /// one.
    broken: RefCell<Option<Broken>>,
    /// Every value of this simulation, so that no path is asked for twice.
    values: RefCell<BTreeMap<Path, Option<Vec<u8>>>>,
}

impl<R: Read, W: Write> Gateway<R, W> {
    fn receive(&self) -> Result<(u8, Vec<u8>), Broken> {
        frame::read(&mut *self.from.borrow_mut(), MAX_FRAME)
    }

    fn send(&self, kind: u8, payload: &[u8]) -> Result<(), Broken> {
        frame::write(&mut *self.to.borrow_mut(), kind, payload)
    }

    /// Sends a question and reads its answer. `None` is an answer the gateway does
    /// not have.
    fn ask<T>(
        &self,
        kind: u8,
        question: &[u8],
        answer: u8,
        decode: impl FnOnce(&mut Reader<'_>) -> Result<T, Malformed>,
    ) -> Result<Option<T>, Halt> {
        let reply = self.send(kind, question).and_then(|()| self.receive());
        reply
            .and_then(|(kind, payload)| match (kind, &payload[..]) {
                (UNAVAILABLE, []) => Ok(None),
                (kind, payload) if kind == answer => whole(payload, decode).map(Some),
                _ => Err(Broken::Malformed("the reply answers another question")),
            })
            .map_err(|broken| {
                // The gateway may leave between two simulations, not inside one.
                *self.broken.borrow_mut() = Some(match broken {
                    Broken::Closed => Broken::Io(io::ErrorKind::UnexpectedEof.into()),
                    broken => broken,
                });
                GONE
            })
    }
}

/// Decodes a payload to its last byte.
fn whole<T>(
    payload: &[u8],
    decode: impl FnOnce(&mut Reader<'_>) -> Result<T, Malformed>,
) -> Result<T, Broken> {
    let mut reader = Reader(payload);
    decode(&mut reader)
        .and_then(|value| reader.end().map(|()| value))
        .map_err(|Malformed| Broken::Malformed("a payload is malformed"))
}

fn ensure(holds: bool) -> Result<(), Malformed> {
    if holds { Ok(()) } else { Err(Malformed) }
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
        let value = self
            .ask(READ_REQUEST, path, VALUE, |reader| {
                optional(reader, MAX_VALUE)
            })?
            .ok_or(Halt("a state read is unavailable"))?;
        self.values.borrow_mut().insert(*path, value.clone());
        Ok(value)
    }
}

impl<R: Read, W: Write> Sources for Gateway<R, W> {
    fn module(&self, hash: &Hash) -> Result<Option<Vec<u8>>, Halt> {
        self.ask(CODE_REQUEST, hash, CODE, |reader| {
            let module = optional(reader, MAX_MODULE)?;
            ensure(module.as_ref().is_none_or(|module| !module.is_empty()))?;
            Ok(module)
        })?
        .ok_or(Halt("the code of a contract is unavailable"))
    }
}

impl<R: Read, W: Write> Caps for Gateway<R, W> {
    fn max_batch_withdrawals(&self, assets: &[AssetId]) -> Result<Vec<U256>, Halt> {
        let count = assets.len() as u16;
        let question = [&count.to_be_bytes()[..], &assets.concat()].concat();
        self.ask(CAP_REQUEST, &question, CAPS, |reader| {
            ensure(reader.u16()? == count)?;
            assets.iter().map(|_| reader.array()).collect()
        })?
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

/// Serves simulations until the gateway closes the channel. Returns the exit
/// status of the process.
pub fn serve(from: impl Read + 'static, to: impl Write + 'static) -> u8 {
    let gateway = Rc::new(Gateway {
        from: RefCell::new(BufReader::new(from)),
        to: RefCell::new(to),
        broken: RefCell::new(None),
        values: RefCell::new(BTreeMap::new()),
    });
    let config = gateway.receive().and_then(|(kind, payload)| match kind {
        CONFIG => whole(&payload, Config::decode),
        _ => Err(Broken::Malformed("the first frame is no configuration")),
    });
    let config = match config {
        Ok(config) => config,
        Err(broken) => {
            eprintln!("simulator: no configuration: {broken:?}");
            return EXIT_BROKEN;
        }
    };
    let name = format!("simulator {}", config.domain);
    // Nobody has reviewed this program.
    let network = match String::from_utf8(config.network) {
        Ok(network) if network != "mainnet" => network,
        _ => {
            eprintln!("{name}: this program refuses the network");
            return EXIT_CONFIG;
        }
    };

    let new_runtime = || Runtime::new(&network).with_sources(gateway.clone());
    let mut runtime = new_runtime();
    let mut session = || -> Result<(), Broken> {
        gateway.send(READY, &[])?;
        loop {
            let (context, input) = match gateway.receive()? {
                (SIMULATE, payload) => {
                    whole(&payload, |reader| decode_input(reader, config.runtime))?
                }
                _ => return Err(Broken::Malformed("a frame between two simulations")),
            };
            gateway.values.borrow_mut().clear();
            let outcome = simulate(&mut runtime, &gateway, &context, &input);
            if let Some(broken) = gateway.broken.take() {
                return Err(broken);
            }
            match outcome {
                Ok(result) => gateway.send(RESULT, &result)?,
                Err(Halt(reason)) => {
                    let len = (reason.len() as u16).to_be_bytes();
                    gateway.send(FAILED, &[&len, reason.as_bytes()].concat())?;
                }
            }
            if runtime.compiled_bytes() > MAX_COMPILED {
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
