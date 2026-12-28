//! The worker that applies batches: the boundary R13 of zeno-docs decided, and
//! `EXECUTOR.md` § 3 states. The domain worker feeds it the inputs of a batch and
//! says where it ends. Every input is answered at once, and the state after a batch
//! stays pending until the domain worker accepts its root.
//!
//! | Frame | Carries |
//! |---|---|
//! | `Open` → `Hello` | domain, network, directory → revision, genesis root, anchor |
//! | `Begin` | batch id, root before it, submitter, input chain before it |
//! | `Input` → `Result`, `Witness`*, `InputEnd` | record, `RuntimeConfig`, chunked payload → index, result, receipt; the entries of the bundle; index and how many entries |
//! | `L1Request` → `L1Read` | momentum hash, assets → header, and each cap with its proof |
//! | `End` → `BatchResult` | index of the last input → root after it, receipt root, outbox root, asset flows, fees, input chain after it |
//! | `Accept` → `Accepted` | a root, durable once it is answered |
//! | `Read` → `Value`, `Prove` → `Proofs` | a root and paths |
//! | `Progress` | nothing, before `Hello` and `Accepted`: a large state takes a while |
//! | `Failed` | a kind and a message, in the place of any answer |
//!
//! R13 names all of these but `Open`, `Accepted` and `Progress`: the worker has to
//! know where its state is before it can say `Hello`, the domain worker when a root
//! is durable, and whoever watches over both that the worker is not stuck.

use std::{
    cell::RefCell,
    collections::BTreeMap,
    fmt::Display,
    io::{ErrorKind, Read, Write},
    path::PathBuf,
    rc::Rc,
};

use zeno_wasm_runtime::{
    Address, Admitted, AssetId, CapRead, Caps, Context, EMPTY, Halt, Hash, InputRecord, Malformed,
    Path, Reader, Runtime, RuntimeConfig, Session, Sources, U256, sha3,
};

use crate::{
    EXIT_BROKEN, EXIT_CONFIG, EXIT_HALTED,
    channel::{Channel, ensure, whole},
    frame::Broken,
    limit,
    log::{Contents, Log},
    max_compiled, network,
    roots::Roots,
};

pub const OPEN: u8 = 0x01;
const BEGIN: u8 = 0x02;
const INPUT: u8 = 0x03;
const L1_READ: u8 = 0x04;
const L1_UNAVAILABLE: u8 = 0x05;
const END: u8 = 0x06;
const ACCEPT: u8 = 0x07;
const READ: u8 = 0x08;
const PROVE: u8 = 0x09;

const HELLO: u8 = 0x81;
const L1_REQUEST: u8 = 0x82;
const RESULT: u8 = 0x83;
const WITNESS: u8 = 0x84;
const INPUT_END: u8 = 0x85;
const BATCH_RESULT: u8 = 0x86;
const ACCEPTED: u8 = 0x87;
const VALUE: u8 = 0x88;
const PROOFS: u8 = 0x89;
const FAILED: u8 = 0x8A;
const PROGRESS: u8 = 0x8B;

/// No frame has more than one item of 1 MiB.
pub const MAX_FRAME: usize = 2 << 20;
const MAX_PAYLOAD: u32 = 1 << 20;
const MAX_RECORD: u32 = 32 << 10;
const MAX_NETWORK_NAME: u32 = 256;
const MAX_DIRECTORY: u32 = 4096;
/// Settlement takes no more into a batch.
const MAX_INPUTS: usize = 64;
/// A proof has at most 8 293 bytes.
const MAX_PATHS: usize = 128;

/// What `Failed` says went wrong.
#[derive(Clone, Copy)]
enum Failure {
    /// The root is neither the anchor nor pending. The worker goes on.
    UnknownRoot = 1,
    /// The request is not one the worker can be asked for now.
    Refused = 2,
    /// The batch cannot be applied: a fault that no other try takes away.
    Halted = 3,
    /// L1 could not be read, or the log not be written. A new worker may do it.
    Unavailable = 4,
}

struct Opening {
    domain: u32,
    network: Vec<u8>,
    directory: PathBuf,
}

impl Opening {
    fn decode(reader: &mut Reader<'_>) -> Result<Self, Malformed> {
        let domain = reader.u32()?;
        let network = reader.bytes(MAX_NETWORK_NAME)?.to_vec();
        let directory = str::from_utf8(reader.bytes(MAX_DIRECTORY)?).map_err(|_| Malformed)?;
        ensure(!network.is_empty() && !directory.is_empty())?;
        let directory = directory.into();
        Ok(Self {
            domain,
            network,
            directory,
        })
    }
}

