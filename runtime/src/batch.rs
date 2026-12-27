//! From inputs to a batch: where one ends, what its commitment says and what is
//! published with it. Follows `internal/batch` of zeno-executor.
//!
//! `Driver` runs a node that has the whole state. `Session` is one batch whose end
//! somebody else decides. `replay` runs a batch from its bundle, without any state:
//! the proofs in it show what each input saw.

use alloc::{collections::BTreeMap, rc::Rc, vec, vec::Vec};

use crate::{
    Caps, Context, Effects, Halt, Runtime,
    bundle::{Bounds, Record, is_chunked},
    codec::{
        Address, AssetId, ExecutionResult, Hash, Input, InputRecord, Malformed, Message, Reader,
        RuntimeConfig, Target, canonical, ensure, put_bytes,
    },
    commit::{list_proofs, list_root, receipt, sha3},
    state::{Held, Observed, Overlay, State, Store, Witness, Witnessed, Writes},
    tree::{Claim, Tree},
    u256::{self, U256, ZERO},
};

/// Settlement's own limits.
const MAX_INPUTS_PER_BATCH: usize = 64;
const MAX_ASSETS_PER_BATCH: usize = 16;
/// The versions of the protocol, of the outbox and of the data availability mode.
const VERSIONS: [u8; 6] = [0, 2, 0, 1, 0, 1];
/// The only mode Settlement accepts.
const BEST_EFFORT: u8 = 0;

/// An input as L1 admitted it.
#[derive(Clone, Debug)]
pub struct Admitted {
    pub context: Context,
    pub payload: Vec<u8>,
    /// How many inputs of the domain the same momentum had before.
    pub ordinal: u32,
    pub used_plasma: u64,
    /// What the input paid on L1.
    pub fee: U256,
    /// What Settlement lets a batch withdraw, by asset. A `Session` asks elsewhere.
    pub caps: BTreeMap<AssetId, U256>,
}

impl Admitted {
    /// The record L1 chains. It binds everything here but the chunks, whose hashes
    /// the payload has, and the caps.
    pub fn record(&self) -> Result<InputRecord, Malformed> {
        let context = &self.context;
        let input = Input::decode(&self.payload, &context.config)?;
        Ok(InputRecord {
            input: canonical(&input, &self.payload).to_vec(),
            input_index: context.input_index,
            ordinal: self.ordinal,
            momentum_height: context.momentum_height,
            momentum_time: context.momentum_time,
            momentum_hash: context.momentum_hash,
            sender: context.sender,
            used_plasma: self.used_plasma,
            fee: self.fee,
            config_hash: sha3(&[&context.config.encode()]),
        })
    }
}

/// What one batch moves of one asset.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Flow {
    pub asset: AssetId,
    pub deposited: U256,
    pub withdrawn: U256,
}

/// What an executor says about a batch on L1.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Commitment {
    pub domain: u32,
    pub batch: u64,
    pub first_input: u64,
    pub last_input: u64,
    pub state_before: Hash,
    pub state_after: Hash,
    pub receipts: Hash,
    pub outbox: Hash,
    pub bundle: Hash,
    pub executor: Address,
    /// By asset, ascending. None of them is zero in both directions.
    pub flows: Vec<Flow>,
    pub fees: U256,
}

