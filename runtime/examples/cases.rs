//! Writes sequences of inputs, one JSON object a line, each with what this crate
//! makes of it. `go/cases_test.go` gives the same inputs to zeno-executor and
//! compares.
//!
//! ```text
//! cases <first world> <number of worlds> > <file or pipe>
//! cases batches <first world> <number of worlds> > <file or pipe>
//! cases admitted <first world> <number of worlds> > <file or pipe>
//! ```
//!
//! With `batches` a line is a run of inputs and the batches a driver makes of
//! them, for `go/batches_test.go`. Each batch also ran again from its bundle
//! alone. In half of the runs the driver also has to end batches where another
//! executor ended them. `admitted` writes the same with nothing in it that L1 refuses: only
//! inputs change the state, from the empty one on. No such input may halt.
//!
//! A world is a state with a few contracts and what happens to them. Inputs aim
//! at the edge of each rule: many are run once on a copy of the state, and their
//! gas limit, a bound of the domain or a leaf is then set to exactly what the
//! input needs, or to one less.

#[path = "../../examples/corpus/mod.rs"]
mod corpus;

use std::{
    collections::BTreeMap,
    env,
    fmt::Write as _,
    io::{BufWriter, Write, stdout},
    rc::Rc,
    slice,
};

use corpus::Random;
use zeno_wasm_runtime::{
    Address, Admitted, AssetId, Batch, Bounds, Context, Driver, Effects, Halt, Hash, Held, Limits,
    Observed, Record, Runtime, RuntimeConfig, Status, Store, U256, chunks_hash, path, receipt,
    relayed, replay, sha3, sidecar, state_root,
};

type Leaves = BTreeMap<Hash, Vec<u8>>;

const SCRIPT: &str = include_str!("script.wat");
const DEPLOYER: &[u8] = b"ZENON_WASM_L2:deployer";
const MAX: U256 = [0xFF; 32];
const ZERO: U256 = [0; 32];

const DEFAULT: RuntimeConfig = RuntimeConfig {
    max_call_payload: 8 << 10,
    max_input_gas: 100_000_000,
    max_return_data: 4 << 10,
    max_execution_result: 32 << 10,
    max_state_value_size: 16 << 10,
    max_events_per_execution: 64,
    max_event_data_size: 1 << 10,
    max_topics_per_event: 4,
    max_outbox_per_execution: 32,
    max_chunked_payload: 256 << 10,
    storage_fees: 0,
};

/// The module without the names the assembler keeps for people.
fn assemble(text: &str) -> Vec<u8> {
    let module = wat::parse_str(text).expect("the contract assembles");
    let mut out = module[..8].to_vec();
    let mut at = 8;
    while at < module.len() {
        let start = at;
        at += 1;
        let (mut len, mut shift) = (0, 0);
        loop {
            len |= usize::from(module[at] & 0x7F) << shift;
            shift += 7;
            at += 1;
            if module[at - 1] < 0x80 {
                break;
            }
        }
        at += len;
        if module[start] != 0 {
            out.extend(&module[start..at]);
        }
    }
    out
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut text, byte| {
        let _ = write!(text, "{byte:02x}");
        text
    })
}

fn number(value: u128) -> U256 {
    let mut number = ZERO;
    number[16..].copy_from_slice(&value.to_be_bytes());
    number
}

/// One more or one less. It wraps.
fn step(mut value: U256, up: bool) -> U256 {
    for byte in value.iter_mut().rev() {
        let (next, carry) = if up {
            byte.overflowing_add(1)
        } else {
            byte.overflowing_sub(1)
        };
        *byte = next;
        if !carry {
            break;
        }
    }
    value
}

fn half(value: U256) -> U256 {
    let mut out = value;
    for at in (0..32).rev() {
        out[at] = value[at] >> 1 | if at > 0 { value[at - 1] << 7 } else { 0 };
    }
    out
}

fn sized(bytes: &[u8]) -> Vec<u8> {
    [&(bytes.len() as u32).to_be_bytes(), bytes].concat()
}

struct Generator {
    random: Random,
    runtime: Runtime,
    script: Vec<u8>,
    leaves: Leaves,
    /// What the next line sets before its input.
    patch: BTreeMap<Hash, Option<Vec<u8>>>,
    caps: BTreeMap<AssetId, U256>,
    contracts: Vec<Hash>,
    index: u64,
    chain_id: Hash,
    counts: BTreeMap<(&'static str, String), u64>,
    /// Nothing but inputs changes the state any more.
    calm: bool,
    /// Deposits are small and no cap is, so that batches fill up.
    plenty: bool,
    /// More assets than a batch may move.
    many_assets: bool,
    /// Only what L1 admits.
    admitted: bool,
    /// All an asset ever brought in. L1 keeps it below 2^256.
    deposited: BTreeMap<AssetId, U256>,
    run: Option<Run>,
}

/// Inputs on their way into batches.
struct Run {
    first: bool,
    /// What changes before the first of them.
    set: BTreeMap<Hash, Option<Vec<u8>>>,
    inputs: Vec<Admitted>,
    /// The root after the last of them.
    root: Hash,
    runtime: Runtime,
    store: Store,
    /// A halt ended the world.
    over: bool,
}

/// The inputs of a run. L1 has no further one for a moment whenever as many are
/// left as `stops` says, the last of them first.
struct Source<'a> {
    inputs: slice::Iter<'a, Admitted>,
    stops: Vec<usize>,
}

impl Iterator for Source<'_> {
    type Item = Admitted;

    fn next(&mut self) -> Option<Admitted> {
        if self.stops.last() == Some(&self.inputs.len()) {
            self.stops.pop();
            return None;
        }
        self.inputs.next().cloned()
    }
}

const DOMAIN: u32 = 7;
const EXECUTOR: Address = [3; 20];

struct Case {
    context: Context,
    payload: Vec<u8>,
}

impl Generator {
    fn pick<T: Clone>(&mut self, from: &[T]) -> T {
        from[self.random.below(from.len())].clone()
    }

    fn bytes(&mut self, len: usize) -> Vec<u8> {
        (0..len).map(|_| self.random.next() as u8).collect()
    }

    /// One of six addresses. Now and then an embedded contract's, which only the
    /// first byte tells.
    fn sender(&mut self) -> Address {
        let class = u8::from(self.random.chance(6));
        Self::address(class, self.pick(&[1, 2, 3]))
    }

    fn address(class: u8, last: u8) -> Address {
        core::array::from_fn(|at| match at {
            0 => class,
            19 => last,
            _ => 1 - class,
        })
    }

    /// Who may upgrade the contract.
    fn owner(&self, contract: &Hash) -> Option<Address> {
        let owner = self.leaves.get(&path(contract, &[0, 4]))?;
        (0..6)
            .map(|number| Self::address(number / 3, number % 3 + 1))
            .find(|address| sha3(&[b"L1_CALLER:", address])[..] == owner[..])
    }

    fn asset(&mut self) -> AssetId {
        let mut asset = ZERO;
        asset[31] = if self.many_assets {
            self.random.below(19) as u8
        } else {
            self.pick(&[0, 1, 2, 2, 2, 3])
        };
        asset
    }

    fn contract(&mut self) -> Hash {
        match self.random.below(20) {
            0 => [0; 32],
            1 => [9; 32],
            _ => {
                let contracts = self.contracts.clone();
                self.pick(&contracts)
            }
        }
    }

    fn set(&mut self, path: Hash, value: Option<Vec<u8>>) {
        if self.calm {
            return;
        }
        match &value {
            Some(value) => self.leaves.insert(path, value.clone()),
            None => self.leaves.remove(&path),
        };
        self.patch.insert(path, value);
    }

