//! The graph of the states a worker holds, against a list of whole states.

use std::collections::{BTreeMap, BTreeSet};

use zeno_wasm_runtime::{Hash, Store, Writes, sha3};
use zeno_wasm_worker::roots::Roots;

type Values = BTreeMap<Hash, Vec<u8>>;

fn key(n: u64) -> Hash {
    sha3(&[&n.to_be_bytes()])
}

fn store(values: &Values) -> Store {
    let mut store = Store::default();
    let writes: Vec<_> = (values.iter())
        .map(|(path, value)| (*path, Some(value.clone())))
        .collect();
    store.apply(&writes).unwrap();
    store
}

/// Checks that a root is held and that its state is `values`.
fn check(roots: &Roots, root: &Hash, values: &Values, keys: u64) {
    let (state, tree) = roots.state(root).expect("the root is held");
    assert_eq!(tree.root(), *root);
    for n in 0..keys {
        let value = values.get(&key(n));
        assert_eq!(state.read(&key(n)).unwrap().as_ref(), value);
        let len = value.map(|value| value.len() as u32);
        assert_eq!(state.len(&key(n)).unwrap(), len);
    }
}

#[test]
fn a_state_that_comes_back_stays_held() {
    let mut roots = Roots::new(Store::default());
    let empty = roots.anchor();
    let write = |value: Option<u8>| Writes::from([(key(0), value.map(|value| vec![value]))]);
    let one = Values::from([(key(0), vec![1])]);
    let two = Values::from([(key(0), vec![2])]);
    let [first, second] = [&one, &two].map(|values| store(values).tree().clone());

    // To `first`, back to the empty state, and to `second` from there.
    roots.add(empty, write(Some(1)), first.clone());
    roots.add(first.root(), write(None), Store::default().tree().clone());
    roots.add(empty, write(Some(2)), second.clone());
    let writes = roots.writes(&first.root()).unwrap();
    roots.accept(&first.root(), writes);
    // The empty state is no anchor any more, but a batch on the anchor leads to it.
    check(&roots, &first.root(), &one, 1);
    check(&roots, &empty, &Values::new(), 1);
    check(&roots, &second.root(), &two, 1);
    let writes = roots.writes(&second.root()).unwrap();
    assert_eq!(writes, write(Some(2)));
    roots.accept(&second.root(), writes);
    assert!(roots.state(&empty).is_none() && roots.state(&first.root()).is_none());
}

#[test]
fn every_held_root_has_its_state() {
    // So few keys and values that states come back all the time.
    const KEYS: u64 = 3;
    let mut seed = 1u64;
    let mut below = |n: u64| {
        seed = seed.wrapping_mul(0x5851_F42D_4C95_7F2D).wrapping_add(1);
        (seed >> 33) % n
    };
    let (mut returned, mut gone) = (0, 0);
    for _ in 0..200 {
        let mut roots = Roots::new(Store::default());
        let mut states = BTreeMap::from([(roots.anchor(), Values::new())]);
        let mut batches: Vec<(Hash, Hash)> = Vec::new();
        for _ in 0..40 {
            let known: Vec<Hash> = states.keys().copied().collect();
            let from = known[below(known.len() as u64) as usize];
            if below(4) > 0 {
                let mut values = states[&from].clone();
                let mut writes = Writes::new();
                for _ in 0..1 + below(2) {
                    let (path, value) = (key(below(KEYS)), below(3));
                    let value = (value > 0).then(|| vec![value as u8; value as usize]);
                    match &value {
                        Some(value) => values.insert(path, value.clone()),
                        None => values.remove(&path),
                    };
                    writes.insert(path, value);
                }
                let tree = store(&values).tree().clone();
                let to = tree.root();
                returned += usize::from(states.contains_key(&to));
                roots.add(from, writes, tree);
                batches.push((from, to));
                states.insert(to, values);
            } else {
                let writes = roots.writes(&from).expect("the root is held");
                roots.accept(&from, writes);
                let mut held = BTreeSet::from([from]);
                while let Some((_, to)) = batches
                    .iter()
                    .find(|(from, to)| held.contains(from) && !held.contains(to))
                {
                    held.insert(*to);
                }
                batches.retain(|(from, _)| held.contains(from));
                for root in states.keys().filter(|root| !held.contains(*root)) {
                    assert!(roots.state(root).is_none());
                    gone += 1;
                }
                states.retain(|root, _| held.contains(root));
                assert_eq!(roots.anchor(), from);
                assert_eq!(*roots.store().values(), states[&from]);
            }
            for (root, values) in &states {
                check(&roots, root, values, KEYS);
            }
        }
    }
    assert!(returned > 1000 && gone > 1000, "{returned} {gone}");
}
