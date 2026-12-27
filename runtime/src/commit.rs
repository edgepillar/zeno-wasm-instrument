//! Hashes over the outcome of an input: the state root, the roots of the event
//! and the outbox list, and the receipt.

use alloc::{collections::BTreeMap, vec, vec::Vec};

use sha3::{Digest, Sha3_256};

use crate::{
    Effects,
    codec::{Event, Hash, Message, Path, encode_writes, put_bytes},
};

const RECEIPT_VERSION: u16 = 1;

pub fn sha3(parts: &[&[u8]]) -> Hash {
    let mut hasher = Sha3_256::new();
    for part in parts {
        hasher.update(part);
    }
    hasher.finalize().into()
}

/// The root of the `smt-v2` tree over `leaves`. Follows `common/trie/compute.go`
/// of go-zenon.
pub fn state_root(leaves: &BTreeMap<Path, Vec<u8>>) -> Hash {
    let leaves: Vec<_> = leaves
        .iter()
        .map(|(path, value)| {
            let len = (value.len() as u32).to_be_bytes();
            (*path, sha3(&[&[0], path, &len, &sha3(&[value])]))
        })
        .collect();
    subtree_root(&leaves)
}

/// The paths are sorted, so the first and the last one part at the highest node.
fn subtree_root(leaves: &[(Path, Hash)]) -> Hash {
    let (Some((first, hash)), Some((last, _))) = (leaves.first(), leaves.last()) else {
        return [0; 32];
    };
    if leaves.len() == 1 {
        return *hash;
    }
    let byte = (0..32)
        .find(|at| first[*at] != last[*at])
        .expect("two paths differ");
    let bit = (first[byte] ^ last[byte]).leading_zeros() as usize;
    let (left, right) =
        leaves.split_at(leaves.partition_point(|(path, _)| path[byte] << bit & 0x80 == 0));
    let level = (8 * byte + bit) as u8;
    sha3(&[&[1, level], &subtree_root(left), &subtree_root(right)])
}

/// The most steps Settlement follows in the proof of a list.
const MAX_LIST_DEPTH: usize = 22;

/// The levels of the tree over a list, in its order, from the leaves to the root.
/// A node without a sibling moves up as it is.
fn list_levels(elements: impl Iterator<Item = Vec<u8>>) -> Vec<Vec<Hash>> {
    let mut levels = vec![elements.map(|element| sha3(&[&[0], &element])).collect()];
    loop {
        let last: &Vec<Hash> = levels.last().expect("the leaves are there");
        if last.len() <= 1 {
            return levels;
        }
        let next = last
            .chunks(2)
            .map(|pair| match pair {
                [left, right] => sha3(&[&[1], left, right]),
                _ => pair[0],
            })
            .collect();
        levels.push(next);
    }
}

pub(crate) fn list_root(elements: impl Iterator<Item = Vec<u8>>) -> Hash {
    let levels = list_levels(elements);
    levels[levels.len() - 1]
        .first()
        .copied()
        .unwrap_or_default()
}

/// The root over a list, and for each element the proof that it is in it.
pub fn list_proofs(elements: &[Vec<u8>]) -> (Hash, Vec<Vec<u8>>) {
    let levels = list_levels(elements.iter().cloned());
    let (root, below) = levels.split_last().expect("the leaves are there");
    let proofs = (0..elements.len())
        .map(|mut at| {
            let mut steps: Vec<(u8, Hash)> = Vec::new();
            for level in below {
                // 0 puts the sibling on the left, 1 on the right.
                if let Some(sibling) = level.get(at ^ 1) {
                    steps.push((u8::from(at % 2 == 0), *sibling));
                }
                at /= 2;
            }
            let mut proof = (steps.len() as u32).to_be_bytes().to_vec();
            for (side, sibling) in steps {
                proof.push(side);
                proof.extend(sibling);
            }
            proof
        })
        .collect();
    (root.first().copied().unwrap_or_default(), proofs)
}

/// Whether a proof puts `element` into the list with this root.
pub fn in_list(root: &Hash, element: &[u8], proof: &[u8]) -> bool {
    let Some((count, steps)) = proof.split_first_chunk::<4>() else {
        return false;
    };
    let (steps, rest) = steps.as_chunks::<33>();
    if u32::from_be_bytes(*count) as usize != steps.len()
        || !rest.is_empty()
        || steps.len() > MAX_LIST_DEPTH
    {
        return false;
    }
    let mut hash = sha3(&[&[0], element]);
    for [side, sibling @ ..] in steps {
        hash = match side {
            0 => sha3(&[&[1], sibling, &hash]),
            1 => sha3(&[&[1], &hash, sibling]),
            _ => return false,
        };
    }
    hash == *root
}

/// The canonical receipt of one input. Follows `assembleReceipt` of
/// `internal/batch/builder.go`.
pub fn receipt(input_index: u64, input_hash: &Hash, batch_id: u64, effects: &Effects) -> Vec<u8> {
    let hash_unless = |empty: bool, bytes: &[u8]| if empty { [0; 32] } else { sha3(&[bytes]) };
    let writes = hash_unless(effects.writes.is_empty(), &encode_writes(&effects.writes));
    let returned = hash_unless(effects.return_data.is_empty(), &effects.return_data);

    let mut out = RECEIPT_VERSION.to_be_bytes().to_vec();
    out.extend(input_index.to_be_bytes());
    out.extend(input_hash);
    out.extend(batch_id.to_be_bytes());
    out.extend([effects.contract, effects.code_hash].concat());
    out.push(effects.status as u8);
    out.extend(effects.gas_used.to_be_bytes());
    out.extend(effects.abort_code.to_be_bytes());
    out.extend([writes, returned].concat());
    out.extend(list_root(effects.events.iter().map(Event::encode)));
    out.extend((effects.events.len() as u32).to_be_bytes());
    out.extend(list_root(effects.outbox.iter().map(Message::encode)));
    out.extend((effects.outbox.len() as u32).to_be_bytes());
    out
}

/// The receipts of a batch as a node stores them beside the bundle.
pub fn sidecar(receipts: &[Vec<u8>]) -> Vec<u8> {
    let mut out = (receipts.len() as u32).to_be_bytes().to_vec();
    for receipt in receipts {
        put_bytes(&mut out, receipt);
    }
    out
}
