//! `serialization-conformance-v1.json`: what L1 and an executor say to each
//! other. The vectors of a deployer's call and of a contract's metadata are
//! tested in `src/codec.rs`, where their decoders are.

mod common;

use std::{collections::BTreeMap, slice};

use common::{array, bytes, config, list, map, unhex, vectors};
use serde_json::Value;
use zeno_wasm_runtime::{
    Admitted, Bounds, Claim, Commitment, Context, ExecutionResult, Flow, Held, InputRecord,
    Malformed, Record, RuntimeConfig, Tree, chunks_hash, in_list, list_proofs, sha3, state_root,
};

fn number(decimal: &Value) -> [u8; 32] {
    let value: u128 = decimal.as_str().unwrap().parse().unwrap();
    let mut number = [0; 32];
    number[16..].copy_from_slice(&value.to_be_bytes());
    number
}

fn encode(records: &[Record]) -> Vec<u8> {
    records.iter().flat_map(Record::encode).collect()
}

/// An input L1 admitted, of which only the encoding matters.
fn canonical(payload: Vec<u8>, config: RuntimeConfig) -> Result<Vec<u8>, Malformed> {
    let admitted = Admitted {
        context: Context {
            input_index: 0,
            momentum_height: 0,
            momentum_time: 0,
            momentum_hash: [0; 32],
            sender: [0; 20],
            config,
            source_data: Vec::new(),
        },
        payload,
        ordinal: 0,
        used_plasma: 0,
        fee: [0; 32],
        caps: BTreeMap::new(),
    };
    admitted.record().map(|record| record.input)
}

/// Follows a bundle from the root before it, with its witnesses and the writes in
/// its results. Returns the root after it.
fn follow(records: &[Record], config: &RuntimeConfig) -> Option<[u8; 32]> {
    let result = |record: &Record| ExecutionResult::decode(&record.result, config).unwrap();
    let mut root = result(&records[0]).roots[0];
    for record in records {
        let claims: Vec<Claim<'_>> = (record.witnesses.iter())
            .map(|witness| Claim {
                path: witness.path,
                leaf: witness.leaf(),
                proof: &witness.proof,
            })
            .collect();
        let mut tree = Tree::open(&root, &claims).ok()?;
        let result = result(record);
        for (path, value) in &result.writes {
            tree.write(path, value.as_deref()).ok()?;
        }
        if result.roots != [root, tree.root()] {
            return None;
        }
        root = tree.root();
    }
    Some(root)
}

