//! What a crash and what damage leave of the log.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

use zeno_wasm_runtime::{EMPTY, Hash, Store, Writes, sha3};
use zeno_wasm_worker::log::{Contents, Log};

/// A directory that goes with the test.
struct Directory(PathBuf);

impl Directory {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("zeno-log-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        Self(path)
    }

    fn file(&self) -> PathBuf {
        self.0.join("state.log")
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn open(directory: &Path) -> Result<(Log, Contents), String> {
    Log::open(directory, 7, "testnet", || {}).map_err(|error| error.to_string())
}

fn path(n: u8) -> Hash {
    sha3(&[&[n]])
}

/// Four moves of the anchor: writes, a deletion, an empty value and a module.
fn moves() -> Vec<(Writes, Vec<Vec<u8>>)> {
    let value = |n: u8| Some(vec![n; usize::from(n)]);
    vec![
        (
            BTreeMap::from([(path(1), value(9)), (path(2), Some(Vec::new()))]),
            vec![vec![1, 2, 3]],
        ),
        (
            BTreeMap::from([(path(1), None), (path(3), value(40))]),
            Vec::new(),
        ),
        (
            BTreeMap::from([(path(4), value(1))]),
            vec![vec![4], vec![5]],
        ),
        (BTreeMap::from([(path(2), None)]), Vec::new()),
    ]
}

/// Writes them and returns the length of the file, the root and the number of
/// modules after each, the start included.
fn write(directory: &Path) -> Vec<(u64, Hash, usize)> {
    let (mut log, contents) = open(directory).expect("a new log");
    let mut state = contents.state;
    assert!(state.values().is_empty() && contents.modules.is_empty());
    let length = || fs::metadata(directory.join("state.log")).unwrap().len();
    let mut after = vec![(length(), state.tree().root(), 0)];
    for (writes, modules) in moves() {
        let list: Vec<_> = writes.clone().into_iter().collect();
        let root = state.apply(&list).unwrap();
        log.append(&root, &writes, &modules).unwrap();
        let before = after.last().unwrap().2;
        after.push((length(), root, before + modules.len()));
    }
    after
}

#[test]
fn a_log_cut_anywhere_ends_at_its_last_whole_entry() {
    let directory = Directory::new("cut");
    let after = write(&directory.0);
    let whole = fs::read(directory.file()).unwrap();
    assert_eq!(whole.len() as u64, after.last().unwrap().0);
    for length in 0..=whole.len() {
        fs::write(directory.file(), &whole[..length]).unwrap();
        let (mut log, contents) = open(&directory.0).expect("a crash is no damage");
        let entries = after.iter().rev().find(|(end, ..)| *end <= length as u64);
        // A file without its whole head has nothing in it.
        let (end, root, modules) = *entries.unwrap_or(&after[0]);
        assert_eq!(contents.state.tree().root(), root, "cut at {length}");
        assert_eq!(contents.modules.len(), modules);
        let rest = (length as u64).saturating_sub(end);
        assert_eq!(contents.dropped, rest);
        let now = fs::metadata(directory.file()).unwrap().len();
        assert_eq!(
            now,
            (length as u64).max(after[0].0),
            "nothing is cut off yet"
        );

        // It goes on from there. Every append waits for the disk.
        if length % 7 != 0 && end != length as u64 {
            continue;
        }
        let mut state: Store = contents.state;
        let writes = Writes::from([(path(9), Some(vec![9]))]);
        let next = state.apply(&[(path(9), Some(vec![9]))]).unwrap();
        log.append(&next, &writes, &[]).unwrap();
        drop(log);
        let (_, contents) = open(&directory.0).unwrap();
        assert_eq!(contents.state.tree().root(), next);
        assert_eq!(contents.dropped, 0);
    }
}

/// No changed byte goes unnoticed. In the last entry it can be the trace of a crash,
/// and so can one in what stands before the body of any. Every other one is damage.
/// Neither changes the file.
#[test]
fn a_log_holds_as_far_as_its_sums() {
    let directory = Directory::new("damage");
    let after = write(&directory.0);
    let whole = fs::read(directory.file()).unwrap();
    let head = after[0].0 as usize;
    for at in 0..whole.len() {
        let mut bytes = whole.clone();
        bytes[at] ^= 0x10;
        fs::write(directory.file(), &bytes).unwrap();
        if at < head {
            assert!(open(&directory.0).is_err(), "a changed byte at {at}");
            continue;
        }
        let entries = after.iter().rev().find(|(end, ..)| *end <= at as u64);
        let (end, root, modules) = *entries.unwrap();
        let in_front = at as u64 - end < 16;
        let in_last = end == after[after.len() - 2].0;
        match open(&directory.0) {
            Ok((_, contents)) => {
                assert!(in_last || in_front, "a changed byte at {at}");
                assert_eq!(contents.state.tree().root(), root, "a changed byte at {at}");
                assert_eq!(contents.modules.len(), modules);
                assert_eq!(contents.dropped, whole.len() as u64 - end);
            }
            Err(_) => assert!(!in_last && !in_front, "a changed byte at {at}"),
        }
        assert_eq!(fs::read(directory.file()).unwrap(), bytes);
    }

    // A file system can have the length of the last write and zeros in its place.
    for zeros in [1, 15, 16, 39, 40, 41, 80, 5000] {
        let bytes = [&whole[..], &vec![0; zeros]].concat();
        fs::write(directory.file(), &bytes).unwrap();
        let contents = open(&directory.0).expect("the zeros are dropped").1;
        assert_eq!(contents.state.tree().root(), after.last().unwrap().1);
        assert_eq!(contents.dropped, zeros as u64);
    }
}

#[test]
fn only_one_process_and_one_domain_open_a_log() {
    let directory = Directory::new("lock");
    write(&directory.0);
    let held = open(&directory.0).unwrap();
    assert!(open(&directory.0).is_err());
    drop(held);
    assert!(open(&directory.0).is_ok());
    assert!(Log::open(&directory.0, 8, "testnet", || {}).is_err());
    assert!(Log::open(&directory.0, 7, "othernet", || {}).is_err());
}

#[test]
fn a_long_log_becomes_one_entry() {
    // The state is longer than the second bound, and still not written every time.
    for above in [4000, 0] {
        let directory = Directory::new("compact");
        let (mut log, contents) = open(&directory.0).unwrap();
        let mut state = contents.state;
        log.compact_above = above;
        let modules = vec![vec![7; 100], vec![8; 50]];
        let (mut compacted, mut longest) = (0, 0);
        for n in 0..200u32 {
            let value = Some(sha3(&[&n.to_be_bytes()]).to_vec());
            let writes = Writes::from([(path((n % 10) as u8), value)]);
            let list: Vec<_> = writes.clone().into_iter().collect();
            let root = state.apply(&list).unwrap();
            let new = if n == 0 { &modules[..] } else { &[] };
            log.append(&root, &writes, new).unwrap();
            if log.is_long() {
                log.compact(&state, modules.iter(), || {}).unwrap();
                compacted += 1;
                assert!(!log.is_long());
            }
            longest = longest.max(fs::metadata(directory.file()).unwrap().len());
        }
        assert!((2..20).contains(&compacted), "{compacted} times");
        assert!(longest < 5000, "{longest} bytes");
        let root = state.tree().root();
        assert!(
            open(&directory.0).is_err(),
            "the new file is locked as well"
        );
        drop(log);
        let (_, contents) = open(&directory.0).unwrap();
        assert_eq!(contents.state.tree().root(), root);
        assert_eq!(contents.state.values(), state.values());
        assert_eq!(contents.modules, modules);
        assert_eq!(contents.dropped, 0);
    }
}

/// A state that lost its last key is an entry with nothing in it.
#[test]
fn an_empty_state_is_written_anew() {
    let directory = Directory::new("empty");
    let (mut log, contents) = open(&directory.0).unwrap();
    let mut state = contents.state;
    for value in [Some(vec![1]), None] {
        let root = state.apply(&[(path(1), value.clone())]).unwrap();
        let writes = Writes::from([(path(1), value)]);
        log.append(&root, &writes, &[]).unwrap();
    }
    log.compact(&state, std::iter::empty(), || {}).unwrap();
    drop(log);
    let (_, contents) = open(&directory.0).unwrap();
    assert_eq!(contents.state.tree().root(), EMPTY);
    assert_eq!((contents.state.values().len(), contents.dropped), (0, 0));
}

/// A power loss can leave any of the pages of what was written last, with zeros in the
/// place of the others, and the old length or the new one.
#[test]
fn a_log_opens_after_a_power_loss() {
    let directory = Directory::new("power");
    let after = write(&directory.0);
    let whole = fs::read(directory.file()).unwrap();
    let mut seed = [0; 32];
    let (mut kept, mut lost) = (0, 0);
    for (n, pair) in after.windows(2).enumerate() {
        let [(start, before, _), (end, root, _)] = pair else {
            unreachable!("two entries");
        };
        let (start, end) = (*start as usize, *end as usize);
        for page in [1, 3, 16, 64] {
            for round in 0..40 {
                seed = sha3(&[&seed, &[n as u8, page as u8, round]]);
                let mut bytes = whole[..end].to_vec();
                for at in start..end {
                    let coin = seed[(at / page) % 32] >> ((at / page / 32) % 8);
                    // In some rounds nearly every page is there.
                    if coin & 1 == 0 && (round % 2 == 0 || at / page % 32 == 7) {
                        bytes[at] = 0;
                    }
                }
                if round % 5 == 0 {
                    bytes.truncate(start + seed[0] as usize * (end - start) / 256);
                }
                fs::write(directory.file(), &bytes).unwrap();
                let contents = open(&directory.0).expect("no damage").1;
                let found = contents.state.tree().root();
                let there = bytes == whole[..end];
                assert_eq!(found, if there { *root } else { *before }, "entry {n}");
                *(if there { &mut kept } else { &mut lost }) += 1;
            }
        }
    }
    assert!(lost > 100 && kept + lost == 160 * (after.len() - 1));

    // The head is no different, as long as nothing stands behind it.
    let head = after[0].0 as usize;
    for there in 0..=head {
        let bytes = [&whole[..there], &vec![0; head - there]].concat();
        fs::write(directory.file(), &bytes).unwrap();
        let contents = open(&directory.0).expect("an empty log").1;
        assert_eq!(contents.state.tree().root(), after[0].1);
        assert_eq!(fs::read(directory.file()).unwrap(), whole[..head]);
    }
    let bytes = [&vec![0; head], &whole[head..]].concat();
    fs::write(directory.file(), &bytes).unwrap();
    assert!(open(&directory.0).is_err(), "entries without a head");
}

/// A log that was written anew has the state in parts. One that ends with a part has
/// no state.
#[test]
fn a_state_in_parts_is_whole_or_nothing() {
    let directory = Directory::new("parts");
    let (mut log, _) = open(&directory.0).unwrap();
    let mut state = Store::default();
    let list: Vec<_> = (0..20u32)
        .map(|n| (sha3(&[&n.to_be_bytes()]), Some(vec![n as u8; 1 << 20])))
        .collect();
    let root = state.apply(&list).unwrap();
    log.append(&root, &list.into_iter().collect(), &[]).unwrap();
    let modules = [vec![1; 9], vec![2; 5]];
    log.compact(&state, modules.iter(), || {}).unwrap();
    drop(log);
    let bytes = fs::read(directory.file()).unwrap();
    let (mut end, mut entries) = (52, Vec::new());
    while end < bytes.len() {
        end += 16 + 32 + u64::from_be_bytes(*bytes[end..].first_chunk().unwrap()) as usize;
        entries.push(end);
    }
    assert_eq!(entries.len(), 2 + 2 + 1, "two parts, the modules, the rest");
    let (_, contents) = open(&directory.0).unwrap();
    assert_eq!(contents.state.tree().root(), root);
    assert_eq!(contents.modules, modules);
    for end in &entries[..4] {
        fs::write(directory.file(), &bytes[..*end]).unwrap();
        assert!(
            open(&directory.0).is_err(),
            "{end} of {} bytes",
            bytes.len()
        );
    }
}

/// A large state says on the way that it is still loading, in one entry or in many.
#[test]
fn a_large_state_loads_with_progress() {
    let directory = Directory::new("progress");
    let (mut log, _) = open(&directory.0).unwrap();
    let mut state = Store::default();
    let mut root = EMPTY;
    // 40 000 small values count as 512 bytes each, and ten large ones as 1 MiB.
    for (from, len, size) in [(0u32, 40_000, 3), (40_000, 10, 1 << 20)] {
        let list: Vec<_> = (from..from + len)
            .map(|n| (sha3(&[&n.to_be_bytes()]), Some(vec![n as u8; size])))
            .collect();
        root = state.apply(&list).unwrap();
        log.append(&root, &list.into_iter().collect(), &[]).unwrap();
    }
    let steps = |directory: &Path| {
        let mut steps = 0;
        let (log, contents) = Log::open(directory, 7, "testnet", || steps += 1).unwrap();
        assert_eq!(contents.state.tree().root(), root);
        (steps, log)
    };
    drop(log);
    let (seen, mut log) = steps(&directory.0);
    assert_eq!(seen, 2 + 1);
    let mut written = 0;
    log.compact(&state, [].iter(), || written += 1).unwrap();
    assert_eq!(written, 4);
    drop(log);
    assert_eq!(steps(&directory.0).0, 3);
}

/// A log has to open with a later version, so its bytes stay as they are. A new format
/// needs a new head, whose first 16 bytes name it.
#[test]
fn the_format_stays() {
    let directory = Directory::new("format");
    let (mut log, _) = open(&directory.0).unwrap();
    let mut state = Store::default();
    for (writes, modules) in moves() {
        let list: Vec<_> = writes.clone().into_iter().collect();
        let root = state.apply(&list).unwrap();
        log.append(&root, &writes, &modules).unwrap();
    }
    let bytes = fs::read(directory.file()).unwrap();
    assert_eq!(bytes[..20], *b"zeno-stf state 2\0\0\0\x07");
    let sum: String = sha3(&[&bytes]).iter().map(|b| format!("{b:02x}")).collect();
    let known = "6be6cc2f21d30543523033ffa85ef1666026e824e10c5dfdcc082432efda5242";
    assert_eq!((bytes.len(), sum.as_str()), (687, known));
}