impl Commitment {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = VERSIONS.to_vec();
        out.extend(self.domain.to_be_bytes());
        for number in [self.batch, self.first_input, self.last_input] {
            out.extend(number.to_be_bytes());
        }
        for hash in [
            self.state_before,
            self.state_after,
            self.receipts,
            self.outbox,
            self.bundle,
        ] {
            out.extend(hash);
        }
        out.push(BEST_EFFORT);
        out.extend(self.executor);
        // The height L1 writes itself.
        out.extend(0u64.to_be_bytes());
        out.extend((self.flows.len() as u32).to_be_bytes());
        for flow in &self.flows {
            out.extend([flow.asset, flow.deposited, flow.withdrawn].concat());
        }
        out.extend(self.fees);
        // The proof, which this version does not have.
        put_bytes(&mut out, &[]);
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, Malformed> {
        let mut reader = Reader(bytes);
        ensure(reader.take(VERSIONS.len())? == VERSIONS)?;
        let (domain, batch) = (reader.u32()?, reader.u64()?);
        let (first_input, last_input) = (reader.u64()?, reader.u64()?);
        let (state_before, state_after) = (reader.array()?, reader.array()?);
        let (receipts, outbox, bundle) = (reader.array()?, reader.array()?, reader.array()?);
        ensure(reader.u8()? == BEST_EFFORT)?;
        let executor = reader.array()?;
        ensure(reader.u64()? == 0)?;
        let mut last = None;
        let flows = reader.list(MAX_ASSETS_PER_BATCH as u32, 3 * 32, |reader, _| {
            let flow = Flow {
                asset: reader.asset()?,
                deposited: reader.array()?,
                withdrawn: reader.array()?,
            };
            ensure(flow.deposited != ZERO || flow.withdrawn != ZERO)?;
            ensure(
                last.replace(flow.asset)
                    .is_none_or(|last| last < flow.asset),
            )?;
            Ok(flow)
        })?;
        let fees = reader.array()?;
        reader.bytes(0)?;
        reader.end()?;
        Ok(Self {
            domain,
            batch,
            first_input,
            last_input,
            state_before,
            state_after,
            receipts,
            outbox,
            bundle,
            executor,
            flows,
            fees,
        })
    }
}

/// A closed batch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Batch {
    pub commitment: Commitment,
    /// The receipts in the order of the inputs. `sidecar` puts them in one file.
    pub receipts: Vec<Vec<u8>>,
    pub bundle: Vec<u8>,
}

/// When `Driver::next_batch` calls a batch full. The first input of a batch has a
/// place in it whatever the last two say.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub inputs: usize,
    /// The bytes a check of the batch hashes.
    pub check_bytes: u64,
    /// The messages L1 has to relay.
    pub relayed: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            inputs: MAX_INPUTS_PER_BATCH,
            check_bytes: 256 << 20,
            relayed: MAX_INPUTS_PER_BATCH * 33,
        }
    }
}

/// An input after its execution. The record has no result yet: the root after
/// the input belongs to it.
struct Executed {
    record: Record,
    config: RuntimeConfig,
    effects: Effects,
    input_hash: Hash,
    deposit: (AssetId, U256),
    fee: U256,
    caps: BTreeMap<AssetId, U256>,
    check_bytes: u64,
}

/// Runs one input and proves every key it looked at or writes.
fn execute(
    runtime: &mut Runtime,
    state: Rc<dyn State>,
    tree: &Tree,
    admitted: &Admitted,
    caps: &dyn Caps,
) -> Result<Executed, Halt> {
    let Admitted {
        context,
        payload,
        fee,
        ..
    } = admitted;
    let mut observed = Observed::new(state.clone());
    let (effects, input_hash) = runtime.apply(&mut observed, context, caps, payload)?;
    let input = Input::decode(payload, &context.config).expect("apply decoded it");

    let mut keys = observed.seen().clone();
    for (path, _) in &effects.writes {
        keys.entry(*path).or_insert(false);
    }
    let mut check_bytes = u64::from(context.config.max_execution_result);
    let mut witnesses = Vec::with_capacity(keys.len());
    for (path, read) in keys {
        let (leaf, proof) = tree.prove(&path)?;
        let held = match leaf {
            None => {
                // The value of the leaf that stands in the key's place.
                check_bytes += u64::from(beside(&proof));
                Held::Absent
            }
            Some(_) if read => Held::Value(state.read(&path)?.expect("the tree has it")),
            Some(leaf) => {
                check_bytes += u64::from(leaf.len);
                Held::Digest {
                    len: leaf.len,
                    hash: leaf.value_hash,
                }
            }
        };
        witnesses.push(Witness { path, held, proof });
    }

    let encoding = canonical(&input, payload);
    let record = Record {
        input_index: context.input_index,
        input: encoding.to_vec(),
        witnesses,
        result: Vec::new(),
        chunks: is_chunked(encoding).then(|| context.source_data.clone()),
    };
    Ok(Executed {
        check_bytes: check_bytes + record.encode().len() as u64,
        record,
        config: context.config,
        effects,
        input_hash,
        deposit: match input {
            Input::Call(call) => (call.asset, call.amount),
            _ => (ZERO, ZERO),
        },
        fee: *fee,
        caps: admitted.caps.clone(),
    })
}