    fn quota(&self, contract: &Hash) -> Option<(u64, u64)> {
        let leaf: [u8; 16] = self
            .leaves
            .get(&path(contract, &[0, 5]))?
            .clone()
            .try_into()
            .ok()?;
        let both = u128::from_be_bytes(leaf);
        Some(((both >> 64) as u64, both as u64))
    }

    fn set_quota(&mut self, contract: &Hash, purchased: u64, used: u64) {
        let leaf = [purchased.to_be_bytes(), used.to_be_bytes()].concat();
        self.set(path(contract, &[0, 5]), Some(leaf));
    }

    fn custody_path(contract: &Hash, asset: &AssetId) -> Hash {
        path(contract, &[&[0, 6], &asset[..]].concat())
    }

    fn custody(&self, contract: &Hash, asset: &AssetId) -> U256 {
        let leaf = self.leaves.get(&Self::custody_path(contract, asset));
        leaf.and_then(|leaf| leaf.clone().try_into().ok())
            .unwrap_or(ZERO)
    }

    /// Something near `value`, or anything.
    fn near(&mut self, value: U256) -> U256 {
        match self.random.below(12) {
            0..=4 => value,
            5 => step(value, true),
            6 => step(value, false),
            7 | 8 => half(value),
            9 => ZERO,
            10 => self.pick(&[number(1), number(1000), MAX, step(MAX, false), half(MAX)]),
            _ => number(self.random.next().into()),
        }
    }

    fn context(&mut self) -> Context {
        self.index += 1 + self.random.below(3) as u64;
        let mut config = DEFAULT;
        if self.admitted && self.random.chance(30) {
            // Any bounds Settlement registers, most of them near their lowest.
            let mut low = |usual: u32| match self.random.below(10) {
                0..=5 => usual,
                6 => 1,
                7 => 1 + self.random.below(40) as u32,
                _ => 1 + self.random.below(1000) as u32,
            };
            config = RuntimeConfig {
                max_call_payload: low(8 << 10),
                max_input_gas: 100_000 * u64::from(low(1000)),
                max_return_data: low(4 << 10),
                max_execution_result: low(32 << 10),
                max_state_value_size: low(16 << 10),
                max_events_per_execution: low(64) as u16,
                max_event_data_size: low(1 << 10),
                max_topics_per_event: low(4) as u8,
                max_outbox_per_execution: low(32) as u16,
                max_chunked_payload: low(256 << 10),
                storage_fees: 0,
            };
        } else if self.random.chance(12) {
            let small = |random: &mut Random, max: usize| random.below(max) as u32;
            match self.random.below(10) {
                0 => config.max_state_value_size = 31 + small(&mut self.random, 70),
                1 => config.max_events_per_execution = small(&mut self.random, 4) as u16,
                2 => config.max_event_data_size = small(&mut self.random, 40),
                3 => config.max_topics_per_event = small(&mut self.random, 4) as u8,
                4 => config.max_outbox_per_execution = small(&mut self.random, 4) as u16,
                5 => config.max_return_data = small(&mut self.random, 80),
                6 => config.max_execution_result = 100 + small(&mut self.random, 600),
                7 => config.max_input_gas = self.pick(&[u64::MAX, 1 << 63, 1_000_000, 60_000]),
                8 => config.max_call_payload = small(&mut self.random, 900),
                _ => config.max_chunked_payload = small(&mut self.random, 1200),
            }
        }
        Context {
            input_index: self.index,
            momentum_height: self.random.next() >> 40,
            momentum_time: self.random.next() >> 30,
            momentum_hash: sha3(&[&self.index.to_be_bytes()]),
            sender: self.sender(),
            config,
            source_data: Vec::new(),
        }
    }

    fn head(&mut self, kind: u8) -> Vec<u8> {
        let mut head = vec![kind];
        head.extend(self.bytes(32));
        head
    }

    /// A call with everything in one message.
    fn plain(
        &mut self,
        contract: &Hash,
        limit: u64,
        deposit: (AssetId, U256),
        data: &[u8],
    ) -> Vec<u8> {
        let kind = u8::from(data.is_empty() && self.random.chance(50));
        let mut out = self.head(kind);
        out.extend(contract);
        out.extend(limit.to_be_bytes());
        out.extend([deposit.0, deposit.1].concat());
        if kind == 0 {
            out.extend(sized(data));
        }
        out
    }

    /// A call whose payload came in chunks. Now and then its size, its hash or
    /// the hash of its chunks is another one.
    fn chunked(&mut self, contract: &Hash, limit: u64, data: &[u8]) -> Vec<u8> {
        let mut out = self.head(8);
        out.extend(contract);
        out.extend(limit.to_be_bytes());
        let wrong = self.random.below(60);
        out.extend(if wrong == 0 { [7; 32] } else { sha3(&[data]) });
        out.extend((data.len() as u64 + u64::from(wrong == 1)).to_be_bytes());
        out.extend(if wrong == 2 {
            [7; 32]
        } else {
            chunks_hash(data)
        });
        out
    }

    fn local_key(&mut self) -> Vec<u8> {
        match self.random.below(24) {
            0 => vec![0, self.random.below(8) as u8],
            1 => vec![0, 1 + self.random.below(5) as u8, 0],
            2 => Vec::new(),
            3 => vec![7; 32],
            4 => vec![7; 33],
            _ => vec![b'k', self.random.below(9) as u8],
        }
    }

    fn value(&mut self) -> Option<Vec<u8>> {
        let len = match self.random.below(16) {
            0..=3 => return None,
            4 => 0,
            5 => self.pick(&[1, 31, 32, 33, 64, 65]),
            6 => self.random.below(1500),
            _ => self.random.below(80),
        };
        Some(self.bytes(len))
    }

