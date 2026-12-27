//! The canonical encodings an input passes through. Follows `internal/codec`.
//!
//! A decoder here says only that bytes are malformed. Every place that reads
//! them has one outcome for that, whatever is wrong with them.

use alloc::vec::Vec;

use crate::{
    commit::sha3,
    u256::{U256, ZERO},
};

pub type Hash = [u8; 32];
pub type Address = [u8; 20];
/// 22 zero bytes, then the 10 bytes of the token standard.
pub type AssetId = [u8; 32];
/// Where a value lies in the state tree.
pub type Path = Hash;
/// A change of one leaf. `None` deletes it.
pub type Write = (Path, Option<Vec<u8>>);

const VERSION: u16 = 1;
pub(crate) const MAX_STATE_KEY_SIZE: u32 = 32;
const MAX_OUTBOX_PAYLOAD_SIZE: u32 = 8 << 10;
/// The length that marks a deleted value.
const DELETED: u32 = u32::MAX;
const MAX_CHUNK_DATA: usize = 15_360;

// How wide Settlement lets a domain set its bounds.
const MAX_CALL_PAYLOAD: u32 = 15 << 10;
/// What stands before the payload in the longest input.
const CALL_FIELDS: u32 = 141;
const MAX_INPUT_GAS: u64 = i64::MAX as u64 - 1;
const MAX_SIZE: u32 = 1 << 20;
const MAX_OUTBOX: u16 = 255;

/// The bounds a domain's inputs and results have. Follows `RuntimeConfig`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RuntimeConfig {
    pub max_call_payload: u32,
    pub max_input_gas: u64,
    pub max_return_data: u32,
    pub max_execution_result: u32,
    pub max_state_value_size: u32,
    pub max_events_per_execution: u16,
    pub max_event_data_size: u32,
    pub max_topics_per_event: u8,
    pub max_outbox_per_execution: u16,
    pub max_chunked_payload: u32,
    /// Who charges for storage. The runtime does not ask.
    pub storage_fees: u8,
}

impl RuntimeConfig {
    /// Its hash is what L1 records with every input.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = VERSION.to_be_bytes().to_vec();
        out.extend(self.max_call_payload.to_be_bytes());
        out.extend(self.max_input_gas.to_be_bytes());
        out.extend(self.max_return_data.to_be_bytes());
        out.extend(self.max_execution_result.to_be_bytes());
        out.extend(self.max_state_value_size.to_be_bytes());
        out.extend(self.max_events_per_execution.to_be_bytes());
        out.extend(self.max_event_data_size.to_be_bytes());
        out.push(self.max_topics_per_event);
        out.extend(self.max_outbox_per_execution.to_be_bytes());
        out.extend(self.max_chunked_payload.to_be_bytes());
        out.push(self.storage_fees);
        out
    }

    /// Refuses what Settlement would not register.
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        let mut reader = Reader(bytes);
        ensure(reader.u16()? == VERSION)?;
        let config = Self {
            max_call_payload: reader.u32()?,
            max_input_gas: reader.u64()?,
            max_return_data: reader.u32()?,
            max_execution_result: reader.u32()?,
            max_state_value_size: reader.u32()?,
            max_events_per_execution: reader.u16()?,
            max_event_data_size: reader.u32()?,
            max_topics_per_event: reader.u8()?,
            max_outbox_per_execution: reader.u16()?,
            max_chunked_payload: reader.u32()?,
            storage_fees: reader.u8()?,
        };
        reader.end()?;
        let sizes = [
            config.max_execution_result,
            config.max_state_value_size,
            config.max_event_data_size,
            config.max_chunked_payload,
        ];
        ensure(
            (1..=MAX_CALL_PAYLOAD).contains(&config.max_call_payload)
                && (1..=MAX_INPUT_GAS).contains(&config.max_input_gas)
                && (1..=config.max_execution_result).contains(&config.max_return_data)
                && sizes.iter().all(|size| (1..=MAX_SIZE).contains(size))
                && config.max_events_per_execution != 0
                && config.max_topics_per_event != 0
                && (1..=MAX_OUTBOX).contains(&config.max_outbox_per_execution)
                && config.storage_fees <= 1,
        )?;
        Ok(config)
    }

    /// Every bound as wide as `decode` lets it be.
    pub(crate) fn widest() -> Self {
        Self {
            max_call_payload: MAX_CALL_PAYLOAD,
            max_input_gas: MAX_INPUT_GAS,
            max_return_data: MAX_SIZE,
            max_execution_result: MAX_SIZE,
            max_state_value_size: MAX_SIZE,
            max_events_per_execution: u16::MAX,
            max_event_data_size: MAX_SIZE,
            max_topics_per_event: u8::MAX,
            max_outbox_per_execution: MAX_OUTBOX,
            max_chunked_payload: MAX_SIZE,
            storage_fees: 0,
        }
    }
}