/// The length of the value of the leaf an absence proof ends at.
fn beside(proof: &[u8]) -> u32 {
    // Its length and its hash are the end of the proof. Without a leaf in the tree
    // the proof is shorter than both.
    let end = proof.last_chunk::<36>();
    end.map_or(0, |end| {
        u32::from_be_bytes([end[0], end[1], end[2], end[3]])
    })
}

/// What a relayed message takes out of L1's custody.
fn debit(message: &Message) -> Option<(AssetId, U256)> {
    match message.target {
        Target::Delivery { .. } => None,
        Target::Withdrawal { asset, amount, .. } | Target::Burn { asset, amount } => {
            Some((asset, amount))
        }
    }
}

/// What a batch moves of one asset so far. `None` is a sum above 2^256 - 1.
#[derive(Clone, Copy)]
struct Total {
    deposited: Option<U256>,
    withdrawn: Option<U256>,
    /// The part of `withdrawn` that Settlement caps: all but refunds.
    capped: Option<U256>,
    /// The highest cap an input of the batch was admitted under.
    cap: U256,
}

#[derive(Clone, Default)]
struct Totals(BTreeMap<AssetId, Total>);

impl Totals {
    fn asset(&mut self, asset: AssetId) -> &mut Total {
        self.0.entry(asset).or_insert(Total {
            deposited: Some(ZERO),
            withdrawn: Some(ZERO),
            capped: Some(ZERO),
            cap: ZERO,
        })
    }

    fn add(&mut self, executed: &Executed) {
        let plus = |sum: &mut Option<U256>, amount: U256| {
            *sum = sum.and_then(|sum| u256::add(&sum, &amount));
        };
        let (asset, amount) = executed.deposit;
        if amount != ZERO {
            plus(&mut self.asset(asset).deposited, amount);
        }
        for message in &executed.effects.outbox {
            let Some((asset, amount)) = debit(message) else {
                continue;
            };
            let total = self.asset(asset);
            plus(&mut total.withdrawn, amount);
            // The runtime sends refunds itself, and they name no contract.
            if message.source != ZERO {
                plus(&mut total.capped, amount);
                let cap = executed.caps.get(&asset).copied().unwrap_or(ZERO);
                total.cap = total.cap.max(cap);
            }
        }
    }

    fn fit(&self) -> bool {
        self.0.len() <= MAX_ASSETS_PER_BATCH
            && self.0.values().all(|total| {
                total.deposited.is_some()
                    && total.withdrawn.is_some()
                    && total.capped.is_some_and(|capped| capped <= total.cap)
            })
    }
}

/// A batch while inputs are added to it.
struct Open {
    /// The root after each input, with the one before the first.
    roots: Vec<Hash>,
    inputs: Vec<Executed>,
}

impl Open {
    fn new(root: Hash) -> Self {
        Self {
            roots: vec![root],
            inputs: Vec::new(),
        }
    }

    /// The index of the last input.
    fn last(&self) -> Option<u64> {
        self.inputs.last().map(|last| last.record.input_index)
    }

    fn push(&mut self, mut executed: Executed, after: Hash) -> Result<(), Halt> {
        let before = *self.roots.last().expect("the first root is there");
        let index = executed.record.input_index;
        let effects = &executed.effects;
        executed.record.result = effects.result(&executed.config, index, [before, after])?;
        self.roots.push(after);
        self.inputs.push(executed);
        Ok(())
    }