    /// The blob of a contract that did something, right or not quite.
    fn effects(&mut self, contract: &Hash, index: u64, deposit: (AssetId, U256)) -> Vec<u8> {
        let mut out = vec![0, 1];
        let index = if self.random.chance(1) {
            index + 1
        } else {
            index
        };
        out.extend(index.to_be_bytes());

        let writes = self.random.below(6);
        out.extend((writes as u32).to_be_bytes());
        for _ in 0..writes {
            out.extend(sized(&self.local_key()));
            match self.value() {
                Some(value) => out.extend(sized(&value)),
                None => out.extend([0xFF; 4]),
            }
        }

        let owner = |random: &mut Random| if random.chance(1) { [9; 32] } else { *contract };
        let events = self.pick(&[0, 0, 1, 2, 3]);
        out.extend((events as u32).to_be_bytes());
        for at in 0..events {
            out.extend(owner(&mut self.random));
            out.extend(index.to_be_bytes());
            out.extend((at as u32 + u32::from(self.random.chance(1))).to_be_bytes());
            let topics = if self.random.chance(2) {
                5
            } else {
                self.random.below(5)
            };
            out.extend((topics as u32).to_be_bytes());
            out.extend(self.bytes(32 * topics));
            let len = if self.random.chance(3) {
                self.pick(&[1023, 1024, 1025])
            } else {
                self.random.below(70)
            };
            let data = self.bytes(len);
            out.extend(sized(&data));
        }

        let mut claimed = if self.random.chance(60) {
            deposit.1
        } else {
            self.near(deposit.1)
        };
        // The refund leaves in the asset of a withdrawal, and both together are
        // the most an input can move, or one unit more.
        let full = (deposit.1 != ZERO && self.random.chance(3)).then(|| {
            claimed = ZERO;
            self.set(Self::custody_path(contract, &deposit.0), Some(MAX.to_vec()));
            self.caps.insert(deposit.0, MAX);
            let rest = deposit.1.map(|byte| !byte);
            if self.random.chance(50) {
                rest
            } else {
                step(rest, true)
            }
        });
        let messages = match self.random.below(20) {
            _ if full.is_some() => 1,
            0 => 15 + self.random.below(3),
            1 => 31 + self.random.below(3),
            2..=8 => 1 + self.random.below(4),
            _ => 0,
        };
        // The messages of a long list take one unit each, of assets the contract
        // holds, so that the list can pass: up to 17 assets, or 33 messages.
        let long = messages > 4;
        if long && self.random.chance(80) {
            self.hold_many(contract);
        }
        out.extend((messages as u32).to_be_bytes());
        for at in 0..messages {
            out.extend(owner(&mut self.random));
            out.extend(index.to_be_bytes());
            out.extend((at as u32 + u32::from(self.random.chance(1))).to_be_bytes());
            let mut kind = self.random.below(20) / 3;
            let mut asset = self.asset();
            if long {
                asset[31] = (at % if messages > 17 { 15 } else { 17 }) as u8 + 1;
                if self.random.chance(98) {
                    kind = 1;
                }
            }
            let mut held = self.custody(contract, &asset);
            if asset == deposit.0 && self.random.chance(80) {
                held = add(held, claimed);
            }
            // What the contract does not hold it cannot send: mostly a delivery then.
            if held == ZERO && !long && self.random.chance(85) {
                kind = 0;
            }
            let mut amount = if long { number(1) } else { self.near(held) };
            if let Some(full) = full {
                (kind, asset, amount) = (4, deposit.0, full);
            }
            let mut payload = Vec::new();
            match kind {
                0 => {
                    out.push(0);
                    out.extend(self.bytes(32));
                    let len = if self.random.chance(3) {
                        self.pick(&[8191, 8192, 8193])
                    } else {
                        self.random.below(200)
                    };
                    payload = self.bytes(len);
                }
                1..=3 => {
                    out.push(1);
                    out.extend(self.sender());
                    out.extend([asset, amount].concat());
                }
                4 | 5 => {
                    out.push(2);
                    out.extend([asset, amount].concat());
                }
                _ => {
                    out.push(self.random.below(4) as u8);
                    out.extend([asset, amount].concat());
                }
            }
            if self.random.chance(1) {
                payload = vec![1];
            }
            out.extend(sized(&payload));
        }

        let len = match self.random.below(20) {
            0 => self.pick(&[4095, 4096, 4097]),
            1 => self.random.below(3000),
            _ => self.random.below(60),
        };
        let data = self.bytes(len);
        out.extend(sized(&data));
        out.extend(claimed);

        if self.random.chance(5) {
            match self.random.below(3) {
                0 => out.push(0),
                1 => drop(out.pop()),
                _ => {
                    let at = self.random.below(out.len());
                    out[at] ^= 1 << self.random.below(8);
                }
            }
        }
        out
    }

    /// What the contract does before it returns.
    fn script(&mut self, blob: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        for _ in 0..self.pick(&[0, 0, 1, 2, 4]) {
            let key = self.local_key();
            let with_len = [&[key.len() as u8], &key[..]].concat();
            match self.random.below(12) {
                0..=4 => {
                    out.push(1);
                    out.extend(with_len);
                }
                5..=9 => {
                    out.push(2);
                    let at = self.pick(&[50_000, 50_000, 50_000, 65_536, 65_535, u32::MAX]);
                    let len = self.pick(&[1500, 1500, 1500, 40, 0, 15_537, u32::MAX]);
                    out.extend(at.to_le_bytes());
                    out.extend(len.to_le_bytes());
                    out.extend(with_len);
                }
                10 => {
                    out.push(5);
                    out.extend(self.bytes(2));
                }
                _ => out.extend([6, self.random.below(12) as u8]),
            }
        }
        match self.random.below(40) {
            0 => {
                out.push(3);
                out.extend(self.bytes(4));
                let at = self.pick(&[0, 200, 65_536, 65_535, u32::MAX]);
                let len = self.pick(&[0, 1, 32, 100, 4096, 4097, 200_000, u32::MAX]);
                out.extend(at.to_le_bytes());
                out.extend(len.to_le_bytes());
            }
            1 | 2 => {
                // A read, then an abort that says what it gave.
                let len: u32 = self.pick(&[0, 20, 40, 1500]);
                out.push(2);
                out.extend([50_000u32.to_le_bytes(), len.to_le_bytes()].concat());
                out.extend([2, b'k', self.random.below(9) as u8]);
                out.push(7);
                out.extend(50_000u32.to_le_bytes());
            }
            3 => {
                out.push(4);
                // Refusals, then a pointer and a length: nothing at two places,
                // the longest blob, one byte more, the end of the memory and one
                // byte behind it.
                let page = 1 << 16;
                let values = [
                    i64::MIN,
                    -1,
                    -(1 << 32),
                    0,
                    1 << 32,
                    page,
                    page + 1,
                    page << 32,
                    (page + 1) << 32,
                ];
                let value = match self.random.below(10) {
                    9 => self.random.next() as i64,
                    at => values[at],
                };
                out.extend(value.to_le_bytes());
            }
            4 => out.push(9),
            _ => {
                out.push(0);
                out.extend(blob);
            }
        }
        out
    }

    fn deposit(&mut self) -> (AssetId, U256) {
        if self.random.chance(45) {
            return (ZERO, ZERO);
        }
        let amounts = [
            number(1),
            number(7),
            number(1000),
            number(1 << 90),
            MAX,
            ZERO,
        ];
        let amount = self.pick(&amounts[..if self.plenty { 4 } else { 6 }]);
        (self.asset(), amount)
    }

    fn call(&mut self) -> (&'static str, Case) {
        let mut context = self.context();
        let contract = self.contract();
        let mut deposit = self.deposit();
        let chunked = self.random.chance(15);
        if chunked {
            deposit = (ZERO, ZERO);
        }
        let mut data = if self.random.chance(10) {
            Vec::new()
        } else {
            let blob = self.effects(&contract, context.input_index, deposit);
            self.script(&blob)
        };
        if chunked && self.random.chance(2) {
            // The frame fills the one page the contract starts with, or has one
            // byte more.
            data.resize(65_536 - 254 + self.random.below(2), 0);
        }
        let limit = match self.random.below(30) {
            0 => self.random.next() >> self.random.below(64),
            1 => self.random.below(120_000) as u64,
            2 => context
                .config
                .max_input_gas
                .wrapping_add(self.random.below(2) as u64),
            _ => 10_000_000,
        };
        // Both forms are built from the same random numbers, so a limit can change.
        let form = self.random.next();
        let mut build = |generator: &mut Self, context: &mut Context, limit| {
            let outer = std::mem::replace(&mut generator.random, Random(form));
            let payload = if chunked && !data.is_empty() {
                context.source_data = data.clone();
                generator.chunked(&contract, limit, &data)
            } else {
                generator.plain(&contract, limit, deposit, &data)
            };
            generator.random = outer;
            payload
        };
        let mut payload = build(self, &mut context, limit);

        if self.random.chance(50) {
            let trial = Case {
                context: context.clone(),
                payload: payload.clone(),
            };
            if let Ok((effects, _)) = self.run(&trial).0 {
                self.tighten(&contract, &effects, &mut context, &mut payload, &mut build);
            }
        }
        (
            if chunked { "call in chunks" } else { "call" },
            Case { context, payload },
        )
    }

