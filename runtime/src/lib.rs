//! What zeno-executor does with one input of the WASM domain: a call, a deposit,
//! a deployment, an upgrade, a change of ownership or a purchase of storage.
//!
//! It follows `plugins/wasm` of zeno-executor at `f229340` (release 0.1.1,
//! `metering_version = 1`), with wasmi in the place of wazero. The deployment
//! pipeline is the crate beside it, `zeno-wasm-instrument`.
//!
//! Above that stand the batches (`Driver`) and their check without a state
//! (`replay`), and below it the state tree with its proofs (`Tree`).
//!
//! The library is `no_std` and needs an allocator: no clock, no file and no map
//! with a random order can get into it.

#![no_std]
#![forbid(unsafe_code)]
#![deny(clippy::float_arithmetic)]

extern crate alloc;
#[cfg(test)]
extern crate std;

mod batch;
mod bundle;
mod codec;
mod commit;
mod deployer;
pub mod engine;
mod gas;
mod key;
mod l1;
mod settle;
mod state;
mod tree;
mod u256;

use alloc::{collections::BTreeMap, rc::Rc, vec, vec::Vec};

use codec::Input;
use settle::{Quota, Settlement};
use u256::ZERO;
use zeno_wasm_instrument::{Shape, derive};

pub use batch::{
    Admitted, Batch, Commitment, Driver, Ended, Flow, Limits, Relayed, Session, relayed, replay,
};
pub use bundle::{Bounds, Record};
pub use codec::{
    Address, AssetId, Event, ExecutionResult, Hash, InputRecord, Malformed, Message, Path, Reader,
    RuntimeConfig, Target, Write, chunks_hash,
};
pub use commit::{in_list, list_proofs, receipt, sha3, sidecar, state_root};
pub use key::path;
pub use l1::{CapRead, MomentumHeader, cap_path};
pub use state::{Held, Observed, Overlay, State, Store, Witness, Writes};
pub use tree::{Claim, EMPTY, Leaf, Refused, Tree};
pub use u256::U256;

const CONTEXT_VERSION: u16 = 1;
/// The widest leaf the runtime writes itself.
const MIN_STATE_VALUE_SIZE: u32 = 32;

/// A fault of the node, not of the input: the batch stops, and the input has no
/// receipt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Halt(pub &'static str);

/// How an input ended. The numbers are the receipt's.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Status {
    Success = 0,
    Revert = 1,
    OutOfGas = 2,
    RuntimeFault = 3,
    ValidationFailed = 4,
    ResultTooLarge = 5,
    Unauthorized = 6,
    UnsupportedOperation = 7,
    StorageQuotaExceeded = 8,
}

/// Everything one input commits.
#[derive(Clone, Debug)]
pub struct Effects {
    pub status: Status,
    pub gas_used: u64,
    pub contract: Hash,
    pub code_hash: Hash,
    /// 0 unless the status is `Revert`.
    pub abort_code: i32,
    pub claimed: U256,
    /// By path, ascending.
    pub writes: Vec<Write>,
    pub events: Vec<Event>,
    pub outbox: Vec<Message>,
    pub return_data: Vec<u8>,
}

impl Effects {
    fn of(status: Status) -> Self {
        Self {
            status,
            gas_used: 0,
            contract: ZERO,
            code_hash: ZERO,
            abort_code: 0,
            claimed: ZERO,
            writes: Vec::new(),
            events: Vec::new(),
            outbox: Vec::new(),
            return_data: Vec::new(),
        }
    }
}

/// What L1 says about an input besides its encoding.
#[derive(Clone, Debug)]
pub struct Context {
    pub input_index: u64,
    pub momentum_height: u64,
    pub momentum_time: u64,
    pub momentum_hash: Hash,
    pub sender: Address,
    pub config: RuntimeConfig,
    /// The bytes of a chunked input. Empty for every other one.
    pub source_data: Vec<u8>,
}

/// What Settlement lets one batch withdraw.
pub trait Caps {
    /// The cap of each asset, in the order asked for.
    fn max_batch_withdrawals(&self, assets: &[AssetId]) -> Result<Vec<U256>, Halt>;
}

/// An asset that is not in the map has the cap 0.
impl Caps for BTreeMap<AssetId, U256> {
    fn max_batch_withdrawals(&self, assets: &[AssetId]) -> Result<Vec<U256>, Halt> {
        let cap = |asset| self.get(asset).copied().unwrap_or(ZERO);
        Ok(assets.iter().map(cap).collect())
    }
}

/// Where a runtime finds the module of a contract that it did not deploy itself.
pub trait Sources {
    /// The module with this SHA3-256, as it was deployed.
    fn module(&self, hash: &Hash) -> Result<Option<Vec<u8>>, Halt>;
}