    fn close(self, domain: u32, executor: Address, batch: u64) -> Result<Batch, Halt> {
        let (Some(first), Some(last)) = (self.inputs.first(), self.inputs.last()) else {
            return Err(Halt("a batch has at least one input"));
        };
        let mut totals = Totals::default();
        let mut fees = ZERO;
        for executed in &self.inputs {
            totals.add(executed);
            fees = u256::add(&fees, &executed.fee)
                .ok_or(Halt("the fees of a batch exceed 2^256 - 1"))?;
        }
        let mut flows = Vec::new();
        for (asset, total) in totals.0 {
            let (Some(deposited), Some(withdrawn)) = (total.deposited, total.withdrawn) else {
                return Err(Halt("an asset flow of a batch exceeds 2^256 - 1"));
            };
            if deposited != ZERO || withdrawn != ZERO {
                flows.push(Flow {
                    asset,
                    deposited,
                    withdrawn,
                });
            }
        }
        if flows.len() > MAX_ASSETS_PER_BATCH {
            return Err(Halt("a batch moves more than 16 assets"));
        }

        let receipts: Vec<Vec<u8>> = (self.inputs.iter())
            .map(|executed| {
                let index = executed.record.input_index;
                receipt(index, &executed.input_hash, batch, &executed.effects)
            })
            .collect();
        let messages = self.inputs.iter().flat_map(|input| &input.effects.outbox);
        let bundle: Vec<u8> = (self.inputs.iter())
            .flat_map(|executed| executed.record.encode())
            .collect();
        // A chunked input of another length than L1 recorded has no record: L1
        // admits none, since it checks the length of every chunk.
        if Bounds::widest().decode(&bundle).is_err() {
            return Err(Halt("the bundle of a batch does not decode again"));
        }
        Ok(Batch {
            commitment: Commitment {
                domain,
                batch,
                first_input: first.record.input_index,
                last_input: last.record.input_index,
                state_before: self.roots[0],
                state_after: self.roots[self.inputs.len()],
                receipts: list_root(receipts.iter().cloned()),
                outbox: list_root(messages.map(Message::encode)),
                bundle: sha3(&[&bundle]),
                executor,
                flows,
                fees,
            },
            receipts,
            bundle,
        })
    }
}

/// A node that has the whole state and makes the batches of a domain.
pub struct Driver {
    pub runtime: Runtime,
    pub limits: Limits,
    store: Rc<Store>,
    domain: u32,
    executor: Address,
    next_batch: u64,
    /// The input that did not fit the last batch. It ran on the state that batch
    /// left, so it opens the next one as it is.
    carried: Option<Executed>,
    /// A batch that waits for the input `next_batch_to` has to end it at.
    open: Option<Open>,
}

impl Driver {
    pub fn new(
        runtime: Runtime,
        store: Store,
        domain: u32,
        executor: Address,
        first_batch: u64,
    ) -> Self {
        Self {
            runtime,
            limits: Limits::default(),
            store: Rc::new(store),
            domain,
            executor,
            next_batch: first_batch,
            carried: None,
            open: None,
        }
    }

    /// The state after the inputs of every closed batch, and of the one that is
    /// open, with the runtime. An input that did not fit the last batch left no
    /// trace in it.
    pub fn into_state(self) -> (Runtime, Store) {
        (self.runtime, Rc::unwrap_or_clone(self.store))
    }

    /// Takes inputs until the batch is full or none is left, and closes it.
    /// `None` without an input. After a halt the state is of no use any more.
    pub fn next_batch(
        &mut self,
        inputs: &mut dyn Iterator<Item = Admitted>,
    ) -> Result<Option<Batch>, Halt> {
        if self.open.is_some() {
            return Err(Halt("an open batch has to end where L1 says"));
        }
        let mut open = Open::new(self.store.tree().root());
        let mut totals = Totals::default();
        let (mut check_bytes, mut relayed) = (0, 0);
        while open.inputs.len() < self.limits.inputs {
            let Some(executed) = self.next_input(inputs, u64::MAX)? else {
                break;
            };

            let mut sum = totals.clone();
            sum.add(&executed);
            check_bytes += executed.check_bytes;
            relayed += (executed.effects.outbox.iter().filter_map(debit)).count();
            if open.inputs.is_empty() {
                if !sum.fit() {
                    return Err(Halt("one input alone exceeds what a batch may move"));
                }
            } else if check_bytes > self.limits.check_bytes
                || relayed > self.limits.relayed
                || !sum.fit()
            {
                self.carried = Some(executed);
                break;
            }
            totals = sum;
            self.add(&mut open, executed)?;
        }
        if open.inputs.is_empty() {
            return Ok(None);
        }
        self.close(open).map(Some)
    }

