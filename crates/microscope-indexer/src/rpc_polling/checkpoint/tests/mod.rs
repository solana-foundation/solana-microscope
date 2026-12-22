mod support;

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;
use solana_pubkey::Pubkey;

use super::{stored_genesis_hash, CheckpointLoadOutcome, CheckpointStore};
use crate::test_support::rpc_polling::checkpoint_path;
use crate::{rpc_polling::signatures::AddressCursor, test_support::signature};
use support::store;

#[tokio::test]
async fn saves_atomically_and_rewinds_loaded_cursors() {
    let path = checkpoint_path();
    let address = Pubkey::new_unique().to_string();
    let transaction = signature(1);
    let mut checkpoint = store(path.clone(), vec![address.clone()], 25);
    let cursors = BTreeMap::from([(address.clone(), AddressCursor { scanned_slot: 100 })]);
    let recent_signatures = BTreeMap::from([(transaction, 90)]);

    assert!(checkpoint
        .save_if_due(&cursors, &recent_signatures, &BTreeSet::new(), true)
        .await
        .unwrap());
    assert!(!path.with_file_name(".rpc-polling.json.tmp").exists());

    let reloaded = store(path.clone(), vec![address.clone()], 25);
    let CheckpointLoadOutcome::Loaded(loaded) = reloaded.load().await.unwrap() else {
        panic!("saved checkpoint should load");
    };
    assert_eq!(loaded.cursors[&address].scanned_slot, 75);
    assert_eq!(loaded.recent_signatures[&transaction], 90);

    std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
}

#[tokio::test]
async fn reads_the_genesis_hash_before_an_endpoint_is_chosen() {
    let path = checkpoint_path();
    assert_eq!(stored_genesis_hash(&path).await, None);

    let address = Pubkey::new_unique().to_string();
    let cursors = BTreeMap::from([(address.clone(), AddressCursor { scanned_slot: 100 })]);
    store(path.clone(), vec![address], 25)
        .save_if_due(&cursors, &BTreeMap::new(), &BTreeSet::new(), true)
        .await
        .unwrap();
    assert_eq!(stored_genesis_hash(&path).await.as_deref(), Some("genesis"));

    std::fs::write(&path, r#"{"genesis_hash":"garbled"}"#).unwrap();
    assert_eq!(stored_genesis_hash(&path).await, None);

    std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
}

#[tokio::test]
async fn throttles_writes_during_sustained_activity() {
    let path = checkpoint_path();
    let address = Pubkey::new_unique().to_string();
    let cursors = BTreeMap::from([(address.clone(), AddressCursor { scanned_slot: 100 })]);
    let mut store = store(path.clone(), vec![address], 10);

    assert!(store
        .save_if_due(&cursors, &BTreeMap::new(), &BTreeSet::new(), true)
        .await
        .unwrap());
    assert!(!store
        .save_if_due(&cursors, &BTreeMap::new(), &BTreeSet::new(), true)
        .await
        .unwrap());

    std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
}

#[tokio::test]
async fn loading_does_not_delay_the_next_checkpoint_write() {
    let path = checkpoint_path();
    let address = Pubkey::new_unique().to_string();
    let cursors = BTreeMap::from([(address.clone(), AddressCursor { scanned_slot: 100 })]);
    let mut original = store(path.clone(), vec![address.clone()], 10);
    original
        .save_if_due(&cursors, &BTreeMap::new(), &BTreeSet::new(), false)
        .await
        .unwrap();

    let mut reloaded = store(path.clone(), vec![address], 10);
    assert!(matches!(
        reloaded.load().await.unwrap(),
        CheckpointLoadOutcome::Loaded(_)
    ));
    assert!(reloaded
        .save_if_due(&cursors, &BTreeMap::new(), &BTreeSet::new(), false)
        .await
        .unwrap());

    std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
}

#[tokio::test]
async fn rejects_checkpoints_from_another_cluster() {
    let path = checkpoint_path();
    let address = Pubkey::new_unique().to_string();
    let mut original = store(path.clone(), vec![address.clone()], 10);
    let cursors = BTreeMap::from([(address.clone(), AddressCursor { scanned_slot: 100 })]);
    original
        .save_if_due(&cursors, &BTreeMap::new(), &BTreeSet::new(), true)
        .await
        .unwrap();

    let wrong_cluster = CheckpointStore::new(
        path.clone(),
        "devnet".to_string(),
        "program".to_string(),
        vec![address],
        BTreeMap::new(),
        10,
    );
    let error = wrong_cluster.load().await.unwrap_err();
    assert!(error
        .to_string()
        .contains("belongs to genesis hash genesis"));
    assert!(
        error.is::<super::CheckpointMismatch>(),
        "identity mismatches must be typed so loading is not retried"
    );
    assert!(path.exists());

    std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
}

#[tokio::test]
async fn rejects_checkpoints_for_different_addresses() {
    let path = checkpoint_path();
    let address = Pubkey::new_unique().to_string();
    let mut original = store(path.clone(), vec![address.clone()], 10);
    let cursors = BTreeMap::from([(address, AddressCursor { scanned_slot: 100 })]);
    original
        .save_if_due(&cursors, &BTreeMap::new(), &BTreeSet::new(), true)
        .await
        .unwrap();

    let different_address = Pubkey::new_unique().to_string();
    let wrong_target = store(path.clone(), vec![different_address], 10);
    let error = wrong_target.load().await.unwrap_err();
    assert!(error.to_string().contains("monitors different addresses"));
    assert!(path.exists());

    std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
}

#[tokio::test]
async fn quarantines_invalid_json_and_starts_without_a_checkpoint() {
    let path = checkpoint_path();
    let address = Pubkey::new_unique().to_string();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, b"{not-json").unwrap();

    let checkpoint = store(path.clone(), vec![address], 10);
    let CheckpointLoadOutcome::Corrupt {
        backup_path,
        reason,
    } = checkpoint.load().await.unwrap()
    else {
        panic!("invalid JSON should be quarantined");
    };
    assert!(reason.contains("checkpoint JSON is invalid"));
    assert!(!path.exists());
    assert!(backup_path.exists());

    std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
}

