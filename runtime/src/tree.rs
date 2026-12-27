//! The `smt-v2` state tree and its proofs. Follows `common/trie` of go-zenon.
//!
//! The tree holds hashes only: a leaf is a path with the length and the hash of
//! its value. A node that has the whole state builds it write by write. A node
//! that has only proofs opens the part of the tree they show, and everything
//! else is a hash in it. Both write and prove with the same code.

use alloc::{rc::Rc, vec, vec::Vec};

use crate::{
    Halt,
    codec::{Hash, Malformed, Path},
    commit::sha3,
};

/// The root of a tree without a leaf. No other hash in a tree is zero.
pub const EMPTY: Hash = [0; 32];

const HEADER: usize = 1 + 32;
/// The path, the length and the hash of the leaf an absence proof ends at.
const OTHER_LEAF: usize = 32 + 4 + 32;

/// A leaf as the tree knows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Leaf {
    pub path: Path,
    pub len: u32,
    pub value_hash: Hash,
}

impl Leaf {
    pub fn new(path: Path, value: &[u8]) -> Self {
        Self {
            path,
            len: value.len() as u32,
            value_hash: sha3(&[value]),
        }
    }

    fn hash(&self) -> Hash {
        sha3(&[&[0], &self.path, &self.len.to_be_bytes(), &self.value_hash])
    }
}

fn node_hash(level: u8, left: &Hash, right: &Hash) -> Hash {
    sha3(&[&[1, level], left, right])
}

/// Bit 0 is the highest one of the first byte. A 1 leads to the right.
fn bit(path: &Path, at: u8) -> bool {
    path[usize::from(at / 8)] << (at % 8) & 0x80 != 0
}

/// The first bit two paths differ in. `None` for the same path.
fn first_difference(a: &Path, b: &Path) -> Option<u8> {
    let byte = (0..32).find(|at| a[*at] != b[*at])?;
    Some((8 * byte) as u8 + (a[byte] ^ b[byte]).leading_zeros() as u8)
}

#[derive(Debug)]
struct Node {
    hash: Hash,
    /// The path of a leaf below the node. Below a closed node no leaf is known,
    /// and the bits after `level` mean nothing.
    path: Path,
    kind: Kind,
}

#[derive(Debug)]
enum Kind {
    Leaf(Leaf),
    /// The paths below agree in every bit before `level` and part there.
    Branch {
        level: u8,
        left: Rc<Node>,
        right: Rc<Node>,
    },
    /// What no proof opened. The paths below agree up to the bit `level`, that
    /// one included. `None` is a tree nothing is known of but its root.
    Closed {
        level: Option<u8>,
    },
}

impl Node {
    fn leaf(leaf: Leaf) -> Rc<Self> {
        Rc::new(Self {
            hash: leaf.hash(),
            path: leaf.path,
            kind: Kind::Leaf(leaf),
        })
    }

    fn branch(level: u8, left: Rc<Self>, right: Rc<Self>) -> Rc<Self> {
        Rc::new(Self {
            hash: node_hash(level, &left.hash, &right.hash),
            path: left.path,
            kind: Kind::Branch { level, left, right },
        })
    }

    /// The node above two others, `a` being on the side of its own path.
    fn above(level: u8, a: Rc<Self>, b: Rc<Self>) -> Rc<Self> {
        if bit(&a.path, level) {
            Self::branch(level, b, a)
        } else {
            Self::branch(level, a, b)
        }
    }

    /// The bit in which `path` leaves the node, when it does not lead into it.
    fn parting(&self, path: &Path) -> Option<u8> {
        first_difference(&self.path, path).filter(|part| match self.kind {
            Kind::Leaf(_) => true,
            Kind::Branch { level, .. } => *part < level,
            Kind::Closed { level } => level.is_some_and(|level| *part <= level),
        })
    }
}

const CLOSED: Halt = Halt("no proof opened this part of the state");

fn insert(node: &Rc<Node>, new: Leaf) -> Result<Rc<Node>, Halt> {
    if let Some(level) = node.parting(&new.path) {
        return Ok(Node::above(level, Node::leaf(new), node.clone()));
    }
    match &node.kind {
        Kind::Leaf(_) => Ok(Node::leaf(new)),
        Kind::Branch { level, left, right } => Ok(if bit(&new.path, *level) {
            Node::branch(*level, left.clone(), insert(right, new)?)
        } else {
            Node::branch(*level, insert(left, new)?, right.clone())
        }),
        Kind::Closed { .. } => Err(CLOSED),
    }
}

