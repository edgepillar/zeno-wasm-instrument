//! From what a call returned to what the runtime commits. Follows `effects.go`,
//! `custody.go`, `quota.go` and `deposit.go`: the checks run in the same order,
//! because the first one that fails decides the status, the gas and the keys in
//! the witness.

use alloc::{
    collections::{BTreeMap, BTreeSet},
    vec,
    vec::Vec,
};

use crate::{
    Caps, Effects, Halt, Status,
    codec::{
        Address, AssetId, Call, ContractEffects, Hash, Message, Path, RuntimeConfig, Target, Write,
        execution_result,
    },
    engine::{End, Outcome},
    gas, key,
    state::Observed,
    u256::{self, U256, ZERO},
};

const MAX_RESULT_BLOB: usize = 64 << 10;
const MAX_ASSETS_PER_BATCH: usize = 16;
/// What a leaf counts against the storage quota besides its value.
const LEAF_OVERHEAD: i64 = 64;

/// The first byte of an address of an embedded contract.
const EMBEDDED: u8 = 1;

/// Everything the settlement of one call needs besides its outcome.
pub(crate) struct Settlement<'a> {
    pub(crate) config: &'a RuntimeConfig,
    pub(crate) caps: &'a dyn Caps,
    pub(crate) input_index: u64,
    pub(crate) sender: Address,
    pub(crate) call: &'a Call,
    pub(crate) code_hash: Hash,
}