    /// Sets one bound to what the call needs, or to one less.
    fn tighten(
        &mut self,
        contract: &Hash,
        effects: &Effects,
        context: &mut Context,
        payload: &mut Vec<u8>,
        build: &mut impl FnMut(&mut Self, &mut Context, u64) -> Vec<u8>,
    ) {
        let short = self.random.below(2);
        match self.random.below(6) {
            0 | 1 => {
                let less = if self.random.chance(20) {
                    self.random.below(30_000)
                } else {
                    short
                };
                *payload = build(self, context, effects.gas_used.saturating_sub(less as u64));
            }
            2 => {
                let result = effects.result(&context.config, 0, [ZERO; 2]);
                let len = result.expect("it ran").len() - short;
                context.config.max_execution_result = len as u32;
            }
            3 => {
                let len = effects.return_data.len().saturating_sub(short);
                context.config.max_return_data = len as u32;
            }
            _ => {
                // The quota: what the contract would have after this call.
                let growth: i64 = effects
                    .writes
                    .iter()
                    .filter(|(path, value)| {
                        let own = value.as_ref().or(self.leaves.get(path));
                        *path != crate::path(contract, &[0, 5])
                            && own.is_some_and(|_| !self.is_custody(contract, path))
                    })
                    .map(|(path, value)| {
                        let size = |value: Option<&Vec<u8>>| {
                            value.map_or(0, |value| 64 + value.len() as i64)
                        };
                        size(value.as_ref()) - size(self.leaves.get(path))
                    })
                    .sum();
                if let Some((_, used)) = self.quota(contract)
                    && effects.status == Status::Success
                {
                    let need = used.wrapping_add_signed(growth);
                    self.set_quota(contract, need.wrapping_sub(short as u64), used);
                }
            }
        }
    }

    fn is_custody(&self, contract: &Hash, path: &Hash) -> bool {
        (0..40u8).any(|last| {
            let mut asset = ZERO;
            asset[31] = last;
            Self::custody_path(contract, &asset) == *path
        })
    }

    fn module(&mut self) -> Vec<u8> {
        let mut module = self.script.clone();
        match self.random.below(10) {
            // Other code: another number of pages the memory starts with, or a
            // number of the claim.
            0..=2 => {
                let variants = [
                    ("1 8", "2 8"),
                    ("1 8", "1 9"),
                    ("1 8", "1 1"),
                    ("1 8", "1 8"),
                ];
                let (from, to) = self.pick(&variants);
                module = assemble(&SCRIPT.replace(from, to));
            }
            // The same code with more of what a call pays for before it runs.
            3..=5 => module = self.furnished(),
            8 => module = corpus::programs::program(self.random.next()),
            6 => {
                let at = self.random.below(module.len());
                module[at] = self.random.next() as u8;
            }
            7 => module.truncate(self.random.below(module.len())),
            _ => {}
        }
        module
    }

    /// The script beside globals, a table, data and functions it does not use.
    fn furnished(&mut self) -> Vec<u8> {
        let mut more = String::new();
        for _ in 0..self.random.below(6) {
            more += self.pick(&[
                "(global (mut i64) (i64.const 1))",
                "(global i32 (i32.const -1))",
            ]);
        }
        for _ in 0..self.random.below(4) {
            more += "(func)";
        }
        if self.random.chance(60) {
            let size = 1 + self.random.below(300);
            let _ = write!(more, "(table {size} funcref)");
            for _ in 0..self.random.below(3) {
                let entries = "$claim ".repeat(self.random.below(size.min(40) + 1));
                let _ = write!(more, "(elem (i32.const 0) {entries})");
            }
        }
        for _ in 0..self.random.below(4) {
            let text = "z".repeat(self.random.below(60));
            let _ = write!(more, "(data (i32.const 40000) \"{text}\")");
        }
        let run = "(func (export \"run\")";
        assemble(&SCRIPT.replace(run, &format!("{more} {run}")))
    }

    fn metadata(&mut self) -> Vec<u8> {
        let owner = self.sender();
        match self.random.below(20) {
            0 => [&[0, 1, 0], &owner[..]].concat(),
            1 => [&[0, 1, 1], &[0; 20][..]].concat(),
            2 => [&[0, 2, 1], &owner[..]].concat(),
            3 => [&[0, 1, 2], &owner[..]].concat(),
            4 => [&[0, 1, 1], &owner[..], &[0]].concat(),
            5..=8 => [&[0, 1, 0], &[0; 20][..]].concat(),
            _ => [&[0, 1, 1], &owner[..]].concat(),
        }
    }

    /// A call to `WASM_DEPLOYER`.
    fn deployer(&mut self) -> (&'static str, Case) {
        let mut context = self.context();
        let op = self.pick(&[0, 0, 1, 1, 1, 2, 2, 2, 3]);
        let contract = self.contract();
        if let Some(owner) = self.owner(&contract)
            && self.random.chance(75)
        {
            context.sender = owner;
        }
        let mut data = vec![op];
        match op {
            0 => {
                data.extend(if self.random.chance(3) {
                    contract
                } else {
                    ZERO
                });
                data.extend(sized(&self.metadata()));
                data.extend(sized(&self.module()));
            }
            1 => {
                data.extend(contract);
                data.extend(sized(if self.random.chance(3) { &[1] } else { &[] }));
                data.extend(sized(&self.module()));
            }
            _ => {
                data.extend(contract);
                let owner = if self.random.chance(8) {
                    [0; 20]
                } else {
                    self.sender()
                };
                data.extend(sized(if self.random.chance(3) {
                    &owner[1..]
                } else {
                    &owner
                }));
                data.extend(sized(if self.random.chance(3) { &[1] } else { &[] }));
            }
        }
        if self.random.chance(2) {
            data.push(0);
        }
        let target = sha3(&[DEPLOYER]);
        let plain = self.random.chance(if op == 2 { 70 } else { 8 });
        let payload = if plain {
            let deposit = self.deposit();
            self.plain(&target, 10_000_000, deposit, &data)
        } else {
            let payload = self.chunked(&target, 10_000_000, &data);
            context.source_data = data;
            payload
        };
        let name = ["deploy", "upgrade", "transfer", "no operation"][usize::from(op)];
        (name, Case { context, payload })
    }

    fn storage(&mut self) -> (&'static str, Case) {
        let context = self.context();
        let contract = self.contract();
        let mut payload = self.head(7);
        payload.extend(contract);
        let room = self
            .quota(&contract)
            .map_or(u64::MAX, |(purchased, _)| u64::MAX - purchased);
        let bytes = match self.random.below(12) {
            0 => room,
            1 => room.wrapping_add(1),
            2 => 0,
            3 => self.random.next(),
            _ => self.random.below(3000) as u64,
        };
        payload.extend(bytes.to_be_bytes());
        ("buy storage", Case { context, payload })
    }

    /// Kinds the domain does not serve, and encodings that are not canonical.
    fn odd(&mut self) -> (&'static str, Case) {
        let mut context = self.context();
        if self.random.chance(50) {
            let kind = self.pick(&[2, 3, 4, 5, 6, 9, 255]);
            let mut payload = self.head(kind);
            let tail = self.random.below(40);
            payload.extend(self.bytes(tail));
            if self.random.chance(20) {
                context.source_data = vec![1];
            }
            return ("unknown kind", Case { context, payload });
        }
        let (_, mut case) = match self.random.below(3) {
            0 => self.storage(),
            1 => self.deployer(),
            _ => self.call(),
        };
        match self.random.below(5) {
            0 => case.payload.push(0),
            1 => case.payload.truncate(self.random.below(case.payload.len())),
            2 => case.context.source_data = self.pick(&[vec![], vec![1]]),
            _ => {
                let at = self.random.below(case.payload.len().min(150));
                case.payload[at] ^= 1 << self.random.below(8);
            }
        }
        ("not canonical", case)
    }

