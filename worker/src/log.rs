//! The anchor on disk: a file that only grows, one entry for every move of the
//! anchor, with what the state gained and lost by it and the modules deployed until
//! then. The whole state is in memory as well.
//!
//! ```text
//! file  := "zeno-stf state 1" ‖ domain:u32 ‖ SHA3-256(network) ‖ entry*
//! entry := length:u64 ‖ body ‖ SHA3-256(the 32 bytes before the entry ‖ body)
//! body  := root ‖ count:u32 ‖ (path ‖ length:u32 ‖ value)* ‖ count:u32 ‖ (length:u32 ‖ module)*
//! ```
//!
//! An entry is synced before anybody hears of it, so a crash can only spoil the last
//! one, and nothing was built on that. What a crash can leave there is dropped: an
//! entry that is not all there, one whose sum is wrong, or zeros. A wrong sum with
//! more behind it is no crash, and such a log does not open. Damage to a length can
//! look like a crash. The anchor is then an earlier one than the domain worker knows,
//! and it halts; the file is as it was until the next entry is written.
//!
//! A log that is written anew has the state in several entries, so that nobody needs
//! room for all of it twice. All but the last have the root `PART`.

use std::{
    fs::{self, File, OpenOptions},
    io::{self, BufReader, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};

use zeno_wasm_runtime::{Hash, Malformed, Reader, Store, Writes, sha3};

const NAME: &str = "state.log";
const NEW_NAME: &str = "state.new";
const MAGIC: &[u8; 16] = b"zeno-stf state 1";
const HEAD: usize = 16 + 4 + 32;
/// The length of a value that is gone.
const GONE: u32 = u32::MAX;
/// A log is written anew when it is longer than this and most of it is history.
const COMPACT_ABOVE: u64 = 64 << 20;
/// Whoever waits for a log to be read or written anew hears of it after this much.
const STEP: usize = 8 << 20;
/// What a write takes at least: the tree does work for each, however short it is.
const LEAST: usize = 512;
/// The root of an entry that has only a part of a state.
const PART: Hash = [0xFF; 32];
/// The shortest body: a root and two counts.
const SHORTEST: u64 = 32 + 4 + 4;

pub struct Log {
    directory: PathBuf,
    file: File,
    head: [u8; HEAD],
    /// The last 32 bytes of the file.
    last: Hash,
    length: u64,
    /// Whether something behind `length` was dropped and is still there.
    loose: bool,
    /// The length of the file when it was last written anew.
    compacted: u64,
    pub compact_above: u64,
}

/// What a log holds.
#[derive(Default)]
pub struct Contents {
    pub state: Store,
    pub modules: Vec<Vec<u8>>,
    /// How many bytes at the end of the file were dropped.
    pub dropped: u64,
}

fn damaged(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what)
}

impl Log {
    /// Opens the log of a domain, or starts one. Nobody else may have it open.
    /// Calls `progress` after every `STEP` of the state it loads.
    pub fn open(
        directory: &Path,
        domain: u32,
        network: &str,
        mut progress: impl FnMut(),
    ) -> io::Result<(Self, Contents)> {
        fs::create_dir_all(directory)?;
        let mut head = [0; HEAD];
        head[..16].copy_from_slice(MAGIC);
        head[16..20].copy_from_slice(&domain.to_be_bytes());
        head[20..].copy_from_slice(&sha3(&[network.as_bytes()]));

        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        let mut file = options.open(directory.join(NAME))?;
        lock(&file)?;
        let size = file.metadata()?.len();
        let mut found = Vec::new();
        (&file).take(HEAD as u64).read_to_end(&mut found)?;
        if found.len() < HEAD && head.starts_with(&found) {
            // It was never whole, so nothing was ever in it.
            file.set_len(0)?;
            file.rewind()?;
            file.write_all(&head)?;
            sync(&file, directory)?;
        } else if found != head {
            return Err(damaged("the log is of another domain, network or version"));
        }

        let mut contents = Contents::default();
        let mut last: Hash = head[HEAD - 32..].try_into().expect("32 bytes");
        let mut length = HEAD as u64;
        let mut whole = true;
        let mut from = BufReader::new(&file);
        while let Some((body, sum)) = entry(&mut from, size.saturating_sub(length))? {
            let end = length + 8 + body.len() as u64 + 32;
            if sha3(&[&last, &body]) != sum {
                if end < size {
                    return Err(damaged("an entry of the log is damaged"));
                }
                break;
            }
            whole = (contents.read(&body, &mut progress))
                .map_err(|Malformed| damaged("an entry of the log is malformed"))?;
            (last, length) = (sum, end);
        }
        drop(from);
        if !whole {
            return Err(damaged("the log ends inside a state"));
        }
        contents.dropped = size.saturating_sub(length);
        file.seek(SeekFrom::Start(length))?;
        let log = Self {
            directory: directory.to_owned(),
            file,
            head,
            last,
            length,
            loose: contents.dropped > 0,
            compacted: 0,
            compact_above: COMPACT_ABOVE,
        };
        Ok((log, contents))
    }

    /// Makes an entry durable. After an error the log is of no use any more.
    pub fn append(&mut self, root: &Hash, writes: &Writes, modules: &[Vec<u8>]) -> io::Result<()> {
        let writes = writes.iter().map(|(path, value)| (path, value.as_deref()));
        let entry = encode(&self.last, root, writes, modules);
        if self.loose {
            self.file.set_len(self.length)?;
            self.loose = false;
        }
        self.file.write_all(&entry)?;
        self.file.sync_data()?;
        self.length += entry.len() as u64;
        self.last = *entry.last_chunk().expect("an entry has a sum");
        Ok(())
    }