#[tokio::test]
async fn quarantines_an_empty_checkpoint_instead_of_reporting_it_missing() {
    let path = checkpoint_path();
    let address = Pubkey::new_unique().to_string();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, b"").unwrap();

    let checkpoint = store(path.clone(), vec![address], 10);
    let CheckpointLoadOutcome::Corrupt { backup_path, .. } = checkpoint.load().await.unwrap()
    else {
        panic!("an empty checkpoint must not be mistaken for an absent one");
    };
    assert!(backup_path.exists());
    assert_eq!(
        checkpoint.quarantined_file_count().await.unwrap(),
        1,
        "the rebuilt cursor is only safe while the quarantine gauge alerts on it"
    );

    std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
}

#[tokio::test]
async fn quarantines_a_checkpoint_truncated_by_a_crashed_write() {
    let path = checkpoint_path();
    let address = Pubkey::new_unique().to_string();
    let mut original = store(path.clone(), vec![address.clone()], 10);
    let cursors = BTreeMap::from([(address.clone(), AddressCursor { scanned_slot: 100 })]);
    original
        .save_if_due(&cursors, &BTreeMap::new(), &BTreeSet::new(), true)
        .await
        .unwrap();
    let complete = std::fs::read(&path).unwrap();
    std::fs::write(&path, &complete[..complete.len() / 2]).unwrap();

    let reloaded = store(path.clone(), vec![address], 10);
    let CheckpointLoadOutcome::Corrupt { reason, .. } = reloaded.load().await.unwrap() else {
        panic!("a truncated checkpoint must not resume from its readable prefix");
    };
    assert!(reason.contains("checkpoint JSON is invalid"));
    assert!(!path.exists());

    std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
}

