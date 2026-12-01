use std::collections::BTreeSet;

use super::{smart_account, v3, v4};
use crate::test_support::multisig::normalized_action_names;

#[test]
fn every_emitted_action_name_is_declared_for_config_validation() {
    for (source, declared) in [
        (include_str!("v3.rs"), v3::ACTIONS),
        (include_str!("v4.rs"), v4::ACTIONS),
        (include_str!("smart_account.rs"), smart_account::ACTIONS),
    ] {
        let declared = declared.iter().copied().collect::<BTreeSet<_>>();
        assert_eq!(normalized_action_names(source), declared);
    }
}
