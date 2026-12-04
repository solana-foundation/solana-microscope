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

    assert!(resolver.match_state(v4.state_address).is_some());
    assert!(resolver.match_state(v3.state_address).is_none());
}