#[tokio::test]
async fn quarantines_incomplete_cursor_data() {
    let path = checkpoint_path();
    let first_address = Pubkey::new_unique().to_string();
    let second_address = Pubkey::new_unique().to_string();
    let addresses = vec![first_address.clone(), second_address.clone()];
    let mut original = store(path.clone(), addresses.clone(), 10);
    let cursors = BTreeMap::from([
        (first_address.clone(), AddressCursor { scanned_slot: 100 }),
        (second_address, AddressCursor { scanned_slot: 100 }),
    ]);
    original
        .save_if_due(&cursors, &BTreeMap::new(), &BTreeSet::new(), true)
        .await
        .unwrap();

    let mut document: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    document["cursors"]
        .as_object_mut()
        .unwrap()
        .remove(&first_address);
    std::fs::write(&path, serde_json::to_vec(&document).unwrap()).unwrap();

    let reloaded = store(path.clone(), addresses, 10);
    let CheckpointLoadOutcome::Corrupt {
        backup_path,
        reason,
    } = reloaded.load().await.unwrap()
    else {
        panic!("incomplete checkpoint should be quarantined");
    };
    assert!(reason.contains("incomplete cursor data"));
    assert!(!path.exists());
    assert!(backup_path.exists());

    std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
}

#[tokio::test]
async fn restores_quarantined_signatures() {
    let path = checkpoint_path();
    let address = Pubkey::new_unique().to_string();
    let quarantined = signature(9);
    let mut checkpoint = store(path.clone(), vec![address.clone()], 25);
    let cursors = BTreeMap::from([(address.clone(), AddressCursor { scanned_slot: 100 })]);

    assert!(checkpoint
        .save_if_due(
            &cursors,
            &BTreeMap::new(),
            &BTreeSet::from([quarantined]),
            true
        )
        .await
        .unwrap());

    let reloaded = store(path, vec![address], 25);
    let CheckpointLoadOutcome::Loaded(loaded) = reloaded.load().await.unwrap() else {
        panic!("saved checkpoint should load");
    };
    assert_eq!(loaded.quarantined_signatures, BTreeSet::from([quarantined]));
}

#[tokio::test]
async fn loads_a_checkpoint_written_before_quarantine_was_persisted() {
    let path = checkpoint_path();
    let address = Pubkey::new_unique().to_string();
    let store_under_test = store(path.clone(), vec![address.clone()], 25);
    tokio::fs::create_dir_all(path.parent().unwrap())
        .await
        .unwrap();
    tokio::fs::write(
        &path,
        serde_json::json!({
            "schema_version": 1,
            "genesis_hash": "genesis",
            "program_id": "program",
            "addresses": [address.clone()],
            "cursors": { address.clone(): 100 },
            "recent_signatures": {},
        })
        .to_string(),
    )
    .await
    .unwrap();

    let CheckpointLoadOutcome::Loaded(loaded) = store_under_test.load().await.unwrap() else {
        panic!("legacy checkpoint should load");
    };
    assert!(loaded.quarantined_signatures.is_empty());
}

#[tokio::test]
async fn does_not_write_before_every_address_has_a_cursor() {
    let path = checkpoint_path();
    let monitored = Pubkey::new_unique().to_string();
    let other = Pubkey::new_unique().to_string();
    let mut addresses = vec![monitored.clone(), other.clone()];
    addresses.sort();
    let mut checkpoint = store(path.clone(), addresses.clone(), 25);
    let partial = BTreeMap::from([(monitored, AddressCursor { scanned_slot: 100 })]);

    assert!(!checkpoint
        .save_if_due(&partial, &BTreeMap::new(), &BTreeSet::new(), true)
        .await
        .unwrap());
    assert!(!path.exists());

    let complete = addresses
        .iter()
        .map(|address| (address.clone(), AddressCursor { scanned_slot: 100 }))
        .collect();
    assert!(checkpoint
        .save_if_due(&complete, &BTreeMap::new(), &BTreeSet::new(), true)
        .await
        .unwrap());

    let reloaded = store(path, addresses, 25);
    assert!(matches!(
        reloaded.load().await.unwrap(),
        CheckpointLoadOutcome::Loaded(_)
    ));
}