    /// Whether a new file would be a lot shorter.
    pub fn is_long(&self) -> bool {
        self.length > self.compact_above.max(4 * self.compacted)
    }

    /// Writes the whole state into a new file and puts it in the place of this one.
    /// Calls `progress` after every `STEP` it wrote.
    pub fn compact<'a>(
        &mut self,
        state: &Store,
        modules: impl Iterator<Item = &'a Vec<u8>>,
        mut progress: impl FnMut(),
    ) -> io::Result<()> {
        let path = self.directory.join(NEW_NAME);
        let mut file = File::create(&path)?;
        lock(&file)?;
        file.write_all(&self.head)?;
        let mut last: Hash = self.head[HEAD - 32..].try_into().expect("32 bytes");
        let mut length = HEAD as u64;
        let mut write = |root: &Hash, part: &mut Vec<(&Hash, Option<&[u8]>)>, modules: &[_]| {
            let entry = encode(&last, root, part.drain(..), modules);
            last = *entry.last_chunk().expect("an entry has a sum");
            length += entry.len() as u64;
            file.write_all(&entry)
        };
        let (mut part, mut size) = (Vec::new(), 0);
        for (path, value) in state.values() {
            part.push((path, Some(&value[..])));
            size += LEAST.max(value.len());
            if size >= STEP {
                write(&PART, &mut part, &[])?;
                size = 0;
                progress();
            }
        }
        for module in modules {
            write(&PART, &mut Vec::new(), std::slice::from_ref(module))?;
        }
        write(&state.tree().root(), &mut part, &[])?;
        progress();
        file.sync_all()?;
        fs::rename(&path, self.directory.join(NAME))?;
        sync(&file, &self.directory)?;
        self.file = file;
        self.last = last;
        self.length = length;
        self.loose = false;
        self.compacted = self.length;
        Ok(())
    }
}

/// Makes a new file durable, and its name.
fn sync(file: &File, directory: &Path) -> io::Result<()> {
    file.sync_all()?;
    File::open(directory)?.sync_all()
}

fn encode<'a>(
    last: &Hash,
    root: &Hash,
    writes: impl ExactSizeIterator<Item = (&'a Hash, Option<&'a [u8]>)>,
    modules: &[Vec<u8>],
) -> Vec<u8> {
    let mut out = vec![0; 8];
    out.extend(root);
    out.extend((writes.len() as u32).to_be_bytes());
    for (path, value) in writes {
        out.extend(path);
        out.extend(value.map_or(GONE, |value| value.len() as u32).to_be_bytes());
        out.extend(value.unwrap_or_default());
    }
    out.extend((modules.len() as u32).to_be_bytes());
    for module in modules {
        out.extend((module.len() as u32).to_be_bytes());
        out.extend(module);
    }
    let length = (out.len() - 8) as u64;
    out[..8].copy_from_slice(&length.to_be_bytes());
    let sum = sha3(&[last, &out[8..]]);
    out.extend(sum);
    out
}

/// Holds the file for this process until it is closed.
fn lock(file: &File) -> io::Result<()> {
    let held = |_| {
        io::Error::new(
            io::ErrorKind::WouldBlock,
            "another process has the log open",
        )
    };
    file.try_lock().map_err(held)
}

/// The next entry of a file that has `rest` more bytes: its body and its sum. `None`
/// when it is not all there.
fn entry(from: &mut impl Read, rest: u64) -> io::Result<Option<(Vec<u8>, Hash)>> {
    if rest < 8 {
        return Ok(None);
    }
    let mut length = [0; 8];
    from.read_exact(&mut length)?;
    let length = u64::from_be_bytes(length);
    if length == 0 || length > (rest - 8).saturating_sub(32) {
        return Ok(None);
    }
    if length < SHORTEST {
        return Err(damaged("an entry of the log has no length it may have"));
    }
    let length = usize::try_from(length).map_err(|_| damaged("an entry is too long"))?;
    let mut body = vec![0; length];
    from.read_exact(&mut body)?;
    let mut sum = [0; 32];
    from.read_exact(&mut sum)?;
    Ok(Some((body, sum)))
}

impl Contents {
    /// Takes an entry in. Returns whether the state is whole with it.
    fn read(&mut self, body: &[u8], progress: &mut impl FnMut()) -> Result<bool, Malformed> {
        let mut reader = Reader(body);
        let root: Hash = reader.array()?;
        let (mut writes, mut size) = (Vec::new(), 0);
        for _ in 0..reader.u32()? {
            let path = reader.array()?;
            let value = match reader.u32()? {
                GONE => None,
                len => Some(reader.take(len as usize)?.to_vec()),
            };
            size += LEAST.max(value.as_ref().map_or(0, Vec::len));
            writes.push((path, value));
            if size >= STEP {
                self.state.apply(&writes).map_err(|_| Malformed)?;
                (writes, size) = (Vec::new(), 0);
                progress();
            }
        }
        for _ in 0..reader.u32()? {
            self.modules.push(reader.bytes(u32::MAX)?.to_vec());
        }
        reader.end()?;
        let reached = self.state.apply(&writes).map_err(|_| Malformed)?;
        if root == PART {
            return Ok(false);
        }
        if reached == root {
            Ok(true)
        } else {
            Err(Malformed)
        }
    }
}
