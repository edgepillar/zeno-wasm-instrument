//! The anchor on disk: a file that only grows, one entry for every move of the
//! anchor, with what the state gained and lost by it and the modules deployed until
//! then. The whole state is in memory as well.
//!
//! ```text
//! file  := "zeno-stf state 2" ‖ domain:u32 ‖ SHA3-256(network) ‖ entry*
//! entry := length:u64 ‖ check ‖ body ‖ sum
//! check := the first 8 bytes of SHA3-256(the sum before ‖ length)
//! sum   := SHA3-256(the sum before ‖ body)
//! body  := root ‖ count:u32 ‖ (path ‖ length:u32 ‖ value)* ‖ count:u32 ‖ (length:u32 ‖ module)*
//! ```
//!
//! The sum before the first entry is the last field of the head.
//!
//! An entry is synced before anybody hears of it and before the next one is written.
//! So a crash or a power loss can only spoil the last one, and nothing was built on
//! that. What it leaves is dropped, whichever of its pages are there: the length does
//! not fit its check, the file ends before the entry does, or the sum is wrong and the
//! file ends with the entry. A wrong sum with more behind it is damage, and such a log
//! does not open.
//!
//! A process that ends between the write of an entry and its sync leaves a whole one
//! that is not durable, and so does a sync that fails. So a log that is opened gets its
//! last entry written again and is synced, with its name, before anybody hears of that
//! entry. The sync alone would not do: Linux reports a failed one once and may then take
//! the pages for clean. Without this, a power loss could take away several entries at
//! once, or leave a gap before the last.
//!
//! A damaged length looks like the trace of a crash. The anchor is then an earlier one
//! than the domain worker knows, which halts, unless it is the one just before: from
//! there it can go on. The file is as it was until the next entry is written.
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
const MAGIC: &[u8; 16] = b"zeno-stf state 2";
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
/// What stands before a body: its length and the check of it.
const FRONT: usize = 8 + 8;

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
        let mut differs = found.iter().zip(&head).skip_while(|(a, b)| a == b);
        if found != head && size <= HEAD as u64 && differs.all(|(a, _)| *a == 0) {
            // A crash can leave a part of the head, and zeros in the place of the rest.
            // It was never whole then, and nothing was ever in the log.
            file.set_len(0)?;
            file.rewind()?;
            file.write_all(&head)?;
        } else if found != head {
            return Err(damaged("the log is of another domain, network or version"));
        }

        let mut contents = Contents::default();
        let mut last: Hash = head[HEAD - 32..].try_into().expect("32 bytes");
        let mut length = HEAD as u64;
        // The last entry as it was checked, or the head when there is none.
        let mut again = head.to_vec();
        let mut whole = true;
        let mut from = BufReader::new(&file);
        while let Some((body, sum)) = entry(&mut from, &last, size.saturating_sub(length))? {
            let end = length + (FRONT + body.len() + 32) as u64;
            if sha3(&[&last, &body]) != sum {
                if end < size {
                    return Err(damaged("an entry of the log is damaged"));
                }
                break;
            }
            whole = (contents.read(&body, &mut progress))
                .map_err(|Malformed| damaged("an entry of the log is malformed"))?;
            let front = (body.len() as u64).to_be_bytes();
            again.clear();
            again.extend(front);
            again.extend(check(&last, &front));
            again.extend(body);
            again.extend(sum);
            (last, length) = (sum, end);
        }
        drop(from);
        if !whole {
            return Err(damaged("the log ends inside a state"));
        }
        // An earlier process may have ended before it synced what is here. It is not
        // read again: after a failed sync the pages can leave the memory at any time.
        file.seek(SeekFrom::Start(length - again.len() as u64))?;
        file.write_all(&again)?;
        sync(&file, directory)?;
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
            // The length has to be durable before there is something new behind it.
            self.file.set_len(self.length)?;
            self.file.sync_all()?;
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

/// Makes a file durable, and its name.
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
    let mut out = vec![0; FRONT];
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
    let length = ((out.len() - FRONT) as u64).to_be_bytes();
    out[..8].copy_from_slice(&length);
    out[8..FRONT].copy_from_slice(&check(last, &length));
    let sum = sha3(&[last, &out[FRONT..]]);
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

/// What stands behind the length of an entry whose sum before is `last`.
fn check(last: &Hash, length: &[u8; 8]) -> [u8; 8] {
    *sha3(&[last, length]).first_chunk().expect("32 bytes")
}

/// The next entry of a file that has `rest` more bytes: its body and its sum. `None`
/// when it is not all there.
fn entry(from: &mut impl Read, last: &Hash, rest: u64) -> io::Result<Option<(Vec<u8>, Hash)>> {
    let Some(rest) = rest.checked_sub(FRONT as u64) else {
        return Ok(None);
    };
    let (mut length, mut found) = ([0; 8], [0; 8]);
    from.read_exact(&mut length)?;
    from.read_exact(&mut found)?;
    if found != check(last, &length) {
        return Ok(None);
    }
    let length = u64::from_be_bytes(length);
    if length > rest.saturating_sub(32) {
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