impl Settlement<'_> {
    /// `outcome.gas_used` contains the load charge.
    pub(crate) fn settle(&self, state: &mut Observed, outcome: Outcome) -> Result<Effects, Halt> {
        let used = outcome.gas_used;
        Ok(match outcome.end {
            End::Returned(blob) => match self.validate(state, &blob, &outcome.paid, used)? {
                Ok(effects) => effects,
                Err((status, gas_used)) => self.fail(status, gas_used),
            },
            End::OutOfGas => self.fail(Status::OutOfGas, self.call.plasma_limit),
            End::Trapped => self.fail(Status::RuntimeFault, used),
            End::AbortTooLarge => self.fail(Status::ResultTooLarge, used),
            End::Refused(value) => Effects {
                abort_code: value.wrapping_neg() as i32,
                ..self.fail(Status::Revert, used)
            },
            End::Aborted { code, data } => Effects {
                abort_code: code,
                return_data: data,
                ..self.fail(Status::Revert, used)
            },
        })
    }

    /// A failed call leaves nothing but the refund of its whole deposit.
    pub(crate) fn fail(&self, status: Status, gas_used: u64) -> Effects {
        Effects {
            gas_used,
            contract: self.call.contract,
            code_hash: self.code_hash,
            outbox: refund(
                self.input_index,
                self.sender,
                self.call,
                self.call.amount,
                0,
            ),
            ..Effects::of(status)
        }
    }

    /// The ordered steps over a returned blob. The outer error is a halt, the
    /// inner one the status and the gas the call fails with.
    fn validate(
        &self,
        state: &mut Observed,
        blob: &[u8],
        paid: &BTreeSet<Path>,
        used: u64,
    ) -> Result<Result<Effects, (Status, u64)>, Halt> {
        let call = self.call;
        let out_of_gas = Ok(Err((Status::OutOfGas, call.plasma_limit)));

        // Steps 0 and 0a: the length of the blob, then its charge.
        if blob.len() > MAX_RESULT_BLOB {
            return Ok(Err((Status::ResultTooLarge, used)));
        }
        let used = used + gas::RESULT_BLOB.of(blob.len());
        let Some(left) = call.plasma_limit.checked_sub(used) else {
            return out_of_gas;
        };
        let fault = Ok(Err((Status::RuntimeFault, used)));

        // Steps 1 and 2: the blob decodes and is about this input.
        let Ok(effects) = ContractEffects::decode(blob, self.config) else {
            return fault;
        };
        if effects.input_index != self.input_index {
            return fault;
        }
        // Step 2a: events and messages are the contract's own, and L1 relays
        // every message.
        if effects
            .events
            .iter()
            .any(|event| event.contract != call.contract)
            || effects.outbox.iter().any(|message| {
                message.source != call.contract || message.source == ZERO || !relayable(message)
            })
        {
            return fault;
        }

        // Step 3: no reserved key and no key twice, whichever comes first.
        let mut writes: BTreeMap<Path, Option<Vec<u8>>> = BTreeMap::new();
        for (local, value) in &effects.writes {
            if key::RESERVED.contains(&&local[..]) {
                return Ok(Err((Status::Unauthorized, used)));
            }
            let path = key::path(&call.contract, local);
            if writes.insert(path, value.clone()).is_some() {
                return fault;
            }
        }

        // Step 4: the contract claims no more than the input deposits.
        let Some(remainder) = u256::sub(&call.amount, &effects.claimed) else {
            return fault;
        };

        // Step 4a: each asset the contract sends out is covered by what it holds,
        // the claim included.
        let debits = debits(&effects.outbox);
        let Some(custody) = self.custody(state, &debits, &effects.claimed)? else {
            return fault;
        };

        // Step 5 bounds the outbox with the refund in it. Step 1 already did: the
        // refund has the one slot above max_outbox_per_execution.

        // Step 5a: how many assets the input moves, what leaves in the deposit's
        // asset with the refund in it, and each asset's withdrawal cap.
        let deposited = call.amount != ZERO && !debits.contains_key(&call.asset);
        if debits.len() + usize::from(deposited) > MAX_ASSETS_PER_BATCH {
            return fault;
        }
        // The custody of an asset covers its debit, so no debit is `None` here.
        let debits: Vec<(AssetId, U256)> = debits
            .into_iter()
            .filter_map(|(asset, debit)| Some((asset, debit?)))
            .collect();
        if debits
            .iter()
            .any(|(asset, debit)| *asset == call.asset && u256::add(debit, &remainder).is_none())
        {
            return fault;
        }
        if !debits.is_empty() {
            let assets: Vec<AssetId> = debits.iter().map(|(asset, _)| *asset).collect();
            let caps = self.caps.max_batch_withdrawals(&assets)?;
            if debits
                .iter()
                .zip(caps)
                .any(|((_, debit), cap)| *debit > cap)
            {
                return fault;
            }
        }

        // Step 6: the effects, and each written key no host call was paid for.
        let unpaid = writes.keys().filter(|path| !paid.contains(*path)).count();
        let charge = effects_charge(&effects) + gas::KEY * unpaid as u64;
        let Some(left) = left.checked_sub(charge) else {
            return out_of_gas;
        };
        let mut used = used + charge;

        // Step 6a: what the contract's leaves grew by, against its quota.
        let mut growth = 0;
        for (path, value) in &writes {
            growth += value.as_ref().map_or(0, |value| leaf_size(value.len()));
            growth -= state.len(path)?.map_or(0, |len| leaf_size(len as usize));
        }
        if growth != 0 {
            if left < gas::KEY {
                return out_of_gas;
            }
            used += gas::KEY;
            let path = key::path(&call.contract, key::QUOTA);
            let quota = Quota::decode(state.read(&path)?)?;
            let Some(quota) = quota.grow(growth)? else {
                return Ok(Err((Status::StorageQuotaExceeded, used)));
            };
            writes.insert(path, Some(quota.encode()));
        }

        // Step 7: the length of the return data.
        let too_large = Ok(Err((Status::ResultTooLarge, used)));
        if effects.return_data.len() > self.config.max_return_data as usize {
            return too_large;
        }

        // The custody entries are neither charged nor counted.
        writes.extend(custody);
        let mut outbox = effects.outbox;
        let next = outbox.len() as u32;
        outbox.extend(refund(self.input_index, self.sender, call, remainder, next));
        let effects = Effects {
            gas_used: used,
            contract: call.contract,
            code_hash: self.code_hash,
            claimed: effects.claimed,
            writes: writes.into_iter().collect(),
            events: effects.events,
            outbox,
            return_data: effects.return_data,
            ..Effects::of(Status::Success)
        };

        // Step 8: the length of the whole result. The roots do not change it.
        let result = effects.result(self.config, self.input_index, [ZERO; 2])?;
        if result.len() > self.config.max_execution_result as usize {
            return too_large;
        }
        Ok(Ok(effects))
    }

    /// The balances the call changes, or `None` when one does not cover its debit.
    fn custody(
        &self,
        state: &mut Observed,
        debits: &BTreeMap<AssetId, Option<U256>>,
        claimed: &U256,
    ) -> Result<Option<Vec<Write>>, Halt> {
        let mut debits = debits.clone();
        if *claimed != ZERO {
            debits.entry(self.call.asset).or_insert(Some(ZERO));
        }
        // Every balance is read before one is checked, so a fault proves them all.
        let mut balances = Vec::new();
        for asset in debits.keys() {
            let path = key::path(&self.call.contract, &[key::CUSTODY, &asset[..]].concat());
            let balance = match state.read(&path)? {
                None => ZERO,
                Some(leaf) => leaf
                    .try_into()
                    .map_err(|_| Halt("a custody balance is not 32 bytes"))?,
            };
            balances.push((path, balance));
        }

        let mut writes = Vec::new();
        for ((asset, debit), (path, before)) in debits.iter().zip(balances) {
            let mut balance = before;
            if *asset == self.call.asset {
                balance = u256::add(&balance, claimed)
                    .ok_or(Halt("a claim takes a custody balance past 2^256 - 1"))?;
            }
            let Some(after) = debit.and_then(|debit| u256::sub(&balance, &debit)) else {
                return Ok(None);
            };
            if after != before {
                writes.push((path, (after != ZERO).then(|| after.to_vec())));
            }
        }
        Ok(Some(writes))
    }
}