    /// Makes the batch that ends at the input with the index `last`, where L1
    /// already accepted a batch of another executor. `limits` and the withdrawal
    /// caps do not end it earlier: L1 checks neither when it accepts one.
    ///
    /// `None` when the inputs do not reach that far yet. The next call goes on from
    /// there. It is a halt when they pass `last`, or when 64 do not reach it.
    pub fn next_batch_to(
        &mut self,
        last: u64,
        inputs: &mut dyn Iterator<Item = Admitted>,
    ) -> Result<Option<Batch>, Halt> {
        let open = self.open.take();
        let mut open = open.unwrap_or_else(|| Open::new(self.store.tree().root()));
        while open.last() != Some(last) {
            if open.inputs.len() == MAX_INPUTS_PER_BATCH {
                return Err(Halt("64 inputs do not reach the end of the batch"));
            }
            let Some(executed) = self.next_input(inputs, last)? else {
                self.open = Some(open).filter(|open| !open.inputs.is_empty());
                return Ok(None);
            };
            self.add(&mut open, executed)?;
        }
        self.close(open).map(Some)
    }

    /// The input the last batch left over, or a new one, after it ran.
    fn next_input(
        &mut self,
        inputs: &mut dyn Iterator<Item = Admitted>,
        last: u64,
    ) -> Result<Option<Executed>, Halt> {
        let in_time = |index: u64| {
            let past = Halt("an input is past the end of the batch");
            if index > last { Err(past) } else { Ok(()) }
        };
        if let Some(carried) = self.carried.take() {
            in_time(carried.record.input_index)?;
            return Ok(Some(carried));
        }
        let Some(admitted) = inputs.next() else {
            return Ok(None);
        };
        in_time(admitted.context.input_index)?;
        let (state, tree) = (self.store.clone(), self.store.tree());
        execute(&mut self.runtime, state, tree, &admitted, &admitted.caps).map(Some)
    }

    fn add(&mut self, open: &mut Open, executed: Executed) -> Result<(), Halt> {
        let after = Rc::make_mut(&mut self.store).apply(&executed.effects.writes)?;
        open.push(executed, after)
    }

    fn close(&mut self, open: Open) -> Result<Batch, Halt> {
        let batch = open.close(self.domain, self.executor, self.next_batch)?;
        self.next_batch += 1;
        Ok(batch)
    }
}

/// One batch on a state that stays as it is. Its inputs run one after the other,
/// and it ends at any of them: those behind the end leave no trace.
pub struct Session {
    state: Overlay,
    /// The tree after each input, with the one before the first.
    trees: Vec<Tree>,
    open: Open,
    batch: u64,
}

/// A batch with what it changes.
pub struct Ended {
    pub batch: Batch,
    pub writes: Writes,
    pub tree: Tree,
}

impl Session {
    /// `tree` is the one over the values of `base`.
    pub fn new(base: Rc<dyn State>, tree: Tree, batch: u64) -> Self {
        Self {
            open: Open::new(tree.root()),
            state: Overlay {
                base,
                writes: Rc::default(),
            },
            trees: vec![tree],
            batch,
        }
    }

    /// How many inputs ran.
    pub fn inputs(&self) -> usize {
        self.open.inputs.len()
    }

    /// Runs the next input. The record is the one of the bundle.
    pub fn apply(
        &mut self,
        runtime: &mut Runtime,
        admitted: &Admitted,
        caps: &dyn Caps,
    ) -> Result<(&Record, Vec<u8>), Halt> {
        if self.open.last() >= Some(admitted.context.input_index) {
            return Err(Halt("the inputs of a batch are not in their order"));
        }
        let mut tree = self.trees.last().expect("the first one is there").clone();
        let executed = execute(runtime, Rc::new(self.state.clone()), &tree, admitted, caps)?;
        let writes = Rc::make_mut(&mut self.state.writes);
        for (path, value) in &executed.effects.writes {
            tree.write(path, value.as_deref())?;
            writes.insert(*path, value.clone());
        }
        let index = admitted.context.input_index;
        let receipt = receipt(index, &executed.input_hash, self.batch, &executed.effects);
        self.open.push(executed, tree.root())?;
        self.trees.push(tree);
        let last = self.open.inputs.last().expect("it was just added");
        Ok((&last.record, receipt))
    }