/// The bytes are not a canonical encoding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Malformed;

type Result<T> = core::result::Result<T, Malformed>;

pub(crate) fn ensure(holds: bool) -> Result<()> {
    if holds { Ok(()) } else { Err(Malformed) }
}

/// Takes the fields of an encoding one after the other.
pub struct Reader<'a>(pub &'a [u8]);

impl<'a> Reader<'a> {
    pub fn take(&mut self, len: usize) -> Result<&'a [u8]> {
        let (taken, rest) = self.0.split_at_checked(len).ok_or(Malformed)?;
        self.0 = rest;
        Ok(taken)
    }

    pub fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        Ok(self.take(N)?.try_into().expect("take gives N bytes"))
    }

    pub fn u8(&mut self) -> Result<u8> {
        self.array().map(u8::from_be_bytes)
    }

    pub fn u16(&mut self) -> Result<u16> {
        self.array().map(u16::from_be_bytes)
    }

    pub fn u32(&mut self) -> Result<u32> {
        self.array().map(u32::from_be_bytes)
    }

    pub fn u64(&mut self) -> Result<u64> {
        self.array().map(u64::from_be_bytes)
    }

    /// Bytes behind their length, which is at most `max`.
    pub fn bytes(&mut self, max: u32) -> Result<&'a [u8]> {
        let len = self.u32()?;
        ensure(len <= max)?;
        self.take(len as usize)
    }

    /// A value of a write. `None` deletes.
    fn state_value(&mut self, config: &RuntimeConfig) -> Result<Option<Vec<u8>>> {
        Ok(match self.u32()? {
            DELETED => None,
            len => {
                ensure(len <= config.max_state_value_size)?;
                Some(self.take(len as usize)?.to_vec())
            }
        })
    }

    pub(crate) fn asset(&mut self) -> Result<AssetId> {
        let asset: AssetId = self.array()?;
        ensure(asset[..22] == [0; 22])?;
        Ok(asset)
    }

    /// A list of at most `max` elements of at least `size` bytes each. The size
    /// is checked first, so a count no input can hold allocates nothing.
    pub(crate) fn list<T>(
        &mut self,
        max: u32,
        size: u64,
        mut element: impl FnMut(&mut Self, u32) -> Result<T>,
    ) -> Result<Vec<T>> {
        let count = self.u32()?;
        ensure(count <= max && u64::from(count) * size <= self.0.len() as u64)?;
        (0..count).map(|index| element(self, index)).collect()
    }

    /// Nothing may be left.
    pub fn end(&self) -> Result<()> {
        ensure(self.0.is_empty())
    }
}

pub(crate) fn put_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend((bytes.len() as u32).to_be_bytes());
    out.extend(bytes);
}

/// One entry of the event log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Event {
    pub contract: Hash,
    pub input_index: u64,
    pub index: u32,
    pub topics: Vec<Hash>,
    pub data: Vec<u8>,
}

impl Event {
    fn decode(reader: &mut Reader<'_>, config: &RuntimeConfig) -> Result<Self> {
        Ok(Self {
            contract: reader.array()?,
            input_index: reader.u64()?,
            index: reader.u32()?,
            topics: reader.list(config.max_topics_per_event.into(), 32, |reader, _| {
                reader.array()
            })?,
            data: reader.bytes(config.max_event_data_size)?.to_vec(),
        })
    }

