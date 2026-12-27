//! The state an input sees, and what it saw. Follows `internal/state`.

use alloc::{collections::BTreeMap, rc::Rc, vec::Vec};

use crate::{
    Halt,
    codec::{Hash, Path, Write},
    tree::{Leaf, Tree},
};

/// The state before an input. An error halts the batch: a node that cannot read
/// its state has no outcome to report.
pub trait State {
    /// The length of the value at `path`.
    fn len(&self, path: &Path) -> Result<Option<u32>, Halt>;
    /// The value at `path`.
    fn read(&self, path: &Path) -> Result<Option<Vec<u8>>, Halt>;
}

impl State for BTreeMap<Path, Vec<u8>> {
    fn len(&self, path: &Path) -> Result<Option<u32>, Halt> {
        Ok(self.get(path).map(|value| value.len() as u32))
    }

    fn read(&self, path: &Path) -> Result<Option<Vec<u8>>, Halt> {
        Ok(self.get(path).cloned())
    }
}

/// Values that replace those of a state. `None` deletes.
pub type Writes = BTreeMap<Path, Option<Vec<u8>>>;

/// A state with writes over it.
#[derive(Clone)]
pub struct Overlay {
    pub base: Rc<dyn State>,
    pub writes: Rc<Writes>,
}

impl State for Overlay {
    fn len(&self, path: &Path) -> Result<Option<u32>, Halt> {
        match self.writes.get(path) {
            Some(value) => Ok(value.as_ref().map(|value| value.len() as u32)),
            None => self.base.len(path),
        }
    }

    fn read(&self, path: &Path) -> Result<Option<Vec<u8>>, Halt> {
        match self.writes.get(path) {
            Some(value) => Ok(value.clone()),
            None => self.base.read(path),
        }
    }
}

/// The whole state: every value, and the tree over them.
#[derive(Clone, Debug, Default)]
pub struct Store {
    values: BTreeMap<Path, Vec<u8>>,
    tree: Tree,
}

impl Store {
    pub fn tree(&self) -> &Tree {
        &self.tree
    }

    pub fn values(&self) -> &BTreeMap<Path, Vec<u8>> {
        &self.values
    }

    /// Applies the writes of an input and returns the root after them.
    pub fn apply(&mut self, writes: &[Write]) -> Result<Hash, Halt> {
        for (path, value) in writes {
            self.tree.write(path, value.as_deref())?;
            match value {
                Some(value) => self.values.insert(*path, value.clone()),
                None => self.values.remove(path),
            };
        }
        Ok(self.tree.root())
    }
}

impl State for Store {
    fn len(&self, path: &Path) -> Result<Option<u32>, Halt> {
        State::len(&self.values, path)
    }

    fn read(&self, path: &Path) -> Result<Option<Vec<u8>>, Halt> {
        self.values.read(path)
    }
}

/// What a witness says of a value. The numbers are the forms of a bundle.
#[derive(Clone, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Held {
    /// There is none.
    Absent = 0,
    /// All of it: an input read it.
    Value(Vec<u8>) = 1,
    /// Its length and its hash: an input asked for its length, or wrote over it.
    Digest { len: u32, hash: Hash } = 2,
}

/// One key of the state before an input, with its proof.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Witness {
    pub path: Path,
    pub held: Held,
    pub proof: Vec<u8>,
}

impl Witness {
    /// The leaf the proof has to show.
    pub fn leaf(&self) -> Option<Leaf> {
        match &self.held {
            Held::Absent => None,
            Held::Value(value) => Some(Leaf::new(self.path, value)),
            Held::Digest { len, hash } => Some(Leaf {
                path: self.path,
                len: *len,
                value_hash: *hash,
            }),
        }
    }
}

/// The part of a state its witnesses show. What they do not show halts.
pub(crate) struct Witnessed(pub(crate) BTreeMap<Path, Held>);

impl Witnessed {
    fn held(&self, path: &Path) -> Result<&Held, Halt> {
        self.0.get(path).ok_or(Halt("no witness shows a key"))
    }
}

impl State for Witnessed {
    fn len(&self, path: &Path) -> Result<Option<u32>, Halt> {
        Ok(match self.held(path)? {
            Held::Absent => None,
            Held::Value(value) => Some(value.len() as u32),
            Held::Digest { len, .. } => Some(*len),
        })
    }

    fn read(&self, path: &Path) -> Result<Option<Vec<u8>>, Halt> {
        match self.held(path)? {
            Held::Absent => Ok(None),
            Held::Value(value) => Ok(Some(value.clone())),
            Held::Digest { .. } => Err(Halt("a witness has only the hash of a value read")),
        }
    }
}

/// A state that notes each path an input looks at. The witness of a batch proves
/// exactly these and the written ones.
#[derive(Clone)]
pub struct Observed {
    state: Rc<dyn State>,
    /// Whether the value itself was read, or its length only.
    seen: BTreeMap<Path, bool>,
}

impl Observed {
    pub fn new(state: Rc<dyn State>) -> Self {
        Self {
            state,
            seen: BTreeMap::new(),
        }
    }

    /// Every path looked at, with whether its value was read.
    pub fn seen(&self) -> &BTreeMap<Path, bool> {
        &self.seen
    }

    pub(crate) fn len(&mut self, path: &Path) -> Result<Option<u32>, Halt> {
        self.seen.entry(*path).or_insert(false);
        self.state.len(path)
    }

    pub(crate) fn read(&mut self, path: &Path) -> Result<Option<Vec<u8>>, Halt> {
        self.seen.insert(*path, true);
        self.state.read(path)
    }
}
