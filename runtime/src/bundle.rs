//! What an executor publishes of a batch: each input with the witnesses and the
//! result of its execution. Follows `internal/codec/bundle.go`.

use alloc::vec::Vec;

use crate::{
    codec::{Input, Malformed, Path, Reader, RuntimeConfig, ensure, put_bytes},
    gas,
    state::{Held, Witness},
};

const MAX_PROOF: u32 = 33 + 256 * 32 + 68;
/// A key, a form and the length of a proof.
const MIN_WITNESS: u64 = 32 + 1 + 4;
/// The `input_kind` of a payload that came in chunks.
const CHUNKED: u8 = 8;

const MAX_BATCH_INPUTS: usize = 64;
/// The leaves the runtime reads itself, without the custody balances: two code
/// hashes, the owner, the policy and the quota.
const RUNTIME_KEYS: u64 = 5;
const RUNTIME_VALUES: u64 = 32 + 32 + 32 + 1 + 16;
/// An `ExecutionResult` without an entry in any list, and the shortest write.
const MIN_RESULT: u32 = 2 + 8 + 4 + 4 + 4 + 4 + 32;
const MIN_WRITE: u32 = 32 + 4;

/// One input of a bundle.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    pub input_index: u64,
    /// The canonical encoding.
    pub input: Vec<u8>,
    /// By path, ascending.
    pub witnesses: Vec<Witness>,
    pub result: Vec<u8>,
    /// The payload of a chunked input, and `None` for every other one.
    pub chunks: Option<Vec<u8>>,
}

impl Record {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = self.input_index.to_be_bytes().to_vec();
        put_bytes(&mut out, &self.input);
        out.extend((self.witnesses.len() as u32).to_be_bytes());
        for witness in &self.witnesses {
            witness.put(&mut out);
        }
        put_bytes(&mut out, &self.result);
        if let Some(chunks) = &self.chunks {
            put_bytes(&mut out, chunks);
        }
        out
    }

    fn decode(reader: &mut Reader<'_>, bounds: &Bounds) -> Result<Self, Malformed> {
        let config = &bounds.config;
        let input_index = reader.u64()?;
        let input = reader.bytes(bounds.input)?.to_vec();
        let mut values = 0;
        let mut last: Option<Path> = None;
        let witnesses = reader.list(bounds.witnesses, MIN_WITNESS, |reader, _| {
            let path = reader.array()?;
            ensure(last.replace(path).is_none_or(|last| last < path))?;
            let held = match reader.u8()? {
                0 => Held::Absent,
                1 => {
                    let value = reader.bytes(config.max_state_value_size)?;
                    values += value.len() as u64;
                    ensure(values <= bounds.values)?;
                    Held::Value(value.to_vec())
                }
                2 => {
                    let (len, hash) = (reader.u32()?, reader.array()?);
                    ensure(len <= config.max_state_value_size)?;
                    Held::Digest { len, hash }
                }
                _ => return Err(Malformed),
            };
            let proof = reader.bytes(MAX_PROOF)?.to_vec();
            Ok(Witness { path, held, proof })
        })?;
        let result = reader.bytes(bounds.result)?.to_vec();
        let chunks = if is_chunked(&input) {
            let chunks = reader.bytes(config.max_chunked_payload)?;
            let Input::Chunked { total_size, .. } = Input::decode(&input, config)? else {
                unreachable!("the kind says so");
            };
            ensure(chunks.len() as u64 == total_size)?;
            Some(chunks.to_vec())
        } else {
            None
        };
        Ok(Self {
            input_index,
            input,
            witnesses,
            result,
            chunks,
        })
    }
}

/// Whether a record of `input` has the payload beside it.
pub(crate) fn is_chunked(input: &[u8]) -> bool {
    input.first() == Some(&CHUNKED)
}

impl Witness {
    fn put(&self, out: &mut Vec<u8>) {
        out.extend(self.path);
        match &self.held {
            Held::Absent => out.push(0),
            Held::Value(value) => {
                out.push(1);
                put_bytes(out, value);
            }
            Held::Digest { len, hash } => {
                out.push(2);
                out.extend(len.to_be_bytes());
                out.extend(hash);
            }
        }
        put_bytes(out, &self.proof);
    }

    /// The entry as it stands in a bundle.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        self.put(&mut out);
        out
    }
}

/// How long the parts of a bundle may be.
#[derive(Clone, Debug)]
pub struct Bounds {
    config: RuntimeConfig,
    input: u32,
    result: u32,
    witnesses: u32,
    /// All witnessed values of one input together.
    values: u64,
    records: usize,
}

impl Bounds {
    /// What an honest input can fill under `config`: with these a reader is safe
    /// from anyone's bundle.
    pub fn of(config: &RuntimeConfig) -> Self {
        let own_balances = u64::from(config.max_outbox_per_execution) + 1;
        let writes = config.max_execution_result.saturating_sub(MIN_RESULT) / MIN_WRITE;
        let witnesses = config.max_input_gas / gas::KEY + RUNTIME_KEYS + own_balances;
        Self {
            config: *config,
            // A chunked input has 145 bytes, a call 141 and its payload.
            input: config.max_call_payload.saturating_add(141).max(145),
            result: config.max_execution_result,
            witnesses: (witnesses + u64::from(writes))
                .try_into()
                .unwrap_or(u32::MAX),
            values: (config.max_input_gas / gas::STORAGE_READ.by_length(32))
                .saturating_mul(32)
                .saturating_add(RUNTIME_VALUES + 32 * own_balances),
            records: MAX_BATCH_INPUTS,
        }
    }

    /// Only what every configuration keeps to. The inputs of a batch can have
    /// different ones.
    pub fn widest() -> Self {
        Self {
            config: RuntimeConfig::widest(),
            input: u32::MAX,
            result: u32::MAX,
            witnesses: u32::MAX,
            values: u64::MAX,
            records: usize::MAX,
        }
    }

    /// The records of a bundle. It has one encoding.
    pub fn decode(&self, bundle: &[u8]) -> Result<Vec<Record>, Malformed> {
        let mut reader = Reader(bundle);
        let mut records: Vec<Record> = Vec::new();
        while !reader.0.is_empty() {
            ensure(records.len() < self.records)?;
            let record = Record::decode(&mut reader, self)?;
            ensure((records.last()).is_none_or(|last| last.input_index < record.input_index))?;
            records.push(record);
        }
        Ok(records)
    }
}