    /// Changes a leaf no input can change that way.
    fn disturb(&mut self) {
        let contract = self.contract();
        let asset = self.asset();
        match self.random.below(10) {
            0 => {
                let local = self.random.below(5) as u8 + 1;
                let len = self.pick(&[0, 1, 15, 16, 17, 31, 33]);
                let value = self.bytes(len);
                self.set(path(&contract, &[0, local]), Some(value));
            }
            1 => {
                let len = self.pick(&[0, 31, 33]);
                let value = self.bytes(len);
                self.set(Self::custody_path(&contract, &asset), Some(value));
            }
            2 => self.set_quota(&contract, u64::MAX, u64::MAX - 100),
            3 => self.set_quota(&contract, 1000, 0),
            4 => self.set(path(&contract, &[0, 5]), None),
            5 => {
                // Less than it uses: it may shrink, and not grow.
                if let Some((_, used)) = self.quota(&contract) {
                    self.set_quota(&contract, used / 2, used);
                }
            }
            _ => {
                let balance = self.pick(&[number(1), number(5000), MAX, step(MAX, false)]);
                self.set(
                    Self::custody_path(&contract, &asset),
                    Some(balance.to_vec()),
                );
            }
        }
    }

    fn hold_many(&mut self, contract: &Hash) {
        for last in 1..=17 {
            let mut asset = ZERO;
            asset[31] = last;
            self.set(
                Self::custody_path(contract, &asset),
                Some(number(3).to_vec()),
            );
        }
    }

    fn caps(&mut self) {
        self.caps.clear();
        for last in 0..40 {
            let mut asset = ZERO;
            asset[31] = last;
            if self.plenty || self.random.chance(90) {
                let cap = if last > 3 || self.plenty {
                    MAX
                } else if self.run.is_some() {
                    // Two inputs reach these together.
                    self.pick(&[
                        MAX,
                        number(1000),
                        number(5),
                        number(3),
                        number(2),
                        number(1),
                    ])
                } else {
                    self.pick(&[MAX, MAX, MAX, number(1000), number(1)])
                };
                self.caps.insert(asset, cap);
            }
        }
    }

    fn run(&mut self, case: &Case) -> (Result<(Effects, Hash), Halt>, Observed) {
        let mut state = Observed::new(Rc::new(self.leaves.clone()));
        let result = self
            .runtime
            .apply(&mut state, &case.context, &self.caps, &case.payload)
            // A result that cannot be encoded halts like an input that cannot run.
            .and_then(|(effects, hash)| {
                effects.result(&case.context.config, 0, [ZERO; 2])?;
                Ok((effects, hash))
            });
        (result, state)
    }

    fn change(&mut self, effects: &Effects) {
        for (path, value) in &effects.writes {
            match value {
                Some(value) => self.leaves.insert(*path, value.clone()),
                None => self.leaves.remove(path),
            };
        }
    }

    /// Runs an input and writes it with what came out.
    fn write(&mut self, first: bool, name: &'static str, case: Case, out: &mut impl Write) {
        if self.run.is_some() {
            return self.collect(name, case, out);
        }
        let case = &case;
        let patch = leaves_json(&std::mem::take(&mut self.patch));
        let caps = caps_json(&self.caps);
        let (result, state) = self.run(case);
        let batch = case.context.input_index / 7;
        let (label, expected) = match result {
            Err(halt) => (format!("halt: {}", halt.0), "\"halt\":true".to_owned()),
            Ok((effects, input_hash)) => {
                let index = case.context.input_index;
                let mut witness: BTreeMap<Hash, bool> = state.seen().clone();
                for (path, _) in &effects.writes {
                    witness.entry(*path).or_insert(false);
                }
                let witness: Vec<String> = witness
                    .iter()
                    .map(|(path, read)| {
                        let form = if !self.leaves.contains_key(path) {
                            0
                        } else if *read {
                            1
                        } else {
                            2
                        };
                        format!("\"{}\":{form}", hex(path))
                    })
                    .collect();
                let before = state_root(&self.leaves);
                self.change(&effects);
                let after = state_root(&self.leaves);
                if name == "deploy" && effects.status == Status::Success {
                    self.contracts.push(effects.contract);
                }
                let result = effects.result(&case.context.config, index, [before, after]);
                let expected = format!(
                    "\"receipt\":\"{}\",\"result\":\"{}\",\"witness\":{{{}}}",
                    hex(&receipt(index, &input_hash, batch, &effects)),
                    hex(&result.expect("it ran")),
                    witness.join(","),
                );
                (format!("{:?}", effects.status), expected)
            }
        };
        *self.counts.entry((name, label)).or_default() += 1;

        writeln!(
            out,
            "{{\"first\":{first},\"set\":{patch},\"caps\":{caps},\"batch\":{batch},{},{expected}}}",
            input_json(&case.context, &case.payload),
        )
        .expect("write a case");
    }

    /// Whether L1 lets an input into the chain of its domain. It counts a deposit
    /// when it does.
    fn admits(&mut self, case: &Case) -> bool {
        let Case { context, payload } = case;
        let (config, data) = (&context.config, &context.source_data);
        let field = |at: usize, len: usize| payload.get(at..at + len).unwrap_or_default();
        let number = |at| field(at, 8).try_into().map_or(u64::MAX, u64::from_be_bytes);
        let input = Admitted {
            context: context.clone(),
            payload: payload.clone(),
            ordinal: 0,
            used_plasma: 0,
            fee: ZERO,
            caps: BTreeMap::new(),
        };
        if RuntimeConfig::decode(&config.encode()).is_err() || input.record().is_err() {
            return false;
        }
        // Where the fields of each kind lie.
        match payload[0] {
            0 | 1 if data.is_empty() && number(65) <= config.max_input_gas => {
                let [asset, amount]: [U256; 2] =
                    [73, 105].map(|at| field(at, 32).try_into().expect("it decodes"));
                if amount == ZERO {
                    return payload[0] == 0 && asset == ZERO;
                }
                let before = self.deposited.get(&asset).copied().unwrap_or(ZERO);
                let after = add(before, amount);
                // No token has a supply above 2^255 - 1.
                let admits = amount[0] < 0x80 && after >= before;
                if admits {
                    self.deposited.insert(asset, after);
                }
                admits
            }
            7 => data.is_empty(),
            8 => {
                number(65) <= config.max_input_gas
                    && !data.is_empty()
                    && number(105) == data.len() as u64
                    && field(113, 32) == chunks_hash(data)
            }
            _ => false,
        }
    }