#[tokio::test]
async fn counts_quarantined_checkpoints_until_the_operator_removes_them() {
    let path = checkpoint_path();
    let address = Pubkey::new_unique().to_string();
    let store_under_test = store(path.clone(), vec![address], 25);
    tokio::fs::create_dir_all(path.parent().unwrap())
        .await
        .unwrap();
    tokio::fs::write(&path, "not json").await.unwrap();

    assert_eq!(store_under_test.quarantined_file_count().await.unwrap(), 0);
    let CheckpointLoadOutcome::Corrupt { backup_path, .. } = store_under_test.load().await.unwrap()
    else {
        panic!("invalid checkpoint should quarantine");
    };
    assert_eq!(store_under_test.quarantined_file_count().await.unwrap(), 1);

    tokio::fs::remove_file(backup_path).await.unwrap();
    assert_eq!(store_under_test.quarantined_file_count().await.unwrap(), 0);
}

#[tokio::test]
async fn an_older_checkpoint_starts_programdata_at_its_program_cursor() {
    let path = checkpoint_path();
    let program = Pubkey::new_unique().to_string();
    let programdata = Pubkey::new_unique().to_string();
    let mut older = store(path.clone(), vec![program.clone()], 10);
    let cursors = BTreeMap::from([(program.clone(), AddressCursor { scanned_slot: 100 })]);
    assert!(older
        .save_if_due(&cursors, &BTreeMap::new(), &BTreeSet::new(), true)
        .await
        .unwrap());

    let upgraded = CheckpointStore::new(
        path,
        "genesis".to_string(),
        "program".to_string(),
        vec![program.clone()],
        BTreeMap::from([(programdata.clone(), program.clone())]),
        10,
    );
    let CheckpointLoadOutcome::Loaded(loaded) = upgraded.load().await.unwrap() else {
        panic!("a checkpoint without ProgramData cursors should still load");
    };

    assert_eq!(loaded.cursors[&program].scanned_slot, 90);
    assert_eq!(loaded.cursors[&programdata].scanned_slot, 90);
}

#[tokio::test]
async fn does_not_write_before_programdata_has_a_cursor() {
    let path = checkpoint_path();
    let program = Pubkey::new_unique().to_string();
    let programdata = Pubkey::new_unique().to_string();
    let mut checkpoint = CheckpointStore::new(
        path.clone(),
        "genesis".to_string(),
        "program".to_string(),
        vec![program.clone()],
        BTreeMap::from([(programdata.clone(), program.clone())]),
        10,
    );
    let program_only = BTreeMap::from([(program.clone(), AddressCursor { scanned_slot: 100 })]);
    assert!(!checkpoint
        .save_if_due(&program_only, &BTreeMap::new(), &BTreeSet::new(), true)
        .await
        .unwrap());

    let both = BTreeMap::from([
        (program, AddressCursor { scanned_slot: 100 }),
        (programdata, AddressCursor { scanned_slot: 100 }),
    ]);
    assert!(checkpoint
        .save_if_due(&both, &BTreeMap::new(), &BTreeSet::new(), true)
        .await
        .unwrap());
    let saved: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(saved["addresses"].as_array().unwrap().len(), 1);
    assert_eq!(saved["cursors"].as_object().unwrap().len(), 2);
}

/// A ProgramData address sees fewer transactions than its program, so its own
/// stored cursor, not the program's, says how far it was scanned.
#[tokio::test]
async fn keeps_a_stored_programdata_cursor_below_the_program_cursor() {
    let path = checkpoint_path();
    let program = Pubkey::new_unique().to_string();
    let programdata = Pubkey::new_unique().to_string();
    let fallbacks = BTreeMap::from([(programdata.clone(), program.clone())]);
    let store = || {
        CheckpointStore::new(
            path.clone(),
            "genesis".to_string(),
            "program".to_string(),
            vec![program.clone()],
            fallbacks.clone(),
            10,
        )
    };
    let cursors = BTreeMap::from([
        (program.clone(), AddressCursor { scanned_slot: 100 }),
        (programdata.clone(), AddressCursor { scanned_slot: 50 }),
    ]);
    assert!(store()
        .save_if_due(&cursors, &BTreeMap::new(), &BTreeSet::new(), true)
        .await
        .unwrap());

    let CheckpointLoadOutcome::Loaded(loaded) = store().load().await.unwrap() else {
        panic!("the saved checkpoint should load");
    };

    assert_eq!(loaded.cursors[&program].scanned_slot, 90);
    assert_eq!(loaded.cursors[&programdata].scanned_slot, 40);
}
