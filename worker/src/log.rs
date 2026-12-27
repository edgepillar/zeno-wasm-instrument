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
//! one, and nothing was built on that. The log holds as far as its sums do. What
//! stands behind is dropped, whether a crash or damage left it: the anchor is then an
//! earlier one, which is safe, since the domain worker catches up from L1.

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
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

pub struct Log {
    directory: PathBuf,
    file: File,
    head: [u8; HEAD],
    /// The last 32 bytes of the file.
    last: Hash,
    length: u64,
    /// The length of the file when it had nothing but one entry.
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
        file.try_lock()
            .map_err(|_| damaged("another process has the log open"))?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        if bytes.len() < HEAD && head.starts_with(&bytes) {
            // It was never whole, so nothing was ever in it.
            file.set_len(0)?;
            file.rewind()?;
            file.write_all(&head)?;
            sync(&file, directory)?;
            bytes = head.to_vec();
        } else if !bytes.starts_with(&head) {
            return Err(damaged("the log is of another domain, network or version"));
        }

        let mut contents = Contents::default();
        let mut last: Hash = head[HEAD - 32..].try_into().expect("32 bytes");
        let mut rest = &bytes[HEAD..];
        while let Some((body, sum, behind)) = entry(rest) {
            if sha3(&[&last, body]) != sum {
                break;
            }
            (contents.read(body, &mut progress))
                .map_err(|Malformed| damaged("an entry of the log is malformed"))?;
            (last, rest) = (sum, behind);
        }
        let length = (bytes.len() - rest.len()) as u64;
        contents.dropped = rest.len() as u64;
        if contents.dropped > 0 {
            file.set_len(length)?;
            file.sync_all()?;
        }
        file.seek(SeekFrom::Start(length))?;
        let log = Self {
            directory: directory.to_owned(),
            file,
            head,
            last,
            length,
            compacted: 0,
            compact_above: COMPACT_ABOVE,
        };
        Ok((log, contents))
    }

    /// Makes an entry durable. After an error the log is of no use any more.
    pub fn append(&mut self, root: &Hash, writes: &Writes, modules: &[Vec<u8>]) -> io::Result<()> {
        let writes = writes.iter().map(|(path, value)| (path, value.as_deref()));
        let entry = encode(&self.last, root, writes, modules);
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
        let first: Hash = self.head[HEAD - 32..].try_into().expect("32 bytes");
        let values = state.values().iter();
        let writes = values.map(|(path, value)| (path, Some(&value[..])));
        let modules: Vec<Vec<u8>> = modules.cloned().collect();
        let entry = encode(&first, &state.tree().root(), writes, &modules);

        let path = self.directory.join(NEW_NAME);
        let mut file = File::create(&path)?;
        file.try_lock()
            .map_err(|_| damaged("another process has the log open"))?;
        file.write_all(&self.head)?;
        for part in entry.chunks(STEP) {
            file.write_all(part)?;
            progress();
        }
        file.sync_all()?;
        fs::rename(&path, self.directory.join(NAME))?;
        sync(&file, &self.directory)?;
        self.file = file;
        self.last = *entry.last_chunk().expect("an entry has a sum");
        self.length = (HEAD + entry.len()) as u64;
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

/// The next entry: its body, its sum and what stands behind it. `None` when it is
/// not all there.
fn entry(bytes: &[u8]) -> Option<(&[u8], Hash, &[u8])> {
    let (length, rest) = bytes.split_first_chunk()?;
    let length = usize::try_from(u64::from_be_bytes(*length)).ok()?;
    let (body, rest) = rest.split_at_checked(length)?;
    let (sum, rest) = rest.split_first_chunk()?;
    Some((body, *sum, rest))
}

impl Contents {
    fn read(&mut self, body: &[u8], progress: &mut impl FnMut()) -> Result<(), Malformed> {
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
        if self.state.apply(&writes) == Ok(root) {
            Ok(())
        } else {
            Err(Malformed)
        }
    }
}