    /// Puts an input into the run. What changes the state otherwise ends one.
    fn collect(&mut self, name: &'static str, case: Case, out: &mut impl Write) {
        let patch = std::mem::take(&mut self.patch);
        if !patch.is_empty() {
            self.close(out);
        }
        let over = self.run.as_ref().is_some_and(|run| run.over);
        if over || self.admitted && !self.admits(&case) {
            return;
        }
        let result = self.run(&case).0;
        let halts = result.is_err();
        if self.admitted && halts {
            // Settlement registers these two bounds, and the runtime cannot work
            // with them: its own leaves have 32 bytes, its own return data 64.
            let config = &case.context.config;
            assert!(
                config.max_state_value_size < 32 || config.max_return_data < 64,
                "{name} halts: {:?}",
                result.err()
            );
            return;
        }
        // A halt ends the driver, so it only comes last.
        if halts && !self.random.chance(10) {
            self.run.as_mut().expect("batches").set.extend(patch);
            return;
        }
        let fee = match self.random.below(300) {
            0 if !self.admitted => MAX,
            _ if name == "buy storage" => number(self.random.next().into()),
            _ => ZERO,
        };
        let label = match result {
            Err(halt) => format!("halt: {}", halt.0),
            Ok((effects, _)) => {
                if name == "deploy" && effects.status == Status::Success {
                    self.contracts.push(effects.contract);
                }
                self.change(&effects);
                format!("{:?}", effects.status)
            }
        };
        *self.counts.entry((name, label)).or_default() += 1;
        let root = state_root(&self.leaves);
        let (ordinal, used_plasma) = (self.random.below(5) as u32, self.random.next() >> 44);
        let run = self.run.as_mut().expect("batches");
        run.root = root;
        run.set.extend(patch);
        run.inputs.push(Admitted {
            context: case.context,
            payload: case.payload,
            ordinal,
            used_plasma,
            fee,
            caps: self.caps.clone(),
        });
        if halts {
            self.close(out);
        }
    }

    /// Gives the inputs of the run to a driver and writes the batches it makes.
    fn close(&mut self, out: &mut impl Write) {
        let Some(run) = self.run.as_mut().filter(|run| !run.inputs.is_empty()) else {
            return;
        };
        let inputs = std::mem::take(&mut run.inputs);
        let set = std::mem::take(&mut run.set);
        let first = std::mem::take(&mut run.first);
        let root = run.root;
        let (runtime, mut store) = (
            std::mem::replace(&mut run.runtime, Runtime::new("testnet")),
            std::mem::take(&mut run.store),
        );
        let writes: Vec<_> = set.clone().into_iter().collect();
        store.apply(&writes).expect("the store is whole");

        let first_batch = self.random.next() >> 40;
        let mut runtime = runtime;
        let mut limits = Limits::default();
        if self.random.chance(25) {
            // What the first inputs of a batch take exactly, or one byte less.
            let mut trial = Driver::new(runtime, store.clone(), DOMAIN, EXECUTOR, 0);
            let batch = trial.next_batch(&mut inputs.iter().cloned());
            runtime = trial.into_state().0;
            let records = batch.ok().flatten().map(|batch| {
                let records = Bounds::widest().decode(&batch.bundle);
                records.expect("it is the driver's own")
            });
            let records = records.unwrap_or_default();
            let some = self.random.below(records.len() + 1);
            let bytes = (records.into_iter().zip(&inputs).take(some))
                .map(|(record, input)| check_bytes(record, &input.context.config))
                .sum::<u64>();
            limits.check_bytes = bytes.saturating_sub(self.random.below(2) as u64);
        }
        // Where another executor ends its batches, when this one has to follow it.
        let mut ends = Vec::new();
        let mut stops = Vec::new();
        // A halt would leave a world without its contracts.
        let follows = self.contracts.len() > 1 && self.random.chance(50);
        if follows {
            let mut other = Driver::new(runtime, store.clone(), DOMAIN, EXECUTOR, 0);
            let mut source = inputs.iter().cloned();
            other.limits.inputs = 1 + self.random.below(64);
            while let Ok(Some(batch)) = other.next_batch(&mut source) {
                ends.push(batch.commitment.last_input);
                other.limits.inputs = 1 + self.random.below(64);
            }
            runtime = other.into_state().0;
            stops = (0..self.random.below(4))
                .map(|_| self.random.below(inputs.len() + 1))
                .collect();
            stops.sort_unstable();
        }
        let mut driver = Driver::new(runtime, store, DOMAIN, EXECUTOR, first_batch);
        driver.limits = limits;
        let mut source = Source {
            inputs: inputs.iter(),
            stops: stops.clone(),
        };
        let (mut batches, mut steps) = (Vec::<Batch>::new(), Vec::new());
        let (mut halted, mut past, mut closed) = (false, false, 0);
        // The end of the batch that is open.
        let mut open = None;
        loop {
            let to = open.or_else(|| {
                let rest = &inputs[closed..];
                let carried = inputs.len() - source.inputs.len() > closed;
                (follows && !rest.is_empty() && self.random.chance(70))
                    .then(|| self.end(rest, &ends, carried))
            });
            let result = match to {
                Some(to) => driver.next_batch_to(to, &mut source),
                None => driver.next_batch(&mut source),
            };
            let closes = matches!(result, Ok(Some(_)));
            let to_json = to.map_or("null".to_owned(), |to| to.to_string());
            steps.push(format!("{{\"to\":{to_json},\"closes\":{closes}}}"));
            let taken = inputs.len() - source.inputs.len();
            let dry = taken == inputs.len() && source.stops.is_empty();
            open = None;
            let outcome = match result {
                Ok(Some(batch)) => {
                    let last = batch.commitment.last_input;
                    closed += (inputs[closed..].iter())
                        .take_while(|input| input.context.input_index <= last)
                        .count();
                    batches.push(batch);
                    "closes".to_owned()
                }
                Ok(None) if taken == closed => {
                    if dry {
                        break;
                    }
                    "has no input yet".to_owned()
                }
                Ok(None) => {
                    let halt = driver.next_batch(&mut inputs.iter().cloned());
                    halt.expect_err("the open batch comes first");
                    // The end may turn out to be the last input there is.
                    let last = inputs[taken - 1].context.input_index;
                    match self.random.below(4) {
                        0 if dry => break,
                        0 => open = Some(last),
                        _ if dry => open = Some(last),
                        _ => open = to,
                    }
                    "stays open".to_owned()
                }
                Err(halt) => {
                    halted = true;
                    past = halt.0.ends_with("the end of the batch");
                    halt.0.to_owned()
                }
            };
            let kind = if to.is_some() { "run to an end" } else { "run" };
            *self.counts.entry((kind, outcome)).or_default() += 1;
            if halted {
                assert!(!self.admitted, "{:?}", self.counts.keys());
                break;
            }
        }
        let (mut runtime, store) = driver.into_state();
        if !halted {
            assert_eq!(store.tree().root(), root);
        }

        let mut mutants = Vec::new();
        for batch in &batches {
            let of = &batch.commitment;
            let inputs: Vec<Admitted> = (inputs.iter())
                .filter(|input| {
                    (of.first_input..=of.last_input).contains(&input.context.input_index)
                })
                .cloned()
                .collect();
            let mut again = |bundle: &[u8]| {
                let head = (DOMAIN, EXECUTOR, of.batch);
                replay(&mut runtime, head, &of.state_before, &inputs, bundle)
            };
            assert_eq!(again(&batch.bundle).as_ref(), Ok(batch));
            let reason = format!("{} inputs", if inputs.len() == 64 { "64" } else { "fewer" });
            *self.counts.entry(("batch", reason)).or_default() += 1;
            if batch.bundle.len() < 60_000 && self.random.chance(30) {
                let mutant = mutate(&mut self.random, &batch.bundle);
                if mutant != batch.bundle {
                    let halt = again(&mutant).expect_err("no other bundle is right");
                    *self
                        .counts
                        .entry(("mutant", halt.0.to_owned()))
                        .or_default() += 1;
                }
                mutants.push(format!(
                    "{{\"bytes\":\"{}\",\"wide\":{},\"bounded\":{}}}",
                    hex(&mutant),
                    Bounds::widest().decode(&mutant).is_ok(),
                    Bounds::of(&DEFAULT).decode(&mutant).is_ok(),
                ));
            }
        }

        let (mut caps, mut chain) = (None, ZERO);
        let lines: Vec<String> = (inputs.iter())
            .map(|input| {
                let same = caps.replace(&input.caps) == Some(&input.caps);
                // An input that halts can be one L1 has no record of.
                chain = (input.record()).map_or(ZERO, |record| record.chain(&chain));
                format!(
                    "{{\"caps\":{},\"ordinal\":{},\"plasma\":{},\"fee\":\"{}\",\"chain\":\"{}\",{}}}",
                    if same {
                        "null".to_owned()
                    } else {
                        caps_json(&input.caps)
                    },
                    input.ordinal,
                    input.used_plasma,
                    hex(&input.fee),
                    hex(&chain),
                    input_json(&input.context, &input.payload),
                )
            })
            .collect();
        let batches: Vec<String> = (batches.iter())
            .map(|batch| {
                let messages = relayed(&batch.bundle, &batch.commitment.outbox);
                assert!(relayed(&batch.bundle, &[1; 32]).is_err());
                let messages: Vec<String> = (messages.expect("the bundle is its own").iter())
                    .map(|one| format!("[\"{}\",\"{}\"]", hex(&one.message), hex(&one.proof)))
                    .collect();
                format!(
                    "{{\"commitment\":\"{}\",\"receipts\":\"{}\",\"bundle\":\"{}\",\"relayed\":[{}]}}",
                    hex(&batch.commitment.encode()),
                    hex(&sidecar(&batch.receipts)),
                    hex(&batch.bundle),
                    messages.join(","),
                )
            })
            .collect();
        writeln!(
            out,
            "{{\"first\":{first},\"set\":{},\"check\":{},\"batch\":{first_batch},\"inputs\":[{}],\
             \"stops\":{stops:?},\"steps\":[{}],\"batches\":[{}],\"halt\":{halted},\"past\":{past},\
             \"mutants\":[{}]}}",
            leaves_json(&set),
            limits.check_bytes,
            lines.join(","),
            steps.join(","),
            batches.join(","),
            mutants.join(","),
        )
        .expect("write a run");
        let run = self.run.as_mut().expect("batches");
        // The state holds a part of a batch that never closed.
        run.over |= halted;
        (run.runtime, run.store) = (runtime, store);
    }

