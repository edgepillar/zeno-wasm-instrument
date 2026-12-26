//! The local keys the runtime keeps for itself. A contract key has 32 bytes at
//! most, so the 34 bytes of a custody key need no protection.

use crate::{
    codec::{Hash, Path},
    commit::sha3,
};

pub(crate) const CODE_HASH: &[u8] = &[0, 1];
pub(crate) const PRE_CODE_HASH: &[u8] = &[0, 2];
pub(crate) const UPGRADE_POLICY: &[u8] = &[0, 3];
pub(crate) const OWNER: &[u8] = &[0, 4];
pub(crate) const QUOTA: &[u8] = &[0, 5];
/// The asset follows it.
pub(crate) const CUSTODY: &[u8] = &[0, 6];

/// The keys no contract may write. They are compared whole: a longer key that
/// begins with one is an ordinary key.
pub(crate) const RESERVED: [&[u8]; 5] = [CODE_HASH, PRE_CODE_HASH, UPGRADE_POLICY, OWNER, QUOTA];

/// Where a contract's local key lies in the state tree.
pub fn path(contract: &Hash, local: &[u8]) -> Path {
    sha3(&[contract, local])
}