/// `None` when nothing is left. A path the tree does not have changes nothing.
fn remove(node: &Rc<Node>, path: &Path) -> Result<Option<Rc<Node>>, Halt> {
    if node.parting(path).is_some() {
        return Ok(Some(node.clone()));
    }
    match &node.kind {
        Kind::Leaf(_) => Ok(None),
        Kind::Branch { level, left, right } => {
            let (on, off) = if bit(path, *level) {
                (right, left)
            } else {
                (left, right)
            };
            Ok(Some(match remove(on, path)? {
                // The sibling takes the place of the node, whatever it is.
                None => off.clone(),
                Some(same) if Rc::ptr_eq(&same, on) => node.clone(),
                Some(changed) => Node::above(*level, changed, off.clone()),
            }))
        }
        Kind::Closed { .. } => Err(CLOSED),
    }
}

/// A tree, or the part of it that is known. A clone is a snapshot: a write to
/// one never shows in the other.
#[derive(Clone, Debug, Default)]
pub struct Tree(Option<Rc<Node>>);

/// What a proof is said to show: the leaf at `path`, or that there is none.
#[derive(Clone, Copy, Debug)]
pub struct Claim<'a> {
    pub path: Path,
    pub leaf: Option<Leaf>,
    pub proof: &'a [u8],
}

/// Why a claim does not hold.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// The bytes are not a proof.
    Malformed,
    /// They are a proof of something else.
    Unproven,
}

impl From<Malformed> for Refused {
    fn from(Malformed: Malformed) -> Self {
        Self::Malformed
    }
}

impl Tree {
    pub fn root(&self) -> Hash {
        self.0.as_ref().map_or(EMPTY, |node| node.hash)
    }

    /// Writes a value, or deletes it with `None`.
    pub fn write(&mut self, path: &Path, value: Option<&[u8]>) -> Result<(), Halt> {
        self.0 = match (&self.0, value) {
            (None, None) => None,
            (None, Some(value)) => Some(Node::leaf(Leaf::new(*path, value))),
            (Some(node), None) => remove(node, path)?,
            (Some(node), Some(value)) => Some(insert(node, Leaf::new(*path, value))?),
        };
        Ok(())
    }

    /// The leaf at `path`, or `None`, with the proof of it. An opened tree has the
    /// proofs of the keys it was opened with. Once it loses a leaf, the walk to
    /// that key can end in a part no proof opened.
    pub fn prove(&self, path: &Path) -> Result<(Option<Leaf>, Vec<u8>), Halt> {
        let mut walk = Proof::default();
        let mut next = self.0.as_ref();
        while let Some(node) = next {
            next = match &node.kind {
                Kind::Leaf(leaf) => {
                    walk.end = if leaf.path == *path {
                        End::Present
                    } else {
                        End::Other(*leaf)
                    };
                    return Ok(((leaf.path == *path).then_some(*leaf), walk.encode()));
                }
                Kind::Branch { level, left, right } => {
                    let (on, off) = if bit(path, *level) {
                        (right, left)
                    } else {
                        (left, right)
                    };
                    walk.steps.push((*level, off.hash));
                    Some(on)
                }
                Kind::Closed { .. } => return Err(CLOSED),
            };
        }
        Ok((None, walk.encode()))
    }