/// The batch that is under way.
struct Open {
    session: Session,
    before: Hash,
    submitter: Address,
    /// The input chain before the first input and after each.
    chain: Vec<(u64, Hash)>,
}

/// Every module the domain has deployed, by its hash.
#[derive(Default)]
struct Modules(RefCell<BTreeMap<Hash, Vec<u8>>>);

impl Sources for Modules {
    fn module(&self, hash: &Hash) -> Result<Option<Vec<u8>>, Halt> {
        Ok(self.0.borrow().get(hash).cloned())
    }
}

/// Asks the domain worker for the caps of one input and checks them against its
/// momentum.
struct L1<'a, R, W> {
    channel: &'a Channel<R, W>,
    domain: u32,
    momentum: Hash,
    unavailable: RefCell<bool>,
}

impl<R: Read, W: Write> Caps for L1<'_, R, W> {
    fn max_batch_withdrawals(&self, assets: &[AssetId]) -> Result<Vec<U256>, Halt> {
        let mut question = self.momentum.to_vec();
        question.extend((assets.len() as u16).to_be_bytes());
        question.extend(assets.concat());
        let decode = |reader: &mut Reader<'_>| CapRead::decode(reader, assets.len());
        let answer = (L1_READ, L1_UNAVAILABLE);
        let read = self.channel.ask((L1_REQUEST, &question), answer, decode)?;
        let Some(read) = read else {
            self.unavailable.replace(true);
            return Err(Halt("the domain worker could not read L1"));
        };
        read.verify(&self.momentum, self.domain, assets)
    }
}

/// Why the worker ends.
enum Stop {
    Broken(Broken),
    /// The domain worker was told.
    Failed(Failure, String),
}

impl From<Broken> for Stop {
    fn from(broken: Broken) -> Self {
        Self::Broken(broken)
    }
}

struct Worker<R, W> {
    channel: Channel<R, W>,
    domain: u32,
    network: String,
    runtime: Runtime,
    modules: Rc<Modules>,
    /// The modules deployed since the anchor last moved.
    deployed: Vec<Vec<u8>>,
    roots: Roots,
    log: Log,
    open: Option<Open>,
    max_compiled: usize,
}

fn refused<T>(why: impl Display) -> Result<T, Stop> {
    Err(Stop::Failed(Failure::Refused, why.to_string()))
}

impl<R: Read, W: Write> Worker<R, W> {
    fn new_runtime(network: &str, modules: &Rc<Modules>) -> Runtime {
        Runtime::new(network).with_sources(modules.clone())
    }

    fn unknown_root(&self) -> Result<(), Stop> {
        let message = b"the root is neither the anchor nor pending";
        let payload = [&[Failure::UnknownRoot as u8][..], &sized(message)].concat();
        Ok(self.channel.send(FAILED, &payload)?)
    }

    fn begin(&mut self, payload: &[u8]) -> Result<(), Stop> {
        let (batch, before, submitter, chain) = whole(payload, |reader| {
            Ok((
                reader.u64()?,
                reader.array()?,
                reader.array()?,
                reader.array()?,
            ))
        })?;
        // A batch that was under way is given up.
        self.open = None;
        let Some((state, tree)) = self.roots.state(&before) else {
            return self.unknown_root();
        };
        self.open = Some(Open {
            session: Session::new(state, tree, batch),
            before,
            submitter,
            chain: vec![(0, chain)],
        });
        Ok(())
    }

