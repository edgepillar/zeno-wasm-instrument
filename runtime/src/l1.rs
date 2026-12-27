//! What an input reads from L1: the withdrawal caps of the assets it takes out.
//! They come from outside with a proof, and the momentum the input's record names
//! decides whether they hold. Follows `chain/nom/momentum_header.go` of go-zenon
//! and `internal/settlement` of zeno-executor.

use alloc::vec::Vec;

use crate::{
    Halt,
    codec::{Address, AssetId, Hash, Malformed, Path, Reader},
    commit::sha3,
    tree::{Claim, Leaf, Tree},
    u256::{U256, ZERO},
};

/// The first momentum version with fusion and work prices, and the first with a
/// state root.
const WITH_PRICES: u64 = 2;
const WITH_STATE_ROOT: u64 = 3;
/// `z1qxemdeddedxsettlementxxxxxxxxxxqtmqrx9`.
const SETTLEMENT: Address = [
    0x01, 0xb3, 0xb6, 0xe5, 0xad, 0xcb, 0x4d, 0x0c, 0xad, 0x7f, 0xce, 0xf3, 0x35, 0x98, 0xc6, 0x31,
    0x8c, 0x63, 0x18, 0xc0,
];
/// Where L1's state keeps the storage of its contracts, and Settlement its
/// `AssetConfig`.
const CONTRACTS: u8 = 0x03;
const STORAGE: u8 = 0x04;
const ASSET_CONFIG: u8 = 0x16;
const MAX_PROOF: u32 = 33 + 256 * 32 + 68;

/// The fields of a momentum that its hash covers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MomentumHeader {
    pub version: u64,
    pub chain: u64,
    pub previous: Hash,
    pub height: u64,
    pub time: u64,
    pub data_hash: Hash,
    pub content_hash: Hash,
    pub changes_hash: Hash,
    pub fusion_price: u64,
    pub work_price: u64,
    pub state_root: Hash,
    pub schedule_hash: Hash,
}

impl MomentumHeader {
    pub fn hash(&self) -> Hash {
        let mut out = [self.version, self.chain].map(u64::to_be_bytes).concat();
        out.extend(self.previous);
        out.extend([self.height, self.time].map(u64::to_be_bytes).concat());
        out.extend([self.data_hash, self.content_hash, self.changes_hash].concat());
        if self.version >= WITH_PRICES {
            let prices = [self.fusion_price, self.work_price];
            out.extend(prices.map(u64::to_be_bytes).concat());
        }
        if self.version >= WITH_STATE_ROOT {
            out.extend([self.state_root, self.schedule_hash].concat());
        }
        sha3(&[&out])
    }

    fn decode(reader: &mut Reader<'_>) -> Result<Self, Malformed> {
        Ok(Self {
            version: reader.u64()?,
            chain: reader.u64()?,
            previous: reader.array()?,
            height: reader.u64()?,
            time: reader.u64()?,
            data_hash: reader.array()?,
            content_hash: reader.array()?,
            changes_hash: reader.array()?,
            fusion_price: reader.u64()?,
            work_price: reader.u64()?,
            state_root: reader.array()?,
            schedule_hash: reader.array()?,
        })
    }
}

/// The answer to one read: the header of the momentum, and of each asset its cap
/// or that it has none, with the proof.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CapRead {
    pub header: MomentumHeader,
    pub caps: Vec<(Option<U256>, Vec<u8>)>,
}

impl CapRead {
    /// The header's fields, all of them whatever its version, and for each of
    /// `count` assets a flag, the cap if there is one, and the proof behind its
    /// length.
    pub fn decode(reader: &mut Reader<'_>, count: usize) -> Result<Self, Malformed> {
        let header = MomentumHeader::decode(reader)?;
        let caps = (0..count).map(|_| {
            let cap = match reader.u8()? {
                0 => None,
                1 => Some(reader.array()?),
                _ => return Err(Malformed),
            };
            Ok((cap, reader.bytes(MAX_PROOF)?.to_vec()))
        });
        let caps = caps.collect::<Result<_, _>>()?;
        Ok(Self { header, caps })
    }

    /// The caps of `assets` in `domain`, if the momentum with the hash `momentum`
    /// has them in its state. An asset without a configuration has the cap 0.
    pub fn verify(
        &self,
        momentum: &Hash,
        domain: u32,
        assets: &[AssetId],
    ) -> Result<Vec<U256>, Halt> {
        if self.header.version < WITH_STATE_ROOT || self.header.hash() != *momentum {
            return Err(Halt("the header is not the one of the input's momentum"));
        }
        if self.caps.len() != assets.len() {
            return Err(Halt("the L1 read has another number of assets"));
        }
        let paths: Vec<Path> = (assets.iter().map(|asset| cap_path(domain, asset))).collect();
        let claims: Vec<Claim<'_>> = (paths.iter().zip(&self.caps))
            .map(|(path, (cap, proof))| Claim {
                path: *path,
                leaf: cap.as_ref().map(|cap| Leaf::new(*path, cap)),
                proof,
            })
            .collect();
        Tree::open(&self.header.state_root, &claims)
            .map_err(|_| Halt("a cap is not in the state of the input's momentum"))?;
        Ok((self.caps.iter().map(|(cap, _)| cap.unwrap_or(ZERO))).collect())
    }
}

/// Where L1's state tree has the `AssetConfig` of an asset, whose value is the cap.
pub fn cap_path(domain: u32, asset: &AssetId) -> Path {
    sha3(&[
        &[CONTRACTS],
        &SETTLEMENT,
        &[STORAGE, ASSET_CONFIG],
        &domain.to_be_bytes(),
        asset,
    ])
}