struct Deployed {
    shape: Shape,
    module: wasmi::Module,
}

/// The WASM domain of one network, with the code it has seen.
pub struct Runtime {
    chain_id: Hash,
    engine: wasmi::Engine,
    /// Modules as they were deployed, by their hash.
    sources: BTreeMap<Hash, Vec<u8>>,
    elsewhere: Option<Rc<dyn Sources>>,
    /// Instrumented modules, by their `CodeHash`.
    deployed: BTreeMap<Hash, Deployed>,
    compiled_bytes: usize,
}

impl Runtime {
    pub fn new(network: &str) -> Self {
        Self {
            chain_id: sha3(&[b"ZENON_WASM_L2:", network.as_bytes()]),
            engine: engine::engine(),
            sources: BTreeMap::new(),
            elsewhere: None,
            deployed: BTreeMap::new(),
            compiled_bytes: 0,
        }
    }

    /// Asks `sources` for every module this runtime neither deployed nor was given.
    /// It keeps the answers in their compiled form only.
    pub fn with_sources(mut self, sources: Rc<dyn Sources>) -> Self {
        self.elsewhere = Some(sources);
        self
    }

    /// Takes the modules this runtime deployed or was given since the last call, for
    /// somebody who gives them back through `with_sources`.
    pub fn take_sources(&mut self) -> Vec<Vec<u8>> {
        core::mem::take(&mut self.sources).into_values().collect()
    }

    /// The length of all modules compiled so far. The engine frees none of them
    /// before it goes, so whoever runs any contract that is asked for has to start
    /// with a new runtime from time to time.
    pub fn compiled_bytes(&self) -> usize {
        self.compiled_bytes
    }

    /// Adds a module that was deployed before this runtime existed.
    pub fn add_source(&mut self, module: Vec<u8>) {
        self.sources.insert(sha3(&[&module]), module);
    }

    /// Runs one input. `payload` is its canonical encoding. The effects are what
    /// the receipt commits, with the hash the receipt names the input by.
    pub fn apply(
        &mut self,
        state: &mut Observed,
        context: &Context,
        caps: &dyn Caps,
        payload: &[u8],
    ) -> Result<(Effects, Hash), Halt> {
        if context.config.max_state_value_size < MIN_STATE_VALUE_SIZE {
            return Err(Halt(
                "max_state_value_size is below the runtime's own leaves",
            ));
        }
        let input = Input::decode(payload, &context.config)
            .map_err(|Malformed| Halt("the input is not canonical"))?;
        let input_hash = sha3(&[codec::canonical(&input, payload)]);
        let chunked = matches!(input, Input::Chunked { .. });
        if chunked == context.source_data.is_empty() && !matches!(input, Input::Unsupported) {
            return Err(Halt(
                "source data belongs to a chunked input and to no other",
            ));
        }

        let effects = match input {
            Input::Unsupported => Effects::of(Status::UnsupportedOperation),
            Input::BuyStorage { contract, bytes } => buy_storage(state, contract, bytes)?,
            Input::Call(call) if call.contract == deployer::address() => {
                self.deployer(state, context, &call, false)?
            }
            Input::Call(call) => self.call(state, context, caps, &call, true)?,
            Input::Chunked {
                mut call,
                payload_hash,
                total_size,
                chunks_hash,
            } => {
                let data = &context.source_data;
                // Other bytes than the ones Settlement accepted are no input.
                if codec::chunks_hash(data) != chunks_hash {
                    return Err(Halt("the source data is not the accepted chunks"));
                }
                let intact = data.len() as u64 == total_size && sha3(&[data]) == payload_hash;
                call.payload = data.clone();
                match (call.contract == deployer::address(), intact) {
                    (true, true) => self.deployer(state, context, &call, true)?,
                    (true, false) => Effects::of(Status::ValidationFailed),
                    (false, _) => self.call(state, context, caps, &call, intact)?,
                }
            }
        };
        Ok((effects, input_hash))
    }

    fn call(
        &mut self,
        state: &mut Observed,
        context: &Context,
        caps: &dyn Caps,
        call: &codec::Call,
        intact: bool,
    ) -> Result<Effects, Halt> {
        // Both are read whatever follows, so the witness does not depend on it.
        let code_hash = state.read(&path(&call.contract, key::CODE_HASH))?;
        let pre_code_hash = state.read(&path(&call.contract, key::PRE_CODE_HASH))?;
        let (code_hash, pre_code_hash) = (hash_leaf(code_hash)?, hash_leaf(pre_code_hash)?);
        if call.plasma_limit > context.config.max_input_gas {
            return Err(Halt(
                "Settlement admits no plasma_limit above max_input_gas",
            ));
        }

        let settlement = Settlement {
            config: &context.config,
            caps,
            input_index: context.input_index,
            sender: context.sender,
            call,
            code_hash: code_hash.unwrap_or(ZERO),
        };
        let Some(code_hash) = code_hash.filter(|_| intact) else {
            return Ok(settlement.fail(Status::ValidationFailed, 0));
        };

        let frame = frame(&self.chain_id, context, call, &code_hash);
        let Deployed { shape, module } = self.load(code_hash, pre_code_hash)?;
        let load = gas::load(shape);
        let Some(budget) = call.plasma_limit.checked_sub(load) else {
            return Ok(settlement.fail(Status::OutOfGas, call.plasma_limit));
        };
        let limit = context.config.max_return_data;
        let mut outcome = engine::run(module, call.contract, limit, state, &frame, budget)?;
        outcome.gas_used += load;
        settlement.settle(state, outcome)
    }

