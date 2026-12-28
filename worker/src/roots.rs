//! The states a worker holds: one that is durable, the anchor, and those the
//! batches on top of it lead to. A state goes by its root.
//!
//! A batch can bring an earlier state back: it takes away a key an earlier one
//! wrote. So these are not a chain or a tree of batches but a graph of roots, and
//! any way from the anchor to a root gives the same state.

use std::{
    collections::{BTreeMap, VecDeque, btree_map::Entry},
    rc::Rc,
};

use zeno_wasm_runtime::{Hash, Overlay, State, Store, Tree, Writes};

pub struct Roots {
    anchor: Rc<Store>,
    batches: Vec<Batch>,
}

/// What leads from one root to another.
struct Batch {
    from: Hash,
    to: Hash,
    writes: Rc<Writes>,
    tree: Tree,
}

impl Roots {
    pub fn new(anchor: Store) -> Self {
        Self {
            anchor: Rc::new(anchor),
            batches: Vec::new(),
        }
    }

    pub fn anchor(&self) -> Hash {
        self.anchor.tree().root()
    }

    pub fn store(&self) -> &Store {
        &self.anchor
    }

    /// Every root that can be reached, with the batch that leads to it first.
    fn reached(&self, from: Hash) -> BTreeMap<Hash, Option<usize>> {
        let mut leaving: BTreeMap<&Hash, Vec<usize>> = BTreeMap::new();
        for (at, batch) in self.batches.iter().enumerate() {
            leaving.entry(&batch.from).or_default().push(at);
        }
        let mut reached = BTreeMap::from([(from, None)]);
        let mut next = VecDeque::from([from]);
        while let Some(root) = next.pop_front() {
            for &at in leaving.get(&root).into_iter().flatten() {
                let to = self.batches[at].to;
                if let Entry::Vacant(new) = reached.entry(to) {
                    new.insert(Some(at));
                    next.push_back(to);
                }
            }
        }
        reached
    }

    /// The batches from the anchor to a root, or `None` for one that is not held.
    fn way(&self, root: &Hash) -> Option<Vec<&Batch>> {
        let reached = self.reached(self.anchor());
        let mut way = Vec::new();
        let mut at = *reached.get(root)?;
        while let Some(batch) = at {
            way.push(&self.batches[batch]);
            at = reached[&self.batches[batch].from];
        }
        way.reverse();
        Some(way)
    }

    /// The state with this root.
    pub fn state(&self, root: &Hash) -> Option<(Rc<dyn State>, Tree)> {
        let way = self.way(root)?;
        let tree = way.last().map_or(self.anchor.tree(), |last| &last.tree);
        let anchor: Rc<dyn State> = self.anchor.clone();
        let state = way.iter().fold(anchor, |base, batch| {
            let writes = batch.writes.clone();
            Rc::new(Overlay { base, writes })
        });
        Some((state, tree.clone()))
    }

    /// Adds the state after a batch on `from`.
    pub fn add(&mut self, from: Hash, writes: Writes, tree: Tree) {
        let to = tree.root();
        let mut batches = self.batches.iter();
        if from != to && !batches.any(|batch| (batch.from, batch.to) == (from, to)) {
            self.batches.push(Batch {
                from,
                to,
                writes: Rc::new(writes),
                tree,
            });
        }
    }

    /// What has to be written to make a root the anchor.
    pub fn writes(&self, root: &Hash) -> Option<Writes> {
        let way = self.way(root)?;
        let writes = way.iter().flat_map(|batch| batch.writes.iter());
        Some(writes.map(|(path, value)| (*path, value.clone())).collect())
    }

    /// Makes a root the anchor, whose `writes` are durable. Every root that is not
    /// built on it is gone.
    pub fn accept(&mut self, root: &Hash, writes: Writes) {
        let writes: Vec<_> = writes.into_iter().collect();
        let anchor = Rc::make_mut(&mut self.anchor).apply(&writes);
        assert_eq!(anchor, Ok(*root), "the way leads to its end");
        let reached = self.reached(*root);
        self.batches
            .retain(|batch| reached.contains_key(&batch.from));
    }
}