    /// The events of one input, numbered in their order.
    fn list(
        reader: &mut Reader<'_>,
        config: &RuntimeConfig,
        input_index: u64,
    ) -> Result<Vec<Self>> {
        let most = config.max_events_per_execution.into();
        reader.list(most, 32 + 8 + 4 + 4 + 4, |reader, index| {
            let event = Self::decode(reader, config)?;
            ensure(event.index == index && event.input_index == input_index)?;
            Ok(event)
        })
    }

    pub(crate) fn encode(&self) -> Vec<u8> {
        let mut out = self.contract.to_vec();
        out.extend(self.input_index.to_be_bytes());
        out.extend(self.index.to_be_bytes());
        out.extend((self.topics.len() as u32).to_be_bytes());
        out.extend(self.topics.concat());
        put_bytes(&mut out, &self.data);
        out
    }
}

/// Where an outbox message goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    Delivery {
        contract: Hash,
    },
    Withdrawal {
        recipient: Address,
        asset: AssetId,
        amount: U256,
    },
    Burn {
        asset: AssetId,
        amount: U256,
    },
}

/// A message to L1 or to another domain.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message {
    pub source: Hash,
    pub input_index: u64,
    pub index: u32,
    pub target: Target,
    pub payload: Vec<u8>,
}

impl Message {
    fn decode(reader: &mut Reader<'_>) -> Result<Self> {
        let (source, input_index, index) = (reader.array()?, reader.u64()?, reader.u32()?);
        let target = match reader.u8()? {
            0 => Target::Delivery {
                contract: reader.array()?,
            },
            1 => Target::Withdrawal {
                recipient: reader.array()?,
                asset: reader.asset()?,
                amount: reader.array()?,
            },
            2 => Target::Burn {
                asset: reader.asset()?,
                amount: reader.array()?,
            },
            _ => return Err(Malformed),
        };
        let payload = reader.bytes(MAX_OUTBOX_PAYLOAD_SIZE)?.to_vec();
        ensure(payload.is_empty() || matches!(target, Target::Delivery { .. }))?;
        Ok(Self {
            source,
            input_index,
            index,
            target,
            payload,
        })
    }

    /// The messages of one input, numbered in their order.
    fn list(reader: &mut Reader<'_>, most: u32, input_index: u64) -> Result<Vec<Self>> {
        reader.list(most, 32 + 8 + 4 + 1 + 32 + 4, |reader, index| {
            let message = Self::decode(reader)?;
            ensure(message.index == index && message.input_index == input_index)?;
            Ok(message)
        })
    }

    pub(crate) fn encode(&self) -> Vec<u8> {
        let mut out = self.source.to_vec();
        out.extend(self.input_index.to_be_bytes());
        out.extend(self.index.to_be_bytes());
        match &self.target {
            Target::Delivery { contract } => {
                out.push(0);
                out.extend(contract);
            }
            Target::Withdrawal {
                recipient,
                asset,
                amount,
            } => {
                out.push(1);
                out.extend(recipient);
                out.extend([*asset, *amount].concat());
            }
            Target::Burn { asset, amount } => {
                out.push(2);
                out.extend([*asset, *amount].concat());
            }
        }
        put_bytes(&mut out, &self.payload);
        out
    }
}

/// What a contract returns: everything it computed. A value of `None` deletes.
pub(crate) struct ContractEffects {
    pub(crate) input_index: u64,
    /// By local key, in the contract's order.
    pub(crate) writes: Vec<(Vec<u8>, Option<Vec<u8>>)>,
    pub(crate) events: Vec<Event>,
    pub(crate) outbox: Vec<Message>,
    pub(crate) return_data: Vec<u8>,
    pub(crate) claimed: U256,
}