    fn input(&mut self, payload: &[u8]) -> Result<(), Stop> {
        let (record, config, chunks) = whole(payload, |reader| {
            let record = InputRecord::decode(reader.bytes(MAX_RECORD)?)?;
            let config = RuntimeConfig::decode(reader.take(40)?)?;
            Ok((record, config, reader.bytes(MAX_PAYLOAD)?.to_vec()))
        })?;
        let Some(open) = &mut self.open else {
            return refused("an input without a batch");
        };
        if open.session.inputs() == MAX_INPUTS {
            return refused("a batch has at most 64 inputs");
        }
        let admitted = Admitted {
            context: Context {
                input_index: record.input_index,
                momentum_height: record.momentum_height,
                momentum_time: record.momentum_time,
                momentum_hash: record.momentum_hash,
                sender: record.sender,
                config,
                source_data: chunks,
            },
            payload: record.input.clone(),
            ordinal: record.ordinal,
            used_plasma: record.used_plasma,
            fee: record.fee,
            caps: BTreeMap::new(),
        };
        // Another runtimeConfig than the record names has another hash, and an input
        // that is not canonical another encoding.
        if admitted.record().as_ref() != Ok(&record) {
            return refused("the record is not the one of this input and runtimeConfig");
        }

        let l1 = L1 {
            channel: &self.channel,
            domain: self.domain,
            momentum: record.momentum_hash,
            unavailable: RefCell::new(false),
        };
        let applied = open.session.apply(&mut self.runtime, &admitted, &l1);
        let (bundled, receipt) = match applied {
            Ok(applied) => applied,
            Err(Halt(why)) => {
                if let Some(broken) = self.channel.take_broken() {
                    return Err(broken.into());
                }
                let kind = if l1.unavailable.take() {
                    Failure::Unavailable
                } else {
                    Failure::Halted
                };
                return Err(Stop::Failed(kind, why.to_owned()));
            }
        };
        let index = record.input_index.to_be_bytes();
        let result = [&index[..], &sized(&bundled.result), &sized(&receipt)].concat();
        self.channel.send(RESULT, &result)?;
        for witness in &bundled.witnesses {
            self.channel.send(WITNESS, &witness.encode())?;
        }
        let count = (bundled.witnesses.len() as u32).to_be_bytes();
        self.channel
            .send(INPUT_END, &[&index[..], &count].concat())?;

        let chain = record.chain(&open.chain.last().expect("the first one is there").1);
        open.chain.push((record.input_index, chain));
        for module in self.runtime.take_sources() {
            self.deployed.push(module.clone());
            self.modules.0.borrow_mut().insert(sha3(&[&module]), module);
        }
        if self.runtime.compiled_bytes() > self.max_compiled {
            self.runtime = Self::new_runtime(&self.network, &self.modules);
        }
        Ok(())
    }

    fn end(&mut self, payload: &[u8]) -> Result<(), Stop> {
        let last = whole(payload, |reader| reader.u64())?;
        let Some(open) = self.open.take() else {
            return refused("the end of no batch");
        };
        let inputs = open.chain[1..].iter();
        let Some((_, chain)) = inputs.rev().find(|(index, _)| *index == last) else {
            return refused("the batch has no such input");
        };
        let ended = match open.session.end(self.domain, open.submitter, last) {
            Ok(ended) => ended,
            Err(Halt(why)) => return Err(Stop::Failed(Failure::Halted, why.to_owned())),
        };
        let of = &ended.batch.commitment;
        let mut result = [of.state_after, of.receipts, of.outbox].concat();
        result.extend((of.flows.len() as u32).to_be_bytes());
        for flow in &of.flows {
            result.extend([flow.asset, flow.deposited, flow.withdrawn].concat());
        }
        result.extend([of.fees, *chain].concat());
        self.roots.add(open.before, ended.writes, ended.tree);
        Ok(self.channel.send(BATCH_RESULT, &result)?)
    }

    fn accept(&mut self, payload: &[u8]) -> Result<(), Stop> {
        let root = whole(payload, |reader| reader.array())?;
        // The state a batch runs on must not move under it.
        if self.open.is_some() {
            return refused("a batch is under way");
        }
        let Some(writes) = self.roots.writes(&root) else {
            return self.unknown_root();
        };
        if root != self.roots.anchor() {
            let deployed = std::mem::take(&mut self.deployed);
            let mut durable = self.log.append(&root, &writes, &deployed);
            self.roots.accept(&root, writes);
            if durable.is_ok() && self.log.is_long() {
                let modules = self.modules.0.borrow();
                let progress = || drop(self.channel.send(PROGRESS, &[]));
                durable = (self.log).compact(self.roots.store(), modules.values(), progress);
            }
            if let Err(error) = durable {
                let why = format!("the log cannot be written: {error}");
                return Err(Stop::Failed(Failure::Unavailable, why));
            }
        }
        Ok(self.channel.send(ACCEPTED, &root)?)
    }

    fn read(&self, payload: &[u8]) -> Result<(), Stop> {
        let (root, path) = whole(payload, |reader| Ok((reader.array()?, reader.array()?)))?;
        let Some((state, _)) = self.roots.state(&root) else {
            return self.unknown_root();
        };
        let value = held(state.read(&path))?;
        let mut answer = vec![u8::from(value.is_some())];
        answer.extend(sized(&value.unwrap_or_default()));
        Ok(self.channel.send(VALUE, &answer)?)
    }

