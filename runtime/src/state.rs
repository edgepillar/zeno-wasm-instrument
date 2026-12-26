//! The state an input sees, and what it saw. Follows `internal/state/accessor.go`.

use std::{collections::BTreeMap, rc::Rc};

use crate::{Halt, codec::Path};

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
