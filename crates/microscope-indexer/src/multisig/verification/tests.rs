use solana_pubkey::Pubkey;

use super::verify;
use crate::{
    config::MultisigVersion,
    multisig::{smart_account, v3, v4},
};

#[test]
fn verifies_vault_derivation_for_every_squads_generation() {
    let state_address = Pubkey::new_unique();
    for (version, vault_address) in [
        (MultisigVersion::V3, v3::default_vault(state_address)),
        (MultisigVersion::V4, v4::default_vault(state_address)),
        (
            MultisigVersion::V5,
            smart_account::default_vault(state_address),
        ),
    ] {
        verify(vault_address, state_address, version).unwrap();
    }
}

#[test]
fn rejects_mismatched_addresses_and_versions() {
    let state_address = Pubkey::new_unique();
    let v4_vault = v4::default_vault(state_address);

    assert!(verify(Pubkey::new_unique(), state_address, MultisigVersion::V4).is_err());
    assert!(verify(v4_vault, state_address, MultisigVersion::V3).is_err());
    assert!(verify(v4_vault, state_address, MultisigVersion::V5).is_err());
}