    fn prove(&self, payload: &[u8]) -> Result<(), Stop> {
        let (root, paths) = whole(payload, |reader| {
            let root = reader.array()?;
            let count = usize::from(reader.u16()?);
            ensure((1..=MAX_PATHS).contains(&count))?;
            let paths = (0..count).map(|_| reader.array());
            Ok((root, paths.collect::<Result<Vec<Path>, _>>()?))
        })?;
        let Some((_, tree)) = self.roots.state(&root) else {
            return self.unknown_root();
        };
        let mut answer = (paths.len() as u16).to_be_bytes().to_vec();
        for path in &paths {
            let (leaf, proof) = held(tree.prove(path))?;
            answer.push(u8::from(leaf.is_some()));
            if let Some(leaf) = leaf {
                answer.extend(leaf.len.to_be_bytes());
                answer.extend(leaf.value_hash);
            }
            answer.extend(sized(&proof));
        }
        Ok(self.channel.send(PROOFS, &answer)?)
    }

    fn serve(&mut self) -> Result<(), Stop> {
        let revision = concat!("zeno-wasm-worker ", env!("CARGO_PKG_VERSION"));
        let hello = [
            &sized(revision.as_bytes())[..],
            &EMPTY,
            &self.roots.anchor(),
        ]
        .concat();
        self.channel.send(HELLO, &hello)?;
        loop {
            let (kind, payload) = self.channel.receive()?;
            match kind {
                BEGIN => self.begin(&payload)?,
                INPUT => self.input(&payload)?,
                END => self.end(&payload)?,
                ACCEPT => self.accept(&payload)?,
                READ => self.read(&payload)?,
                PROVE => self.prove(&payload)?,
                _ => return Err(Broken::Malformed("no request has this kind").into()),
            }
        }
    }
}

/// The whole state is here, so a read of it does not fail.
fn held<T>(read: Result<T, Halt>) -> Result<T, Stop> {
    read.map_err(|Halt(why)| Stop::Failed(Failure::Halted, why.to_owned()))
}

/// Bytes behind their length.
fn sized(bytes: &[u8]) -> Vec<u8> {
    [&(bytes.len() as u32).to_be_bytes(), bytes].concat()
}

/// Serves a domain worker until it closes the channel. `open` is the first frame.
/// Returns the exit status of the process.
pub fn serve(channel: Channel<impl Read, impl Write>, open: &[u8]) -> u8 {
    let opening = match whole(open, Opening::decode) {
        Ok(opening) => opening,
        Err(broken) => {
            eprintln!("worker: no configuration: {broken:?}");
            return EXIT_BROKEN;
        }
    };
    let name = format!("worker {}", opening.domain);
    let Some(network) = network(opening.network) else {
        eprintln!("{name}: this program refuses the network");
        return EXIT_CONFIG;
    };
    // When nobody hears it, nobody waits either, and the answer to `Open` fails.
    let progress = || drop(channel.send(PROGRESS, &[]));
    let opened = Log::open(&opening.directory, opening.domain, &network, progress);
    let (mut log, contents) = match opened {
        Ok(opened) => opened,
        Err(error) => {
            eprintln!("{name}: the state cannot be opened: {error}");
            // Another try does not change what is in the log.
            return match error.kind() {
                ErrorKind::InvalidData => EXIT_CONFIG,
                _ => EXIT_BROKEN,
            };
        }
    };
    log.compact_above = limit("ZENO_TEST_COMPACT_ABOVE", log.compact_above);
    if contents.dropped > 0 {
        eprintln!(
            "{name}: the last {} bytes of the log are of no whole entry",
            contents.dropped
        );
    }
    let Contents { state, modules, .. } = contents;
    let modules = modules.into_iter().map(|module| (sha3(&[&module]), module));
    let modules = Rc::new(Modules(RefCell::new(modules.collect())));
    let mut worker = Worker {
        channel,
        domain: opening.domain,
        runtime: Worker::<&[u8], Vec<u8>>::new_runtime(&network, &modules),
        network,
        modules,
        deployed: Vec::new(),
        roots: Roots::new(state),
        log,
        open: None,
        max_compiled: max_compiled(),
    };
    match worker.serve() {
        Ok(()) | Err(Stop::Broken(Broken::Closed)) => 0,
        Err(Stop::Broken(broken)) => {
            eprintln!("{name}: {broken:?}");
            EXIT_BROKEN
        }
        Err(Stop::Failed(kind, why)) => {
            eprintln!("{name}: {why}");
            // The channel may be gone as well, and the exit status says enough.
            let _ = (worker.channel).send(
                FAILED,
                &[&[kind as u8][..], &sized(why.as_bytes())].concat(),
            );
            match kind {
                Failure::Halted => EXIT_HALTED,
                _ => EXIT_BROKEN,
            }
        }
    }
}
