//! Every vector of `smt-v2-test-vectors.json`: the roots, the nodes and the
//! proofs byte for byte, the proofs that must be refused, and the writes of an
//! input from its witnesses alone.

mod common;

use std::collections::BTreeMap;

use common::{array, bytes, list, map, unhex, vectors};
use serde_json::Value;
use zeno_wasm_runtime::{Claim, EMPTY, Leaf, Refused, Tree, sha3, state_root};

type Path = [u8; 32];
type Leaves = BTreeMap<Path, Vec<u8>>;

fn hash(vector: &Value, name: &str) -> [u8; 32] {
    array(bytes(vector, name))
}

fn tree_of(leaves: &Leaves) -> Tree {
    let mut tree = Tree::default();
    for (path, value) in leaves {
        tree.write(path, Some(value)).unwrap();
    }
    tree
}

/// A write of a vector, whatever it calls the value.
fn write(entry: &Value) -> (Path, Option<Vec<u8>>) {
    let value = entry.get("new_value").or(entry.get("value"));
    let value = value
        .and_then(Value::as_str)
        .filter(|text| *text != "EMPTY");
    (hash(entry, "key"), value.map(unhex))
}

fn apply(tree: &mut Tree, entries: &Value) {
    for entry in list(entries) {
        let (path, value) = write(entry);
        tree.write(&path, value.as_deref()).unwrap();
    }
}

fn check(root: &[u8; 32], path: Path, value: Option<&[u8]>, proof: &[u8]) -> Result<Tree, Refused> {
    let leaf = value.map(|value| Leaf::new(path, value));
    Tree::open(root, &[Claim { path, leaf, proof }])
}

#[test]
fn every_vector_of_the_tree_holds() {
    let file = vectors("artifacts/smt-v2-test-vectors.json");
    let (mut roots, mut proofs, mut refused, mut stateless) = (0, 0, 0, 0);
    for vector in list(&file["vectors"]) {
        let id = vector["id"].as_str().unwrap();
        if vector.get("initial_state").is_some() {
            let mut tree = tree_of(&map(&vector["initial_state"], |value| value));
            if vector.get("root_before").is_some() {
                assert_eq!(tree.root(), hash(vector, "root_before"), "{id}");
            }
            let steps = vector.get("steps").map(list);
            for (at, entry) in list(&vector["operations"]).iter().enumerate() {
                let (path, value) = write(entry);
                tree.write(&path, value.as_deref()).unwrap();
                if let Some(steps) = steps {
                    assert_eq!(tree.root(), hash(&steps[at], "incremental_root"), "{id}");
                }
            }

            let leaves: Leaves = map(&vector["resulting_state"], |value| value);
            let root = hash(vector, "expected_root");
            assert_eq!(tree.root(), root, "{id}");
            assert_eq!(state_root(&leaves), root, "{id}");
            assert_eq!(tree_of(&leaves).root(), root, "{id}");
            roots += 1;

            // A tree of one leaf has the leaf's hash for a root.
            let hashes: BTreeMap<Path, [u8; 32]> = map(&vector["expected_leaf_hashes"], array);
            for (path, value) in &leaves {
                let alone = tree_of(&Leaves::from([(*path, value.clone())]));
                assert_eq!(alone.root(), hashes[path], "{id}");
            }
            for node in vector.get("expected_nodes").map_or(&[][..], list) {
                let level = node["level"].as_u64().unwrap() as u8;
                let sides = [bytes(node, "left"), bytes(node, "right")].concat();
                assert_eq!(sha3(&[&[1, level], &sides]), hash(node, "hash"), "{id}");
            }

            for name in ["expected_inclusion_proof", "expected_non_inclusion_proof"] {
                let Some(wanted) = vector.get(name) else {
                    continue;
                };
                let (path, value) = write(wanted);
                let (leaf, proof) = tree.prove(&path).unwrap();
                assert_eq!(proof, bytes(wanted, "serialized"), "{id}");
                assert_eq!(leaf, value.as_deref().map(|value| Leaf::new(path, value)));
                check(&root, path, value.as_deref(), &proof).unwrap();
                // The same proof under the hash of the key, as L1 has its paths.
                let hashed = sha3(&[&path]);
                let other = check(&root, hashed, value.as_deref(), &proof);
                assert!(value.is_none() || other.is_err(), "{id}");
                proofs += 1;
            }
        } else if let Some(steps) = vector.get("diff_steps") {
            let mut tree = Tree::default();
            for step in list(steps) {
                apply(&mut tree, &step["diff"]);
                assert_eq!(tree.root(), hash(step, "incremental_root"), "{id}");
                assert_eq!(
                    tree.root(),
                    state_root(&map(&step["resulting_state"], |v| v))
                );
            }
            roots += 1;
        } else if let Some(entries) = vector.get("invalid_proofs") {
            for entry in list(entries) {
                let (root, (path, value)) = (hash(entry, "root"), write(entry));
                let value = value.filter(|_| entry["claim"] == "present");
                let error = check(&root, path, value.as_deref(), &bytes(entry, "serialized"));
                let wanted = match entry["rejected_at"].as_str().unwrap() {
                    "decode" => Refused::Malformed,
                    _ => Refused::Unproven,
                };
                assert_eq!(error.err(), Some(wanted), "{id}: {}", entry["reason"]);
                refused += 1;
            }
        } else if let Some(witnesses) = vector.get("witnesses") {
            let proofs: Vec<Vec<u8>> = list(witnesses).iter().map(|w| bytes(w, "proof")).collect();
            let claims: Vec<Claim<'_>> = (list(witnesses).iter().zip(&proofs))
                .map(|(witness, proof)| {
                    let (path, value) = write(witness);
                    let leaf = value.as_deref().map(|value| Leaf::new(path, value));
                    Claim { path, leaf, proof }
                })
                .collect();
            let mut tree = Tree::open(&hash(vector, "pre_state_root"), &claims).unwrap();
            // The part of the tree they open proves them again.
            for claim in &claims {
                let proof = (claim.leaf, claim.proof.to_vec());
                assert_eq!(tree.prove(&claim.path).unwrap(), proof, "{id}");
            }
            apply(&mut tree, &vector["statediff"]);
            assert_eq!(
                tree.root(),
                hash(vector, "expected_post_state_root"),
                "{id}"
            );
            stateless += 1;
        } else {
            // It asks for `RootOfLeaves` over the vectors above, which they had.
            assert_eq!(id, "CV-PATH-2");
        }
    }
    assert_eq!((roots, proofs, refused, stateless), (24, 26, 12, 3));
}