    /// The module behind a `CodeHash`, derived again from its source when this
    /// runtime has not run it yet.
    fn load(&mut self, code_hash: Hash, pre_code_hash: Option<Hash>) -> Result<&Deployed, Halt> {
        if !self.deployed.contains_key(&code_hash) {
            let missing = Halt("the code of a deployed contract is missing");
            let hash = pre_code_hash.ok_or(missing)?;
            let source = match (self.sources.get(&hash), &self.elsewhere) {
                (Some(source), _) => source.clone(),
                (None, Some(sources)) => sources.module(&hash)?.ok_or(missing)?,
                (None, None) => return Err(missing),
            };
            if self.compile(&source) != Some(code_hash) {
                return Err(Halt("a deployed contract's code derives another CodeHash"));
            }
        }
        Ok(&self.deployed[&code_hash])
    }

    /// Runs the deployment pipeline on the module of a deployment and keeps what it
    /// accepts. Returns the `CodeHash`.
    fn derive(&mut self, source: Vec<u8>) -> Option<Hash> {
        let code_hash = self.compile(&source)?;
        self.add_source(source);
        Some(code_hash)
    }

    fn compile(&mut self, source: &[u8]) -> Option<Hash> {
        self.compiled_bytes += source.len();
        let compile = |module: &[u8]| wasmi::Module::new(&self.engine, module).ok();
        let instrumented = derive(source, |module| compile(module).is_some()).ok()?;
        self.compiled_bytes += 2 * instrumented.len();
        let deployed = Deployed {
            shape: Shape::of(&instrumented).expect("the instrumenter wrote it"),
            module: compile(&instrumented)?,
        };
        let code_hash = sha3(&[&instrumented]);
        self.deployed.insert(code_hash, deployed);
        Some(code_hash)
    }
}

/// A leaf that holds a hash.
fn hash_leaf(leaf: Option<Vec<u8>>) -> Result<Option<Hash>, Halt> {
    leaf.map(|leaf| {
        leaf.try_into()
            .map_err(|_| Halt("a hash leaf is not 32 bytes"))
    })
    .transpose()
}

/// The identity of an L1 address in this domain.
fn caller(address: &Address) -> Hash {
    sha3(&[b"L1_CALLER:", address])
}

/// What a contract finds at the start of its memory.
fn frame(chain_id: &Hash, context: &Context, call: &codec::Call, code_hash: &Hash) -> Vec<u8> {
    let mut frame = CONTEXT_VERSION.to_be_bytes().to_vec();
    frame.extend(
        [
            *chain_id,
            caller(&context.sender),
            call.contract,
            *code_hash,
        ]
        .concat(),
    );
    frame.extend(context.momentum_height.to_be_bytes());
    frame.extend(context.momentum_time.to_be_bytes());
    frame.extend(context.momentum_hash);
    frame.extend(context.input_index.to_be_bytes());
    frame.extend([call.asset, call.amount].concat());
    frame.extend((call.payload.len() as u32).to_be_bytes());
    frame.extend(&call.payload);
    frame
}

/// Follows `applyBuyStorage` of `quota.go`.
fn buy_storage(state: &mut Observed, contract: Hash, bytes: u64) -> Result<Effects, Halt> {
    let quota_path = path(&contract, key::QUOTA);
    let code_hash = state.read(&path(&contract, key::CODE_HASH))?;
    let quota = state.read(&quota_path)?;
    let (code_hash, mut quota) = (hash_leaf(code_hash)?, Quota::decode(quota)?);

    let purchased = quota
        .purchased
        .checked_add(bytes)
        .filter(|_| code_hash.is_some());
    let (status, writes) = match purchased {
        None => (Status::ValidationFailed, Vec::new()),
        Some(purchased) => {
            quota.purchased = purchased;
            (Status::Success, vec![(quota_path, Some(quota.encode()))])
        }
    };
    Ok(Effects {
        contract,
        code_hash: code_hash.unwrap_or(ZERO),
        writes,
        ..Effects::of(status)
    })
}
