use metrics_util::debugging::{DebugValue, DebuggingRecorder};
use solana_pubkey::Pubkey;

use super::AddressResolver;
use crate::test_support::multisig;
use crate::{config::MultisigVersion, multisig::VerifiedMultisig};

#[test]
fn matches_only_the_resolved_state_account() {
    let state = Pubkey::new_unique();
    let vault = Pubkey::new_unique();
    let resolver = AddressResolver::new(
        &[VerifiedMultisig {
            vault_address: vault,
            state_address: state,
            version: MultisigVersion::V4,
        }],
        MultisigVersion::V4,
    );

    let matched = resolver.match_state(state).expect("state account matches");

    assert_eq!(matched.configured_address, vault);
    assert_eq!(matched.state_address, state);
    assert_eq!(matched.squads_version, "v4");
    assert!(resolver.match_state(Pubkey::new_unique()).is_none());
    assert!(resolver.match_state(vault).is_none());
}

#[test]
fn maps_each_state_account_to_its_own_vault() {
    let first = multisig(MultisigVersion::V4);
    let second = multisig(MultisigVersion::V4);
    let resolver = AddressResolver::new(&[first, second], MultisigVersion::V4);

    for configured in [first, second] {
        let matched = resolver
            .match_state(configured.state_address)
            .expect("every configured state account matches");
        assert_eq!(matched.configured_address, configured.vault_address);
        assert_eq!(matched.state_address, configured.state_address);
    }
    assert!(resolver.match_state(Pubkey::new_unique()).is_none());
}

#[test]
fn ignores_state_accounts_configured_for_another_version() {
    let v3 = multisig(MultisigVersion::V3);
    let v4 = multisig(MultisigVersion::V4);
    let resolver = AddressResolver::new(&[v3, v4], MultisigVersion::V4);
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();

    metrics::with_local_recorder(&recorder, || {
        assert!(resolver.match_state(v4.state_address).is_some());
        assert!(resolver.match_state(v3.state_address).is_none());
    });

    let unmatched = snapshotter
        .snapshot()
        .into_vec()
        .into_iter()
        .find(|(key, _, _, _)| key.key().name() == "microscope_multisig_unmatched_state_total")
        .map(|(_, _, _, value)| value);
    assert_eq!(unmatched, Some(DebugValue::Counter(1)));
}

#[test]
fn counts_activity_on_a_state_account_the_deployment_does_not_monitor() {
    let resolver = AddressResolver::new(&[multisig(MultisigVersion::V5)], MultisigVersion::V5);
    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();

    metrics::with_local_recorder(&recorder, || {
        assert!(resolver.match_state(Pubkey::new_unique()).is_none());
    });

    let (key, _, _, value) = snapshotter
        .snapshot()
        .into_vec()
        .into_iter()
        .find(|(key, _, _, _)| key.key().name() == "microscope_multisig_unmatched_state_total")
        .expect("the unmatched state account is counted");

    assert_eq!(value, DebugValue::Counter(1));
    assert!(key
        .key()
        .labels()
        .any(|label| label.key() == "version" && label.value() == "v5"));
}