/// A generator that needs no crate: the state of splitmix64.
struct Random(u64);

impl Random {
    fn below(&mut self, limit: usize) -> usize {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ z >> 30).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ z >> 27).wrapping_mul(0x94D0_49BB_1331_11EB);
        ((z ^ z >> 31) % limit as u64) as usize
    }

    /// Few enough bits vary that paths share long prefixes.
    fn path(&mut self) -> Path {
        let mut path = [0; 32];
        for _ in 0..self.below(5) {
            let at = [0, 1, 2, 3, 7, 8, 9, 100, 254, 255][self.below(10)];
            path[at / 8] ^= 0x80 >> (at % 8);
        }
        path
    }
}

/// Any writes to any keys give the root of the whole tree when the proofs of
/// these keys are all there is, and a write to another key is never wrong: it
/// gives that root too, or it halts.
#[test]
fn proofs_are_enough_for_the_writes_they_cover() {
    let mut random = Random(1);
    let (mut covered, mut reached, mut halted, mut proven) = (0, 0, 0, 0);
    for _ in 0..20_000 {
        let mut leaves = Leaves::new();
        for _ in 0..random.below(12) {
            leaves.insert(random.path(), vec![random.below(3) as u8; random.below(3)]);
        }
        let mut whole = tree_of(&leaves);
        let root = whole.root();
        assert_eq!(root, state_root(&leaves));
        let keys: Vec<Path> = (0..random.below(6)).map(|_| random.path()).collect();
        let proofs: Vec<_> = keys.iter().map(|key| whole.prove(key).unwrap()).collect();
        let claims: Vec<Claim<'_>> = (keys.iter().zip(&proofs))
            .map(|(path, (leaf, proof))| Claim {
                path: *path,
                leaf: *leaf,
                proof,
            })
            .collect();
        let mut part = Tree::open(&root, &claims).unwrap();

        for _ in 0..random.below(8) {
            let known = !keys.is_empty() && random.below(4) > 0;
            let path = if known {
                keys[random.below(keys.len())]
            } else {
                random.path()
            };
            let value = (random.below(2) == 0).then(|| vec![7; random.below(3)]);
            let before = part.clone();
            match part.write(&path, value.as_deref()) {
                Ok(()) => reached += u32::from(!known),
                Err(_) => {
                    assert!(!keys.contains(&path), "a proven key can be written");
                    assert_eq!(
                        part.root(),
                        before.root(),
                        "a halt leaves the tree as it was"
                    );
                    halted += 1;
                    continue;
                }
            }
            covered += u32::from(known);
            whole.write(&path, value.as_deref()).unwrap();
            match value {
                Some(value) => leaves.insert(path, value),
                None => leaves.remove(&path),
            };
            assert_eq!(part.root(), whole.root());
            assert_eq!(part.root(), state_root(&leaves));
            // Where a leaf is gone, its sibling may be a hash: the key now ends
            // somewhere in what no proof opened.
            for key in &keys {
                if let Ok(proof) = part.prove(key) {
                    assert_eq!(proof, whole.prove(key).unwrap());
                    proven += 1;
                }
            }
        }
    }
    assert!(
        covered > 10_000 && reached > 1000 && halted > 1000 && proven > 10_000,
        "{covered} {reached} {halted} {proven}"
    );
}