    /// Where the batch that starts with the first of these inputs has to end. The
    /// driver may already have run that one.
    fn end(&mut self, rest: &[Admitted], ends: &[u64], carried: bool) -> u64 {
        let index = |at: usize| rest[at.min(rest.len() - 1)].context.input_index;
        let other = ends.iter().find(|end| **end >= index(0));
        match self.random.below(100) {
            // What L1 never accepts: no input has the index, or it is too far.
            0 if !self.admitted => index(self.random.below(64)) + 1,
            1 if !self.admitted => index(0) - 1,
            5..=15 if !self.admitted && carried => index(0) - 1,
            2..=4 if !self.admitted => index(64),
            // Just before the last input, which may be one that halts.
            16..=20 if !self.admitted => index(rest.len() - 1) - 1,
            // As many inputs as fit, whatever they move together.
            5..=49 if !self.admitted => index(self.random.below(64)),
            50..=54 if !self.admitted => index(63),
            _ => *other.unwrap_or(&index(0)),
        }
    }

    /// As many messages for L1 as one input may send, so that a few inputs have
    /// more than a batch hands over.
    fn flood(&mut self) -> (&'static str, Case) {
        // Eleven of them are 2112 messages, what a batch hands over, or one more.
        let messages = match self.random.below(20) {
            0 => 200 + self.random.below(56),
            1 | 2 => 193,
            _ => 192,
        };
        let mut asset = ZERO;
        asset[31] = 1;
        (
            "flood",
            self.send(self.contracts[0], asset, number(1), messages),
        )
    }

    /// A part of what a batch may withdraw of an asset, so that a few inputs reach
    /// the cap together, or pass it.
    fn withdraw(&mut self) -> (&'static str, Case) {
        let mut asset = ZERO;
        asset[31] = self.random.below(4) as u8;
        let cap = self.caps.get(&asset).copied().unwrap_or(ZERO);
        let part = if self.random.chance(50) {
            half(cap)
        } else {
            cap
        };
        let amount = self.near(part).min(number(1000));
        let contract = self.pick(&[self.contracts[0], self.contracts[1]]);
        ("withdraw", self.send(contract, asset, amount, 1))
    }

    /// A call that does nothing but send messages of the same amount to L1.
    fn send(&mut self, contract: Hash, asset: AssetId, amount: U256, messages: usize) -> Case {
        let mut context = self.context();
        context.config = RuntimeConfig {
            max_call_payload: 60_000,
            max_outbox_per_execution: 255,
            max_execution_result: 1 << 17,
            ..DEFAULT
        };
        let index = context.input_index.to_be_bytes();
        let mut blob = [&[0, 1], &index[..], &[0; 8]].concat();
        blob.extend((messages as u32).to_be_bytes());
        for at in 0..messages {
            blob.extend(contract);
            blob.extend(index);
            blob.extend((at as u32).to_be_bytes());
            if self.random.chance(30) {
                blob.push(2);
            } else {
                blob.push(1);
                blob.extend([5; 20]);
            }
            blob.extend([asset, amount].concat());
            blob.extend([0; 4]);
        }
        blob.extend([0; 4 + 32]);
        let data = [&[0], &blob[..]].concat();
        let payload = self.plain(&contract, 90_000_000, (ZERO, ZERO), &data);
        Case { context, payload }
    }

    fn world(&mut self, world: u64, out: &mut impl Write) {
        self.random = Random(world);
        self.leaves.clear();
        self.patch.clear();
        self.contracts.clear();
        self.index = self.random.next() >> 20;
        (self.calm, self.plenty, self.many_assets) = (self.admitted, false, false);
        self.deposited.clear();
        self.caps();
        if let Some(run) = &mut self.run {
            (run.first, run.over, run.store) = (true, false, Store::default());
            run.set.clear();
        }

        // Two contracts: one that never changes, one with an owner.
        for policy in [0, 1] {
            let mut context = self.context();
            context.config = DEFAULT;
            let sender = context.sender;
            let owner = if policy == 0 { [0; 20] } else { sender };
            let data = [
                vec![0; 33],
                sized(&[&[0, 1, policy], &owner[..]].concat()),
                sized(&self.script.clone()),
            ]
            .concat();
            let target = sha3(&[DEPLOYER]);
            let mut payload = self.head(8);
            payload.extend(target);
            payload.extend(0u64.to_be_bytes());
            payload.extend(sha3(&[&data]));
            payload.extend((data.len() as u64).to_be_bytes());
            payload.extend(chunks_hash(&data));
            context.source_data = data;
            let index = context.input_index.to_be_bytes();
            let contract = sha3(&[&sender, &index, &self.chain_id]);
            if self.random.chance(85) {
                self.set_quota(&contract, 20_000, 0);
            }
            self.write(policy == 0, "deploy", Case { context, payload }, out);
            assert_eq!(self.contracts.last(), Some(&contract));
            if self.admitted {
                let context = self.context();
                let payload = [
                    self.head(7),
                    contract.to_vec(),
                    20_000u64.to_be_bytes().to_vec(),
                ];
                let payload = payload.concat();
                self.write(false, "buy storage", Case { context, payload }, out);
            }
        }

        // No deployment gives a contract the id 0. A state could still hold one.
        if !self.admitted && self.random.chance(30) {
            for local in [1, 2] {
                let leaf = self
                    .leaves
                    .get(&path(&self.contracts[0], &[0, local]))
                    .cloned();
                self.set(path(&[0; 32], &[0, local]), leaf);
            }
            self.set_quota(&[0; 32], 20_000, 0);
        }

        // Longer runs of inputs make fuller batches.
        let flood = self.run.is_some() && !self.admitted && self.random.chance(5);
        let mut inputs = self.random.below(24);
        if self.run.is_some() && self.random.chance(50) {
            for contract in self.contracts.clone() {
                self.hold_many(&contract);
            }
            self.plenty = flood || self.random.chance(50);
            self.many_assets = !flood && self.random.chance(20);
            if self.plenty {
                self.caps();
            } else {
                for contract in self.contracts.clone() {
                    for last in 0..4 {
                        let mut asset = ZERO;
                        asset[31] = last;
                        let balance = Some(number(1 << 20).to_vec());
                        self.set(Self::custody_path(&contract, &asset), balance);
                    }
                }
            }
            if flood {
                let balance = Self::custody_path(
                    &self.contracts[0],
                    &core::array::from_fn(|at| u8::from(at == 31)),
                );
                self.set(balance, Some(number(1 << 40).to_vec()));
            }
            self.calm = true;
            inputs = self.random.below(180);
        }
        for _ in 0..inputs {
            if self.run.as_ref().is_some_and(|run| run.over) {
                break;
            }
            if !self.admitted && self.random.chance(15) {
                self.disturb();
            }
            if self.random.chance(if self.plenty { 1 } else { 10 }) {
                self.caps();
            }
            let (name, case) = match self.random.below(100) {
                0..=80 if flood && self.calm => self.flood(),
                0..=25 if self.calm && !self.plenty && !self.admitted => self.withdraw(),
                0..=71 => self.call(),
                72..=85 => self.deployer(),
                86..=92 => self.storage(),
                _ => self.odd(),
            };
            self.write(false, name, case, out);
        }
        self.close(out);
    }
}

