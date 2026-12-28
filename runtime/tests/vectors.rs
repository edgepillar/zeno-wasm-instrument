//! Every vector of `execution-conformance-v1.json` as a batch of one input, from
//! the input to its receipt, byte for byte, and again from the bundle alone.

mod common;

use std::{iter, rc::Rc};

use common::{array, bytes, config, list, map, unhex, vectors};
use zeno_wasm_runtime::{
    Admitted, Bounds, Context, Driver, Held, Observed, Runtime, Store, receipt, replay,
};

#[test]
fn every_vector_ends_in_its_receipt() {
    let file = vectors("wasm-vm/execution-conformance-v1.json");
    let config = config(&file["runtime_config"]);

    let vectors = file["vectors"].as_array().unwrap();
    for vector in vectors {
        let id = vector["id"].as_str().unwrap();
        let number = |name: &str| vector[name].as_u64().unwrap();
        // Each vector starts without code, as a node does that has only its input.
        let runtime = || {
            let mut runtime = Runtime::new(file["network_name"].as_str().unwrap());
            runtime.add_source(bytes(vector, "module_wasm_hex"));
            runtime
        };
        let admitted = Admitted {
            context: Context {
                input_index: number("global_input_index"),
                momentum_height: number("momentum_height"),
                momentum_time: number("momentum_time"),
                momentum_hash: array(bytes(vector, "momentum_hash")),
                sender: array(bytes(vector, "l1_sender")),
                config,
                source_data: bytes(vector, "source_data_hex"),
            },
            payload: bytes(vector, "canonical_input_hex"),
            ordinal: 0,
            used_plasma: 0,
            fee: [0; 32],
            caps: map(&vector["withdrawal_caps"], array),
        };
        let mut store = Store::default();
        let leaves = map(&vector["pre_state"], Some);
        store
            .apply(&leaves.into_iter().collect::<Vec<_>>())
            .unwrap();
        let before = store.tree().root();
        assert_eq!(before.to_vec(), bytes(vector, "pre_state_root"), "{id}");

        let (domain, executor, batch_id) = (1, [2; 20], number("batch_id"));
        let wanted = bytes(vector, "receipt_hex");
        let mut state = Observed::new(Rc::new(store.clone()));
        let Admitted {
            context,
            payload,
            caps,
            ..
        } = &admitted;
        let (effects, input_hash) = (runtime().apply(&mut state, context, caps, payload))
            .unwrap_or_else(|halt| panic!("{id}: {halt:?}"));
        let found = receipt(context.input_index, &input_hash, batch_id, &effects);
        assert_eq!(found, wanted, "{id}: receipt");

        let mut driver = Driver::new(runtime(), store, domain, executor, batch_id);
        let batch = driver.next_batch(&mut iter::once(admitted.clone()));
        if ["CV-DEPLOY-SIZE-1", "CV-CHUNKED-CALL-2"].contains(&id) {
            // The payload has another length than L1 recorded. The runtime has a
            // status for that, but L1 admits no such input, and no bundle can
            // hold it: the driver stops, as the one of the executor does.
            assert!(batch.is_err());
            continue;
        }
        let batch = batch.unwrap().expect("one input makes a batch");
        let of = &batch.commitment;
        assert_eq!((of.batch, of.state_before), (batch_id, before), "{id}");
        assert_eq!(
            of.state_after.to_vec(),
            bytes(vector, "post_state_root"),
            "{id}: state"
        );
        assert_eq!(
            batch.receipts,
            [bytes(vector, "receipt_hex")],
            "{id}: receipt"
        );
        let records = Bounds::of(&config).decode(&batch.bundle).unwrap();
        assert_eq!(records.len(), 1);
        let result = bytes(vector, "execution_result_blob_hex");
        assert_eq!(records[0].result, result, "{id}: result");
        let witnesses: Vec<([u8; 32], u64)> = (records[0].witnesses.iter())
            .map(|witness| {
                let form = match witness.held {
                    Held::Absent => 0,
                    Held::Value(_) => 1,
                    Held::Digest { .. } => 2,
                };
                (witness.path, form)
            })
            .collect();
        let keys = list(&vector["witness_keys"]).iter();
        let wanted: Vec<([u8; 32], u64)> = keys
            .zip(list(&vector["witness_forms"]))
            .map(|(key, form)| (array(unhex(key.as_str().unwrap())), form.as_u64().unwrap()))
            .collect();
        assert_eq!(witnesses, wanted, "{id}: witness");

        // The bundle stands in for the state.
        let head = (domain, executor, batch_id);
        let again = replay(&mut runtime(), head, &before, &[admitted], &batch.bundle);
        assert_eq!(again, Ok(batch), "{id}");
    }
    // The release has 275. Later files only add some.
    assert!(vectors.len() >= 275);
}