impl ContractEffects {
    pub(crate) fn decode(bytes: &[u8], config: &RuntimeConfig) -> Result<Self> {
        let mut reader = Reader(bytes);
        ensure(reader.u16()? == VERSION)?;
        let input_index = reader.u64()?;
        let writes = reader.list(u32::MAX, 4 + 4, |reader, _| {
            let key = reader.bytes(MAX_STATE_KEY_SIZE)?.to_vec();
            Ok((key, reader.state_value(config)?))
        })?;
        let events = Event::list(&mut reader, config, input_index)?;
        let most = config.max_outbox_per_execution.into();
        let outbox = Message::list(&mut reader, most, input_index)?;
        let effects = Self {
            input_index,
            writes,
            events,
            outbox,
            // Longer than max_return_data is not malformed: step 7 has its own
            // status for it.
            return_data: reader.bytes(u32::MAX)?.to_vec(),
            claimed: reader.array()?,
        };
        reader.end()?;
        Ok(effects)
    }
}

/// The list of writes by path, as a receipt's hash and an `ExecutionResult` hold it.
pub(crate) fn encode_writes(writes: &[Write]) -> Vec<u8> {
    let mut out = (writes.len() as u32).to_be_bytes().to_vec();
    for (path, value) in writes {
        out.extend(path);
        match value {
            Some(value) => put_bytes(&mut out, value),
            None => out.extend(DELETED.to_be_bytes()),
        }
    }
    out
}

/// The canonical result of one input. The roots are the state's before and after it.
pub(crate) fn execution_result(
    input_index: u64,
    [before, after]: [Hash; 2],
    writes: &[Write],
    events: &[Event],
    outbox: &[Message],
    return_data: &[u8],
    claimed: &U256,
) -> Vec<u8> {
    let mut out = VERSION.to_be_bytes().to_vec();
    out.extend(input_index.to_be_bytes());
    out.extend([before, after].concat());
    out.extend(encode_writes(writes));
    out.extend((events.len() as u32).to_be_bytes());
    out.extend(events.iter().flat_map(Event::encode));
    out.extend((outbox.len() as u32).to_be_bytes());
    out.extend(outbox.iter().flat_map(Message::encode));
    put_bytes(&mut out, return_data);
    out.extend(claimed);
    out
}

/// An `ExecutionResult` as a bundle holds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExecutionResult {
    pub input_index: u64,
    /// The root before the input and the one after it.
    pub roots: [Hash; 2],
    pub writes: Vec<Write>,
    pub events: Vec<Event>,
    pub outbox: Vec<Message>,
    pub return_data: Vec<u8>,
    pub claimed: U256,
}

impl ExecutionResult {
    pub fn encode(&self) -> Vec<u8> {
        execution_result(
            self.input_index,
            self.roots,
            &self.writes,
            &self.events,
            &self.outbox,
            &self.return_data,
            &self.claimed,
        )
    }

    pub fn decode(bytes: &[u8], config: &RuntimeConfig) -> Result<Self> {
        let mut reader = Reader(bytes);
        ensure(reader.u16()? == VERSION)?;
        let input_index = reader.u64()?;
        let roots = [reader.array()?, reader.array()?];
        let mut last: Option<Path> = None;
        let writes = reader.list(u32::MAX, 32 + 4, |reader, _| {
            let path = reader.array()?;
            ensure(last.replace(path).is_none_or(|last| last < path))?;
            Ok((path, reader.state_value(config)?))
        })?;
        let events = Event::list(&mut reader, config, input_index)?;
        // The refund comes on top of the contract's own messages.
        let most = u32::from(config.max_outbox_per_execution) + 1;
        let result = Self {
            input_index,
            roots,
            writes,
            events,
            outbox: Message::list(&mut reader, most, input_index)?,
            return_data: reader.bytes(config.max_return_data)?.to_vec(),
            claimed: reader.array()?,
        };
        reader.end()?;
        Ok(result)
    }
}

/// What L1 records of an input when it admits it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InputRecord {
    /// The canonical encoding.
    pub input: Vec<u8>,
    pub input_index: u64,
    /// How many inputs of the domain the same momentum had before.
    pub ordinal: u32,
    pub momentum_height: u64,
    pub momentum_time: u64,
    pub momentum_hash: Hash,
    pub sender: Address,
    pub used_plasma: u64,
    pub fee: U256,
    /// Of the domain's `RuntimeConfig`.
    pub config_hash: Hash,
}