impl Effects {
    /// The canonical `ExecutionResult`, with the state roots around it.
    pub fn result(
        &self,
        config: &RuntimeConfig,
        input_index: u64,
        roots: [Hash; 2],
    ) -> Result<Vec<u8>, Halt> {
        // Only a deployment and an upgrade can: they return two hashes, whatever
        // the bound is.
        if self.return_data.len() > config.max_return_data as usize {
            return Err(Halt(
                "max_return_data is below the runtime's own return data",
            ));
        }
        Ok(execution_result(
            input_index,
            roots,
            &self.writes,
            &self.events,
            &self.outbox,
            &self.return_data,
            &self.claimed,
        ))
    }
}

/// The rest of a deposit, sent back to where it came from.
pub(crate) fn refund(
    input_index: u64,
    sender: Address,
    call: &Call,
    amount: U256,
    index: u32,
) -> Vec<Message> {
    if amount == ZERO {
        return Vec::new();
    }
    vec![Message {
        source: ZERO,
        input_index,
        index,
        target: Target::Withdrawal {
            recipient: sender,
            asset: call.asset,
            amount,
        },
        payload: Vec::new(),
    }]
}

/// Whether Settlement relays a message: it moves something, and not into an
/// embedded contract.
fn relayable(message: &Message) -> bool {
    match &message.target {
        Target::Delivery { .. } => true,
        Target::Withdrawal {
            recipient, amount, ..
        } => *amount != ZERO && recipient[0] != EMBEDDED,
        Target::Burn { amount, .. } => *amount != ZERO,
    }
}

/// What the messages take out of the contract's custody, by asset. `None` is a
/// sum above 2^256 - 1, which no balance covers.
fn debits(outbox: &[Message]) -> BTreeMap<AssetId, Option<U256>> {
    let mut debits = BTreeMap::new();
    for message in outbox {
        if let Target::Withdrawal { asset, amount, .. } | Target::Burn { asset, amount } =
            &message.target
        {
            let sum = debits.entry(*asset).or_insert(Some(ZERO));
            *sum = sum.and_then(|sum| u256::add(&sum, amount));
        }
    }
    debits
}

/// A topic is part of its event's base charge. The refund is not charged.
fn effects_charge(effects: &ContractEffects) -> u64 {
    let values = effects.writes.iter().map(|(_, value)| value.as_deref());
    values
        .map(|value| gas::WRITE.of(value.map_or(0, <[u8]>::len)))
        .chain(
            effects
                .events
                .iter()
                .map(|event| gas::EVENT.of(event.data.len())),
        )
        .chain(
            effects
                .outbox
                .iter()
                .map(|message| gas::MESSAGE.of(message.payload.len())),
        )
        .chain([gas::RETURN_DATA.of(effects.return_data.len())])
        .sum()
}

fn leaf_size(value: usize) -> i64 {
    LEAF_OVERHEAD + value as i64
}

/// The storage a contract may use and what it uses.
pub(crate) struct Quota {
    pub(crate) purchased: u64,
    pub(crate) used: u64,
}

impl Quota {
    pub(crate) fn decode(leaf: Option<Vec<u8>>) -> Result<Self, Halt> {
        let leaf: [u8; 16] = leaf
            .unwrap_or_else(|| vec![0; 16])
            .try_into()
            .map_err(|_| Halt("a quota leaf is not 16 bytes"))?;
        let both = u128::from_be_bytes(leaf);
        Ok(Self {
            purchased: (both >> 64) as u64,
            used: both as u64,
        })
    }

    pub(crate) fn encode(&self) -> Vec<u8> {
        [self.purchased.to_be_bytes(), self.used.to_be_bytes()].concat()
    }

    /// `None` when the growth goes past what was purchased.
    fn grow(self, growth: i64) -> Result<Option<Self>, Halt> {
        let used = self.used.checked_add_signed(growth);
        if growth < 0 && used.is_none() {
            return Err(Halt("a contract frees more storage than it uses"));
        }
        Ok(used
            .filter(|used| growth < 0 || *used <= self.purchased)
            .map(|used| Self { used, ..self }))
    }
}