    /// Ends the batch at the input with the index `last`.
    pub fn end(mut self, domain: u32, executor: Address, last: u64) -> Result<Ended, Halt> {
        let mut inputs = self.open.inputs.iter();
        let Some(at) = inputs.position(|input| input.record.input_index == last) else {
            return Err(Halt("the batch ends at an input it does not have"));
        };
        self.open.inputs.truncate(at + 1);
        let writes: Writes = (self.open.inputs.iter())
            .flat_map(|input| input.effects.writes.iter().cloned())
            .collect();
        Ok(Ended {
            batch: self.open.close(domain, executor, self.batch)?,
            writes,
            tree: self.trees.swap_remove(at + 1),
        })
    }
}

/// Runs a batch again with nothing but the root before it, the inputs L1
/// admitted and the bundle. The result is the batch these inputs make, its
/// commitment included. `Err` means that the bundle is not theirs, or that
/// `runtime` does not have the code of a contract.
///
/// Every byte of the bundle is checked: the witnesses against the root, and the
/// whole of it against the one this execution writes.
pub fn replay(
    runtime: &mut Runtime,
    (domain, executor, batch): (u32, Address, u64),
    root: &Hash,
    admitted: &[Admitted],
    bundle: &[u8],
) -> Result<Batch, Halt> {
    let records = (Bounds::widest().decode(bundle)).map_err(|_| Halt("the bundle is malformed"))?;
    if records.len() != admitted.len() {
        return Err(Halt("the bundle has another number of inputs"));
    }
    let mut open = Open::new(*root);
    let mut root = *root;
    for (record, admitted) in records.into_iter().zip(admitted) {
        let claims: Vec<Claim<'_>> = (record.witnesses.iter())
            .map(|witness| Claim {
                path: witness.path,
                leaf: witness.leaf(),
                proof: &witness.proof,
            })
            .collect();
        let mut tree = Tree::open(&root, &claims).map_err(|_| Halt("a witness does not hold"))?;
        let held = record.witnesses.into_iter();
        let state: Rc<dyn State> = Rc::new(Witnessed(
            held.map(|witness| (witness.path, witness.held)).collect(),
        ));
        let executed = execute(runtime, state, &tree, admitted, &admitted.caps)?;
        for (path, value) in &executed.effects.writes {
            tree.write(path, value.as_deref())?;
        }
        root = tree.root();
        open.push(executed, root)?;
    }
    let batch = open.close(domain, executor, batch)?;
    if batch.bundle != bundle {
        return Err(Halt("the bundle is not the one of these inputs"));
    }
    Ok(batch)
}

/// A message L1 relays, with the proof that it is in the batch's outbox.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Relayed {
    pub message: Vec<u8>,
    pub proof: Vec<u8>,
}

/// The withdrawals and the burns of a batch, from its bundle and the outbox root
/// of its commitment. Follows `withdrawals.go`.
pub fn relayed(bundle: &[u8], outbox: &Hash) -> Result<Vec<Relayed>, Malformed> {
    let config = RuntimeConfig::widest();
    let mut messages = Vec::new();
    for record in Bounds::widest().decode(bundle)? {
        messages.extend(ExecutionResult::decode(&record.result, &config)?.outbox);
    }
    let at = |message: &Message| (message.input_index, message.index);
    ensure(messages.is_sorted_by(|a, b| at(a) < at(b)))?;
    let leaves: Vec<Vec<u8>> = messages.iter().map(Message::encode).collect();
    let (root, proofs) = list_proofs(&leaves);
    ensure(root == *outbox)?;
    let all = messages.iter().zip(leaves.into_iter().zip(proofs));
    Ok(all
        .filter(|(message, _)| debit(message).is_some())
        .map(|(_, (message, proof))| Relayed { message, proof })
        .collect())
}