#[test]
fn every_encoding_holds_or_is_refused() {
    let file = vectors("artifacts/serialization-conformance-v1.json");
    let named = |name: &Value| config(&file["runtime_configs"][name.as_str().unwrap_or("phase1")]);
    let phase1 = named(&Value::Null);
    let mut commitment = None;
    let mut elsewhere = Vec::new();
    for vector in list(&file["vectors"]) {
        let id = vector["id"].as_str().unwrap();
        let structure = vector["structure"].as_str().unwrap();
        let config = named(&vector["runtime_config"]);
        let encoded = bytes(vector, "encoded_hex");
        if vector["expect"] == "reject" {
            let several = vector.get("rejected").map(list);
            for entry in several.unwrap_or(slice::from_ref(vector)) {
                let encoded = bytes(entry, "encoded_hex");
                let refused = match structure {
                    "BatchCommitment" => Commitment::decode(&encoded).is_err(),
                    "ExecutionResult" => ExecutionResult::decode(&encoded, &config).is_err(),
                    "RuntimeConfig" => RuntimeConfig::decode(&encoded).is_err(),
                    "Input" => canonical(encoded, config).is_err(),
                    // A message only comes in a list of them.
                    "OutboxMessage" => {
                        let mut result = vec![0, 1];
                        result.extend([0; 8 + 2 * 32 + 4 + 4]);
                        result.extend([&[0, 0, 0, 1], &encoded[..], &[0; 4 + 32]].concat());
                        ExecutionResult::decode(&result, &config).is_err()
                    }
                    "AssetID" => {
                        // And an asset in a flow.
                        list(&vector["rejected_asset_ids_hex"]).iter().all(|asset| {
                            let mut commitment: Commitment = commitment.clone().unwrap();
                            commitment.flows = vec![Flow {
                                asset: array(unhex(asset.as_str().unwrap())),
                                deposited: [1; 32],
                                withdrawn: [0; 32],
                            }];
                            Commitment::decode(&commitment.encode()).is_err()
                        })
                    }
                    "MerkleProof" => {
                        let root = array(bytes(entry, "root"));
                        let (element, proof) =
                            (bytes(entry, "element_hex"), bytes(entry, "proof_hex"));
                        !in_list(&root, &element, &proof)
                    }
                    "BundleInputRecord" => {
                        let records = Bounds::of(&config).decode(&bytes(entry, "bundle_hex"));
                        let refused_by = match &records {
                            Err(_) => "decoder",
                            Ok(records) => match follow(records, &config) {
                                None => "pre_state_replayer",
                                // The entry holds, and only the execution of the
                                // input tells that its key takes another form.
                                Some(_) => "re_executing_replayer",
                            },
                        };
                        refused_by == entry["refused_by"].as_str().unwrap_or("decoder")
                    }
                    _ => {
                        elsewhere.push(id);
                        break;
                    }
                };
                assert!(refused, "{id}: {}", entry["case"]);
            }
            continue;
        }
        match structure {
            "BatchCommitment" => {
                let decoded = Commitment::decode(&encoded).unwrap();
                assert_eq!(decoded.encode(), encoded, "{id}");
                if let Some(flows) = vector.get("asset_flow_summary") {
                    let flows = list(flows).iter().map(|flow| Flow {
                        asset: array(bytes(flow, "asset_id_hex")),
                        deposited: number(&flow["deposit_credit"]),
                        withdrawn: number(&flow["withdrawal_debit"]),
                    });
                    assert_eq!(decoded.flows, flows.collect::<Vec<_>>());
                } else {
                    assert_eq!((decoded.domain, decoded.batch), (1, 100));
                    let trailing = bytes(vector, "trailing_bytes_hex");
                    assert!(Commitment::decode(&trailing).is_err());
                    commitment = Some(decoded);
                }
            }
            "ExecutionResult" => {
                let result = ExecutionResult::decode(&encoded, &config).unwrap();
                assert_eq!(result.encode(), encoded, "{id}");
            }
            "OutboxMessage" => {
                let mut result = vec![0, 1];
                result.extend([0; 8 + 2 * 32 + 4 + 4]);
                result.extend([&[0, 0, 0, 1], &encoded[..], &[0; 4 + 32]].concat());
                let decoded = ExecutionResult::decode(&result, &config).unwrap();
                assert_eq!(decoded.encode(), result, "{id}");
            }
            "AssetID" => {
                // What an asset is called outside has no part here.
                let asset = [vec![0; 22], bytes(vector, "zts_hex")].concat();
                assert_eq!(asset, bytes(vector, "asset_id_hex"));
            }
            "Input" => {
                for input in list(&vector["inputs"]) {
                    let encoded = bytes(input, "encoded_hex");
                    let record = canonical(encoded.clone(), config).unwrap();
                    assert_eq!(record, encoded, "{id}");
                    assert_eq!(sha3(&[&record]).to_vec(), bytes(input, "input_hash_hex"));
                }
            }
            "RuntimeConfig" => {
                for entry in list(&vector["configs"]) {
                    let config = named(&entry["runtime_config"]);
                    let encoded = bytes(entry, "encoded_hex");
                    assert_eq!(RuntimeConfig::decode(&encoded), Ok(config), "{id}");
                    assert_eq!(config.encode(), encoded, "{id}");
                    let hash = bytes(entry, "runtime_config_hash_hex");
                    assert_eq!(sha3(&[&encoded]).to_vec(), hash, "{id}");
                }
            }
            "InputRecord" | "InputChain" => {
                let mut value = [0; 32];
                for entry in list(&vector["records"]) {
                    let field = |name: &str| entry[name].as_u64().unwrap();
                    let record = InputRecord {
                        input: bytes(entry, "input_hex"),
                        input_index: field("global_input_index"),
                        ordinal: field("momentum_input_ordinal") as u32,
                        momentum_height: field("momentum_height"),
                        momentum_time: field("momentum_time"),
                        momentum_hash: array(bytes(entry, "momentum_hash_hex")),
                        sender: array(bytes(entry, "l1_sender_hex")),
                        used_plasma: field("used_plasma"),
                        fee: number(&entry["fee"]),
                        config_hash: array(bytes(entry, "runtime_config_hash_hex")),
                    };
                    assert_eq!(record.encode(), bytes(entry, "encoded_hex"), "{id}");
                    // The two records of the first kind stand alone.
                    let before = if structure == "InputRecord" {
                        [0; 32]
                    } else {
                        value
                    };
                    value = record.chain(&before);
                    assert_eq!(value.to_vec(), bytes(entry, "chain_value_hex"), "{id}");
                }
            }
            "MerkleProof" => {
                let elements: Vec<Vec<u8>> = list(&vector["elements_hex"])
                    .iter()
                    .map(|element| unhex(element.as_str().unwrap()))
                    .collect();
                let prefix = vector["prefix_length"].as_u64().unwrap() as usize;
                for (elements, root, proofs) in [
                    (&elements[..], "root", "proofs_hex"),
                    (&elements[..prefix], "prefix_root", "prefix_proofs_hex"),
                ] {
                    let (found, all) = list_proofs(elements);
                    assert_eq!(found.to_vec(), bytes(vector, root), "{id}");
                    assert_eq!(all.len(), list(&vector[proofs]).len());
                    for ((element, proof), wanted) in
                        elements.iter().zip(&all).zip(list(&vector[proofs]))
                    {
                        assert_eq!(*proof, unhex(wanted.as_str().unwrap()), "{id}");
                        assert!(in_list(&found, element, proof), "{id}");
                    }
                }
            }
            "BundleInputRecord" => {
                let bundle = bytes(vector, "bundle_hex");
                let records = Bounds::of(&phase1).decode(&bundle).unwrap();
                assert_eq!(records, Bounds::widest().decode(&bundle).unwrap(), "{id}");
                assert_eq!(encode(&records), bundle, "{id}");
                assert_eq!(sha3(&[&bundle]).to_vec(), bytes(vector, "expected_da_hash"));
                assert_eq!(records.len(), list(&vector["records"]).len());
                for (record, wanted) in records.iter().zip(list(&vector["records"])) {
                    assert_eq!(record.input_index, wanted["global_input_index"]);
                    assert_eq!(record.input, bytes(wanted, "input_hex"));
                    assert_eq!(record.result, bytes(wanted, "execution_result_hex"));
                    let chunks = record.chunks.clone().unwrap_or_default();
                    assert_eq!(chunks, bytes(wanted, "chunk_data_hex"));
                    let forms = record.witnesses.iter().map(|witness| match witness.held {
                        Held::Absent => 0,
                        Held::Value(_) => 1,
                        Held::Digest { .. } => 2,
                    });
                    let forms: Vec<Value> = forms.map(|form: u8| form.into()).collect();
                    assert_eq!(&forms, wanted.get("witness_forms").map_or(&[][..], list));
                }
                if vector.get("pre_state_root").is_some() {
                    let mut leaves = map(&vector["pre_state_leaves"], |value| value);
                    assert_eq!(
                        state_root(&leaves).to_vec(),
                        bytes(vector, "pre_state_root")
                    );
                    for record in &records {
                        let result = ExecutionResult::decode(&record.result, &config).unwrap();
                        for (path, value) in result.writes {
                            match value {
                                Some(value) => leaves.insert(path, value),
                                None => leaves.remove(&path),
                            };
                        }
                    }
                    assert_eq!(follow(&records, &config), Some(state_root(&leaves)));
                }
            }
            _ => elsewhere.push(id),
        }
    }
    let other = ["CV-META", "CV-DEPLOYERCALL", "CV-PUBLICOUTPUTS"];
    let known = |id: &&&str| other.iter().any(|name| id.starts_with(name));
    assert_eq!(elsewhere.iter().filter(known).count(), elsewhere.len());
    // The public outputs of a proof are the only encoding this crate leaves out.
    assert_eq!((elsewhere.len(), list(&file["vectors"]).len()), (9, 41));
    assert_eq!(chunks_hash(&[]), sha3(&[]));
}