/// The bytes that a check of one record hashes. `max_execution_result` stands for
/// its result.
fn check_bytes(record: Record, config: &RuntimeConfig) -> u64 {
    let values = record.witnesses.iter().map(|witness| match &witness.held {
        Held::Digest { len, .. } => *len,
        Held::Absent if witness.proof[0] == 2 => {
            let len = &witness.proof[witness.proof.len() - 36..][..4];
            u32::from_be_bytes(len.try_into().expect("4 bytes"))
        }
        _ => 0,
    });
    let values: u64 = values.map(u64::from).sum();
    let empty = Record {
        result: Vec::new(),
        ..record
    };
    values + empty.encode().len() as u64 + u64::from(config.max_execution_result)
}

fn leaves_json(leaves: &BTreeMap<Hash, Option<Vec<u8>>>) -> String {
    let leaves: Vec<String> = (leaves.iter())
        .map(|(path, value)| match value {
            Some(value) => format!("\"{}\":\"{}\"", hex(path), hex(value)),
            None => format!("\"{}\":null", hex(path)),
        })
        .collect();
    format!("{{{}}}", leaves.join(","))
}

fn caps_json(caps: &BTreeMap<AssetId, U256>) -> String {
    let caps: Vec<String> = (caps.iter())
        .map(|(asset, cap)| format!("\"{}\":\"{}\"", hex(asset), hex(cap)))
        .collect();
    format!("{{{}}}", caps.join(","))
}

/// The fields of one input.
fn input_json(context: &Context, payload: &[u8]) -> String {
    let Context {
        input_index,
        momentum_height,
        momentum_time,
        momentum_hash,
        sender,
        config,
        source_data,
    } = context;
    let config = [
        config.max_call_payload.into(),
        config.max_input_gas,
        config.max_return_data.into(),
        config.max_execution_result.into(),
        config.max_state_value_size.into(),
        config.max_events_per_execution.into(),
        config.max_event_data_size.into(),
        config.max_topics_per_event.into(),
        config.max_outbox_per_execution.into(),
        config.max_chunked_payload.into(),
        config.storage_fees.into(),
    ];
    format!(
        "\"index\":{input_index},\"height\":{momentum_height},\"time\":{momentum_time},\"hash\":\"{}\",\
         \"sender\":\"{}\",\"config\":{config:?},\"source\":\"{}\",\"payload\":\"{}\"",
        hex(momentum_hash),
        hex(sender),
        hex(source_data),
        hex(payload),
    )
}

/// A bundle with something wrong in it: any byte, a length, a part of it gone, or
/// its last input.
fn mutate(random: &mut Random, bundle: &[u8]) -> Vec<u8> {
    let mut out = bundle.to_vec();
    match random.below(9) {
        8 => {
            let mut records = Bounds::widest().decode(bundle).expect("it is whole");
            records.pop();
            out = records.iter().flat_map(Record::encode).collect();
        }
        0 => out.truncate(random.below(out.len())),
        1 => out.extend(vec![0; 1 + random.below(40)]),
        2 => {
            // The first record twice, or another index.
            let at = random.below(8);
            out[at] = random.next() as u8;
        }
        3 => {
            let at = random.below(out.len());
            let end = (at + 1 + random.below(80)).min(out.len());
            out.drain(at..end);
        }
        4 => out.extend(bundle),
        _ => {
            let at = random.below(out.len());
            out[at] ^= 1 << random.below(8);
        }
    }
    out
}

fn add(a: U256, b: U256) -> U256 {
    let (mut sum, mut carry) = (ZERO, 0);
    for at in (0..32).rev() {
        let digit = u16::from(a[at]) + u16::from(b[at]) + carry;
        sum[at] = digit as u8;
        carry = digit >> 8;
    }
    sum
}

fn main() {
    let mut args: Vec<String> = env::args().skip(1).collect();
    let admitted = args.first().is_some_and(|arg| arg == "admitted");
    let batches = admitted || args.first().is_some_and(|arg| arg == "batches");
    if batches {
        args.remove(0);
    }
    let args: Vec<u64> = (args.iter())
        .map(|arg| arg.parse().expect("a number"))
        .collect();
    let [first, worlds] = args[..] else {
        eprintln!("cases [batches | admitted] <first world> <number of worlds>");
        std::process::exit(2);
    };
    let mut generator = Generator {
        random: Random(0),
        runtime: Runtime::new("testnet"),
        script: assemble(SCRIPT),
        leaves: Leaves::new(),
        patch: BTreeMap::new(),
        caps: BTreeMap::new(),
        contracts: Vec::new(),
        index: 0,
        chain_id: sha3(&[b"ZENON_WASM_L2:testnet"]),
        counts: BTreeMap::new(),
        calm: false,
        plenty: false,
        many_assets: false,
        admitted,
        deposited: BTreeMap::new(),
        run: batches.then(|| Run {
            first: true,
            set: BTreeMap::new(),
            inputs: Vec::new(),
            root: ZERO,
            runtime: Runtime::new("testnet"),
            store: Store::default(),
            over: false,
        }),
    };
    let mut out = BufWriter::with_capacity(1 << 20, stdout().lock());
    for world in first..first + worlds {
        generator.world(world, &mut out);
    }
    out.flush().expect("write the cases");
    let total: u64 = (generator.counts.iter())
        .filter(|((name, _), _)| !["run", "run to an end", "batch", "mutant"].contains(name))
        .map(|(_, count)| count)
        .sum();
    eprintln!("{total} inputs in {worlds} worlds");
    for ((name, label), count) in &generator.counts {
        eprintln!("{count:>9}  {name}: {label}");
    }
}