impl InputRecord {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_bytes(&mut out, &self.input);
        out.extend(self.input_index.to_be_bytes());
        out.extend(self.ordinal.to_be_bytes());
        out.extend(self.momentum_height.to_be_bytes());
        out.extend(self.momentum_time.to_be_bytes());
        out.extend(self.momentum_hash);
        out.extend(self.sender);
        out.extend(self.used_plasma.to_be_bytes());
        out.extend(self.fee);
        out.extend(self.config_hash);
        out
    }

    /// `Err` also for an input longer than any domain admits. Whether the input is
    /// canonical is not checked.
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        let mut reader = Reader(bytes);
        let record = Self {
            input: reader.bytes(CALL_FIELDS + MAX_CALL_PAYLOAD)?.to_vec(),
            input_index: reader.u64()?,
            ordinal: reader.u32()?,
            momentum_height: reader.u64()?,
            momentum_time: reader.u64()?,
            momentum_hash: reader.array()?,
            sender: reader.array()?,
            used_plasma: reader.u64()?,
            fee: reader.array()?,
            config_hash: reader.array()?,
        };
        reader.end()?;
        Ok(record)
    }

    /// The value of the domain's input chain after this record.
    pub fn chain(&self, before: &Hash) -> Hash {
        sha3(&[before, &self.encode()])
    }
}

/// A call as kinds 0, 1 and 8 carry it. A deposit is a call without a payload.
#[derive(Clone, Debug)]
pub(crate) struct Call {
    pub(crate) contract: Hash,
    pub(crate) plasma_limit: u64,
    pub(crate) asset: AssetId,
    pub(crate) amount: U256,
    pub(crate) payload: Vec<u8>,
}

/// What an input asks for.
#[derive(Clone, Debug)]
pub(crate) enum Input {
    Call(Call),
    BuyStorage {
        contract: Hash,
        bytes: u64,
    },
    /// The payload came in chunks. The call has it once it was checked.
    Chunked {
        call: Call,
        payload_hash: Hash,
        total_size: u64,
        chunks_hash: Hash,
    },
    /// A kind this domain does not serve. What follows its source hash has no
    /// meaning and no part in the input's hash.
    Unsupported,
}

impl Input {
    /// `Err` is a fault of whoever wrote the encoding, never a status.
    pub(crate) fn decode(bytes: &[u8], config: &RuntimeConfig) -> Result<Self> {
        let mut reader = Reader(bytes);
        let kind = reader.u8()?;
        reader.take(32)?;
        let input = match kind {
            0 | 1 => Self::Call(Call {
                contract: reader.array()?,
                plasma_limit: reader.u64()?,
                asset: reader.asset()?,
                amount: reader.array()?,
                payload: if kind == 0 {
                    reader.bytes(config.max_call_payload)?.to_vec()
                } else {
                    Vec::new()
                },
            }),
            7 => {
                let (contract, bytes) = (reader.array()?, reader.u64()?);
                ensure(bytes != 0)?;
                Self::BuyStorage { contract, bytes }
            }
            8 => {
                let call = Call {
                    contract: reader.array()?,
                    plasma_limit: reader.u64()?,
                    asset: ZERO,
                    amount: ZERO,
                    payload: Vec::new(),
                };
                let (payload_hash, total_size) = (reader.array()?, reader.u64()?);
                ensure(total_size <= config.max_chunked_payload.into())?;
                Self::Chunked {
                    call,
                    payload_hash,
                    total_size,
                    chunks_hash: reader.array()?,
                }
            }
            _ => return Ok(Self::Unsupported),
        };
        reader.end()?;
        Ok(input)
    }
}

/// The part of an input its receipt and its bundle record stand for.
pub(crate) fn canonical<'a>(input: &Input, bytes: &'a [u8]) -> &'a [u8] {
    match input {
        Input::Unsupported => &bytes[..33],
        _ => bytes,
    }
}

/// What Settlement stores of the chunks a payload arrived in.
pub fn chunks_hash(payload: &[u8]) -> Hash {
    let hashes: Vec<Hash> = payload
        .chunks(MAX_CHUNK_DATA)
        .map(|chunk| sha3(&[chunk]))
        .collect();
    sha3(&[hashes.as_flattened()])
}

