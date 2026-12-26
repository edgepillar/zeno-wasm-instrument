//! Writes state trees, one JSON object a line: writes in some order, the root
//! after them, proofs, claims about them that may be false, and the root after
//! the writes of an input that had only the proofs. `go/trees_test.go` gives the
//! same to `common/trie` of go-zenon and compares.
//!
//! ```text
//! trees <first tree> <number of trees> > <file or pipe>
//! ```

#[path = "../../examples/corpus/mod.rs"]
mod corpus;

use std::{
    collections::BTreeMap,
    env,
    fmt::Write as _,
    io::{BufWriter, Write, stdout},
};

use corpus::Random;
use zeno_wasm_runtime::{Claim, Leaf, Refused, Tree, sha3, state_root};

type Path = [u8; 32];
type Entry = (Path, Option<Vec<u8>>);

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut text, byte| {
        let _ = write!(text, "{byte:02x}");
        text
    })
}

fn json(entries: &[Entry]) -> String {
    let entries: Vec<String> = (entries.iter())
        .map(|(path, value)| match value {
            Some(value) => format!("[\"{}\",\"{}\"]", hex(path), hex(value)),
            None => format!("[\"{}\",null]", hex(path)),
        })
        .collect();
    format!("[{}]", entries.join(","))
}

/// A path like a hash, or one that parts from an earlier path in any bit.
fn path(random: &mut Random, known: &[Path]) -> Path {
    if known.is_empty() || random.chance(25) {
        return if random.chance(20) {
            [0; 32]
        } else {
            sha3(&[&random.next().to_be_bytes()])
        };
    }
    let mut path = known[random.below(known.len())];
    match random.below(4) {
        0 => {}
        1 => {
            let at = random.below(12);
            path[at / 8] ^= 0x80 >> (at % 8);
        }
        2 => {
            let at = 255 - random.below(12);
            path[at / 8] ^= 0x80 >> (at % 8);
        }
        _ => {
            // Nothing in common after the first bit that differs.
            let at = random.below(256);
            path[at / 8] ^= 0x80 >> (at % 8);
            for byte in &mut path[at / 8 + 1..] {
                *byte = random.next() as u8;
            }
        }
    }
    path
}

fn value(random: &mut Random) -> Vec<u8> {
    let len = [0, 0, 1, 1, 32, 33, 300][random.below(7)];
    vec![random.below(3) as u8; len]
}

fn write_all(tree: &mut Tree, entries: &[Entry]) {
    for (path, value) in entries {
        tree.write(path, value.as_deref())
            .expect("a proof opened it");
    }
}

