//! What an L1 read has to show. `go/sessions_test.go` checks the encodings, the
//! paths and the hash of the header against go-zenon.

use zeno_wasm_runtime::{CapRead, Halt, Hash, MomentumHeader, Reader, Store, U256, cap_path};

const DOMAIN: u32 = 7;
const ASSET: Hash = [0; 32];

fn header(version: u64, state_root: Hash) -> MomentumHeader {
    MomentumHeader {
        version,
        chain: 3,
        previous: [1; 32],
        height: 10,
        time: 20,
        data_hash: [2; 32],
        content_hash: [3; 32],
        changes_hash: [4; 32],
        fusion_price: 5,
        work_price: 6,
        state_root,
        schedule_hash: [7; 32],
    }
}

/// A read of a state that has one cap in it, with its proof.
fn read(version: u64, cap: U256) -> CapRead {
    let path = cap_path(DOMAIN, &ASSET);
    let mut state = Store::default();
    let writes = [
        (path, Some(cap.to_vec())),
        ([9; 32], Some(b"else".to_vec())),
    ];
    let root = state.apply(&writes).unwrap();
    let (_, proof) = state.tree().prove(&path).unwrap();
    CapRead {
        header: header(version, root),
        caps: vec![(Some(cap), proof)],
    }
}

#[test]
fn a_header_without_a_state_root_proves_nothing() {
    let cap = [1; 32];
    let good = read(3, cap);
    let momentum = good.header.hash();
    assert_eq!(good.verify(&momentum, DOMAIN, &[ASSET]), Ok(vec![cap]));
    assert!(good.verify(&momentum, DOMAIN + 1, &[ASSET]).is_err());
    assert!(good.verify(&momentum, DOMAIN, &[]).is_err());
    assert!(good.verify(&[0; 32], DOMAIN, &[ASSET]).is_err());

    // The hash of an older momentum does not cover the root beside it, so anybody
    // could put one there.
    for version in [1, 2] {
        let old = read(version, cap);
        let mut without = old.header.clone();
        without.state_root = [0; 32];
        assert_eq!(old.header.hash(), without.hash());
        let refused = old.verify(&old.header.hash(), DOMAIN, &[ASSET]);
        assert!(matches!(refused, Err(Halt(_))));
    }
}

#[test]
fn a_read_has_one_encoding() {
    let good = read(3, [1; 32]);
    let of = &good.header;
    let mut bytes = [of.version, of.chain].map(u64::to_be_bytes).concat();
    bytes.extend(of.previous);
    bytes.extend([of.height, of.time].map(u64::to_be_bytes).concat());
    bytes.extend([of.data_hash, of.content_hash, of.changes_hash].concat());
    let prices = [of.fusion_price, of.work_price];
    bytes.extend(prices.map(u64::to_be_bytes).concat());
    bytes.extend([of.state_root, of.schedule_hash].concat());
    let flag = bytes.len();
    bytes.push(1);
    bytes.extend([1; 32]);
    bytes.extend((good.caps[0].1.len() as u32).to_be_bytes());
    bytes.extend(&good.caps[0].1);

    let decode = |bytes: &[u8]| {
        let mut reader = Reader(bytes);
        let read = CapRead::decode(&mut reader, 1)?;
        reader.end().map(|()| read)
    };
    assert_eq!(decode(&bytes), Ok(good));
    for length in 0..bytes.len() {
        assert!(decode(&bytes[..length]).is_err());
    }

    // An asset without a cap has no 32 bytes there, and no third flag means that.
    bytes.drain(flag + 1..flag + 33);
    bytes[flag] = 0;
    assert_eq!(decode(&bytes).unwrap().caps[0].0, None);
    bytes[flag] = 2;
    assert!(decode(&bytes).is_err());
}