/// The payload of a call to `WASM_DEPLOYER`.
#[derive(Clone, Copy, Debug)]
pub(crate) enum DeployerCall<'a> {
    Deploy {
        metadata: &'a [u8],
        module: &'a [u8],
    },
    Upgrade {
        contract: Hash,
        module: &'a [u8],
    },
    TransferOwnership {
        contract: Hash,
        owner: Address,
    },
}

impl<'a> DeployerCall<'a> {
    pub(crate) fn decode(bytes: &'a [u8]) -> Result<Self> {
        let mut reader = Reader(bytes);
        let op = reader.u8()?;
        let contract: Hash = reader.array()?;
        let (metadata, module) = (reader.bytes(u32::MAX)?, reader.bytes(u32::MAX)?);
        reader.end()?;
        match op {
            0 if contract == ZERO => Ok(Self::Deploy { metadata, module }),
            1 if metadata.is_empty() => Ok(Self::Upgrade { contract, module }),
            2 if module.is_empty() => Ok(Self::TransferOwnership {
                contract,
                owner: metadata.try_into().map_err(|_| Malformed)?,
            }),
            _ => Err(Malformed),
        }
    }
}

/// The owner a deployment names, or `None` for a contract that never changes.
pub(crate) fn owner_of(metadata: &[u8]) -> Result<Option<Address>> {
    let mut reader = Reader(metadata);
    ensure(reader.u16()? == VERSION)?;
    let (policy, owner) = (reader.u8()?, reader.array()?);
    reader.end()?;
    match (policy, owner == [0; 20]) {
        (0, true) => Ok(None),
        (1, false) => Ok(Some(owner)),
        _ => Err(Malformed),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;

    fn unhex(text: &Value) -> Vec<u8> {
        let text = text.as_str().unwrap();
        (0..text.len())
            .step_by(2)
            .map(|at| u8::from_str_radix(&text[at..at + 2], 16).unwrap())
            .collect()
    }

    /// The vectors of the two encodings that no other crate reads.
    #[test]
    fn the_calls_of_a_deployer_hold_or_are_refused() {
        let docs = std::env::var_os("ZENO_DOCS").expect("set ZENO_DOCS to a checkout of zeno-docs");
        let path =
            std::path::PathBuf::from(docs).join("artifacts/serialization-conformance-v1.json");
        let file: Value =
            serde_json::from_slice(&std::fs::read(path).expect("read the vectors")).unwrap();
        let vector = |id: &str| {
            let vectors = file["vectors"].as_array().unwrap();
            vectors.iter().find(|vector| vector["id"] == id).unwrap()
        };

        for call in vector("CV-DEPLOYERCALL-1")["calls"].as_array().unwrap() {
            let (encoded, fields) = (unhex(&call["encoded_hex"]), &call["fields"]);
            let (op, id, meta, code) = match DeployerCall::decode(&encoded).unwrap() {
                DeployerCall::Deploy { metadata, module } => (0, ZERO, metadata.to_vec(), module),
                DeployerCall::Upgrade { contract, module } => (1, contract, Vec::new(), module),
                DeployerCall::TransferOwnership { contract, owner } => {
                    (2, contract, owner.to_vec(), &[][..])
                }
            };
            assert_eq!(fields["op"], op);
            assert_eq!(id.to_vec(), unhex(&fields["contract_id_hex"]));
            assert_eq!(meta, unhex(&fields["metadata_hex"]));
            assert_eq!(code, unhex(&fields["bytecode_hex"]));
        }
        let metadata = vector("CV-META-1");
        let owner = owner_of(&unhex(&metadata["encoded_hex"])).unwrap();
        assert_eq!(
            owner.unwrap().to_vec(),
            unhex(&metadata["fields"]["owner_hex"])
        );

        for entry in vector("CV-DEPLOYERCALL-2")["rejected"].as_array().unwrap() {
            assert!(DeployerCall::decode(&unhex(&entry["encoded_hex"])).is_err());
        }
        for entry in vector("CV-META-2")["rejected"].as_array().unwrap() {
            assert!(owner_of(&unhex(&entry["encoded_hex"])).is_err());
        }
    }
}