fn main() {
    let args: Vec<u64> = (env::args().skip(1))
        .map(|arg| arg.parse().expect("a number"))
        .collect();
    let [first, trees] = args[..] else {
        eprintln!("trees <first tree> <number of trees>");
        std::process::exit(2);
    };
    let mut out = BufWriter::with_capacity(1 << 20, stdout().lock());
    let mut verdicts = BTreeMap::new();
    for seed in first..first + trees {
        let random = &mut Random(seed);
        let mut known: Vec<Path> = Vec::new();
        let mut entries: Vec<Entry> = Vec::new();
        // Now and then every bit of one path has a node.
        if random.chance(1) {
            known.push(sha3(&[&seed.to_be_bytes()]));
            for at in 0..256 {
                let mut path = known[0];
                path[at / 8] ^= 0x80 >> (at % 8);
                entries.push((path, Some(vec![1])));
            }
        }
        for _ in 0..random.below(40) {
            let path = path(random, &known);
            known.push(path);
            entries.push((path, (!random.chance(20)).then(|| value(random))));
        }
        let mut tree = Tree::default();
        write_all(&mut tree, &entries);
        let mut leaves = BTreeMap::new();
        for (path, value) in &entries {
            match value {
                Some(value) => leaves.insert(*path, value.clone()),
                None => leaves.remove(path),
            };
        }
        let root = tree.root();
        assert_eq!(root, state_root(&leaves));

        let keys: Vec<Path> = (0..random.below(8)).map(|_| path(random, &known)).collect();
        let proofs: Vec<Vec<u8>> = (keys.iter())
            .map(|key| {
                let (leaf, proof) = tree.prove(key).expect("the tree is whole");
                let value = leaves.get(key).map(|value| Leaf::new(*key, value));
                assert_eq!(leaf, value);
                proof
            })
            .collect();
        let claims: Vec<Claim<'_>> = (keys.iter().zip(&proofs))
            .map(|(path, proof)| Claim {
                path: *path,
                leaf: leaves.get(path).map(|value| Leaf::new(*path, value)),
                proof,
            })
            .collect();
        let mut part = Tree::open(&root, &claims).expect("every claim holds");

        let mut writes: Vec<Entry> = Vec::new();
        for key in &keys {
            if random.chance(70) {
                writes.push((*key, random.chance(60).then(|| value(random))));
            }
        }
        writes.sort();
        write_all(&mut part, &writes);
        write_all(&mut tree, &writes);
        assert_eq!(part.root(), tree.root());

        // The same claims with something changed.
        let mut lines = Vec::new();
        for _ in 0..if keys.is_empty() { 0 } else { 6 } {
            let (at, other) = (random.below(keys.len()), random.below(keys.len()));
            let mut proof = proofs[at].clone();
            let (mut path, mut value) = (keys[at], leaves.get(&keys[at]).cloned());
            match random.below(16) {
                // The same hashes at another level.
                12 | 13 if proof[1..33] != [0; 32] => {
                    let bit = |at: usize| proof[1 + at / 8] << (at % 8) & 0x80 != 0;
                    let (set, free): (Vec<usize>, Vec<usize>) = (0..256).partition(|at| bit(*at));
                    if !free.is_empty() {
                        let (from, to) =
                            (set[random.below(set.len())], free[random.below(free.len())]);
                        for level in [from, to] {
                            proof[1 + level / 8] ^= 0x80 >> (level % 8);
                        }
                    }
                }
                // A walk that goes on below its leaf.
                14 | 15 if proof[32] & 1 == 0 => {
                    proof[32] |= 1;
                    proof.splice(33..33, [5; 32]);
                }
                0 => {}
                1 => path = keys[other],
                2 => value = leaves.get(&keys[other]).cloned(),
                3 => value = Some(self::value(random)),
                4 => value = None,
                5 => proof = proofs[other].clone(),
                6 => proof[0] = random.below(4) as u8,
                7 => proof.truncate(random.below(proof.len())),
                8 => proof.push(0),
                9 => {
                    let at = random.below(256);
                    path[at / 8] ^= 0x80 >> (at % 8);
                }
                10 if proof.len() >= 65 => proof[33..65].fill(0),
                _ => {
                    let at = random.below(8 * proof.len());
                    proof[at / 8] ^= 0x80 >> (at % 8);
                }
            }
            let claim = Claim {
                path,
                leaf: value.as_ref().map(|value| Leaf::new(path, value)),
                proof: &proof,
            };
            let verdict = match Tree::open(&root, &[claim]).err() {
                None => "holds",
                Some(Refused::Malformed) => "malformed",
                Some(Refused::Unproven) => "unproven",
            };
            let all: Vec<Claim<'_>> = claims.iter().copied().chain([claim]).collect();
            assert_eq!(Tree::open(&root, &all).is_ok(), verdict == "holds");
            *verdicts.entry(verdict).or_insert(0) += 1;
            lines.push(format!(
                "{{\"path\":\"{}\",\"value\":{},\"proof\":\"{}\",\"verdict\":\"{verdict}\"}}",
                hex(&path),
                value.map_or("null".to_owned(), |value| format!("\"{}\"", hex(&value))),
                hex(&proof),
            ));
        }

        let proofs: Vec<String> = (keys.iter().zip(&proofs))
            .map(|(key, proof)| format!("[\"{}\",\"{}\"]", hex(key), hex(proof)))
            .collect();
        writeln!(
            out,
            "{{\"entries\":{},\"root\":\"{}\",\"proofs\":[{}],\"claims\":[{}],\"writes\":{},\"after\":\"{}\"}}",
            json(&entries),
            hex(&root),
            proofs.join(","),
            lines.join(","),
            json(&writes),
            hex(&part.root()),
        )
        .expect("write a tree");
    }
    out.flush().expect("write the trees");
    eprintln!("{trees} trees, claims: {verdicts:?}");
}
