use super::{RecentTransactions, RECENT_SIGNATURE_CAPACITY};
use crate::test_support::signature;

#[test]
fn suppresses_recent_duplicate_transactions() {
    let mut recent = RecentTransactions::default();
    let transaction = signature(1);

    assert!(recent.remember(transaction));
    assert!(!recent.remember(transaction));
    assert_eq!(recent.signatures.len(), 1);
    assert_eq!(recent.order.len(), 1);
}

#[test]
fn evicts_the_oldest_transaction_at_capacity() {
    let mut recent = RecentTransactions::default();
    let oldest = signature(0);
    assert!(recent.remember(oldest));

    for value in 1..=RECENT_SIGNATURE_CAPACITY as u64 {
        assert!(recent.remember(signature(value)));
    }

    assert_eq!(recent.signatures.len(), RECENT_SIGNATURE_CAPACITY);
    assert_eq!(recent.order.len(), RECENT_SIGNATURE_CAPACITY);
    assert!(!recent.signatures.contains(&oldest));
    assert!(recent.remember(oldest));
}