/// `open` accepts a set of claims exactly when each of them holds alone.
#[test]
fn a_set_of_claims_holds_when_each_one_does() {
    let mut random = Random(2);
    let (mut held, mut refused) = (0, 0);
    for _ in 0..40_000 {
        let mut leaves = Leaves::new();
        for _ in 0..random.below(12) {
            leaves.insert(random.path(), vec![random.below(3) as u8]);
        }
        let tree = tree_of(&leaves);
        let mut set: Vec<(Path, Option<Leaf>, Vec<u8>)> = (0..1 + random.below(5))
            .map(|_| {
                let path = random.path();
                let (leaf, proof) = tree.prove(&path).unwrap();
                (path, leaf, proof)
            })
            .collect();
        for _ in 0..random.below(2) {
            let (at, other) = (random.below(set.len()), random.below(set.len()));
            match random.below(10) {
                // The same hashes at another level.
                6 | 7 if set[at].2[1..33] != EMPTY => {
                    let levels = |set: bool, proof: &[u8]| -> Vec<usize> {
                        let bit = |at: &usize| proof[1 + at / 8] << (at % 8) & 0x80 != 0;
                        (0..256).filter(|at| bit(at) == set).collect()
                    };
                    let (from, to) = (levels(true, &set[at].2), levels(false, &set[at].2));
                    let (from, to) = (from[random.below(from.len())], to[random.below(to.len())]);
                    for level in [from, to] {
                        set[at].2[1 + level / 8] ^= 0x80 >> (level % 8);
                    }
                }
                // A walk that goes on below its leaf.
                8 | 9 if set[at].2[32] & 1 == 0 => {
                    set[at].2[32] |= 1;
                    set[at].2.splice(33..33, [5; 32]);
                }
                0 => set[at].0 = random.path(),
                1 => set[at].1 = set[other].1,
                2 => set[at].2 = set[other].2.clone(),
                3 => {
                    let leaf = Leaf::new(set[at].0, &[random.below(3) as u8]);
                    set[at].1 = Some(leaf);
                }
                _ => {
                    let bit = random.below(8 * set[at].2.len());
                    set[at].2[bit / 8] ^= 0x80 >> (bit % 8);
                }
            }
        }
        let claims: Vec<Claim<'_>> = (set.iter())
            .map(|(path, leaf, proof)| Claim {
                path: *path,
                leaf: *leaf,
                proof,
            })
            .collect();
        let alone = (claims.iter()).all(|claim| Tree::open(&tree.root(), &[*claim]).is_ok());
        assert_eq!(Tree::open(&tree.root(), &claims).is_ok(), alone);
        *if alone { &mut held } else { &mut refused } += 1;
    }
    assert!(held > 10_000 && refused > 5000, "{held} {refused}");
    assert!(
        Tree::open(&EMPTY, &[])
            .unwrap()
            .write(&[0; 32], None)
            .is_ok()
    );

    // A leaf that is not the key's own proves nothing about the key.
    let leaf = Leaf::new([1; 32], b"value");
    let tree = tree_of(&Leaves::from([(leaf.path, b"value".to_vec())]));
    let (_, proof) = tree.prove(&leaf.path).unwrap();
    for (path, holds) in [(leaf.path, true), ([2; 32], false)] {
        let claim = Claim {
            path,
            leaf: Some(leaf),
            proof: &proof,
        };
        assert_eq!(Tree::open(&tree.root(), &[claim]).is_ok(), holds);
    }
}