    /// Checks every claim against `root` and returns the part of the tree the
    /// proofs show. A node several proofs pass is hashed once.
    pub fn open(root: &Hash, claims: &[Claim<'_>]) -> Result<Self, Refused> {
        let mut walks = Vec::with_capacity(claims.len());
        for claim in claims {
            let proof = Proof::decode(claim.proof)?;
            // An absence proof is the walk to the leaf that is there instead. The
            // key has to take the same turns, or it proves nothing about the key.
            let leaf = match (proof.end, claim.leaf) {
                (End::Nothing, None) if *root == EMPTY => continue,
                (End::Present, Some(leaf)) if leaf.path == claim.path => leaf,
                (End::Other(leaf), None)
                    if leaf.path != claim.path
                        && (proof.steps.iter()).all(|(level, _)| {
                            bit(&leaf.path, *level) == bit(&claim.path, *level)
                        }) =>
                {
                    leaf
                }
                _ => return Err(Refused::Unproven),
            };
            walks.push((leaf, proof.steps));
        }
        walks.sort_by_key(|(leaf, _)| leaf.path);
        let tree = if walks.is_empty() {
            Self((*root != EMPTY).then(|| closed(*root, EMPTY, None)))
        } else {
            Self(Some(join(&walks, 0)?))
        };
        if tree.root() == *root {
            Ok(tree)
        } else {
            Err(Refused::Unproven)
        }
    }
}

fn closed(hash: Hash, path: Path, level: Option<u8>) -> Rc<Node> {
    Rc::new(Node {
        hash,
        path,
        kind: Kind::Closed { level },
    })
}

/// A walk from the root: the leaf it ends at, and at each level it passes the
/// hash it leaves aside.
type Walk = (Leaf, Vec<(u8, Hash)>);

/// The subtree a group of walks is in after `depth` steps. They are sorted by
/// the path of their leaf.
fn join(walks: &[Walk], depth: usize) -> Result<Rc<Node>, Refused> {
    let ensure = |holds: bool| holds.then_some(()).ok_or(Refused::Unproven);
    let (leaf, steps) = &walks[0];
    let Some((level, _)) = steps.get(depth) else {
        ensure(walks.iter().all(|walk| *walk == walks[0]))?;
        return Ok(Node::leaf(*leaf));
    };
    ensure((walks.iter()).all(|(_, steps)| steps.get(depth).is_some_and(|step| step.0 == *level)))?;

    // Walks that part before `level` belong to no tree. They give another root.
    let ones = walks.partition_point(|(leaf, _)| !bit(&leaf.path, *level));
    let (zeros, ones) = walks.split_at(ones);
    // Each side is what its walks show, or else the hash the other walks leave
    // aside.
    let side = |on: &[Walk]| {
        if !on.is_empty() {
            return join(on, depth + 1);
        }
        let mut path = leaf.path;
        path[usize::from(level / 8)] ^= 0x80 >> (level % 8);
        Ok(closed(steps[depth].1, path, Some(*level)))
    };
    let (left, right) = (side(zeros)?, side(ones)?);
    // That hash has to be the right one in every walk, needed or not: a key has
    // one proof.
    let aside = |walks: &[Walk], hash| walks.iter().all(|(_, steps)| steps[depth].1 == hash);
    ensure(aside(zeros, right.hash) && aside(ones, left.hash))?;
    Ok(Node::branch(*level, left, right))
}

/// Where a walk ends.
#[derive(Clone, Copy, Debug, Default)]
enum End {
    /// In a tree without a leaf.
    #[default]
    Nothing,
    /// At the leaf of the key.
    Present,
    /// At another one: the key is absent.
    Other(Leaf),
}

/// A proof without its key: the levels of a walk from the root down, each with
/// the sibling the walk leaves aside.
#[derive(Clone, Debug, Default)]
struct Proof {
    steps: Vec<(u8, Hash)>,
    end: End,
}

impl Proof {
    fn encode(&self) -> Vec<u8> {
        let mut out = vec![0; HEADER];
        for (level, _) in &self.steps {
            out[1 + usize::from(level / 8)] |= 0x80 >> (level % 8);
        }
        for (_, sibling) in self.steps.iter().rev() {
            out.extend(sibling);
        }
        match &self.end {
            End::Nothing => {}
            End::Present => out[0] = 1,
            End::Other(leaf) => {
                out[0] = 2;
                out.extend(leaf.path);
                out.extend(leaf.len.to_be_bytes());
                out.extend(leaf.value_hash);
            }
        }
        out
    }

    fn decode(bytes: &[u8]) -> Result<Self, Malformed> {
        let (header, rest) = bytes.split_at_checked(HEADER).ok_or(Malformed)?;
        let map: Path = header[1..].try_into().expect("32 bytes");
        let levels: Vec<u8> = (0..=u8::MAX).filter(|level| bit(&map, *level)).collect();
        let (siblings, tail) = rest.split_at_checked(32 * levels.len()).ok_or(Malformed)?;
        let end = match (header[0], tail.len()) {
            (0, 0) if levels.is_empty() => End::Nothing,
            (1, 0) => End::Present,
            (2, OTHER_LEAF) => End::Other(Leaf {
                path: tail[..32].try_into().expect("32 bytes"),
                len: u32::from_be_bytes(tail[32..36].try_into().expect("4 bytes")),
                value_hash: tail[36..].try_into().expect("32 bytes"),
            }),
            _ => return Err(Malformed),
        };
        let siblings = siblings.as_chunks::<32>().0;
        if siblings.contains(&EMPTY) {
            return Err(Malformed);
        }
        // The sibling of the deepest level comes first.
        let steps = levels.into_iter().zip(siblings.iter().rev().copied());
        Ok(Self {
            steps: steps.collect(),
            end,
        })
    }
}
