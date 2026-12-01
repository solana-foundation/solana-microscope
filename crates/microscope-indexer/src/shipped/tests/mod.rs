mod support;

use super::{read_journal, JournalState};
use crate::{files::temporary_path, test_support::signature};
use support::{entries, journal};

#[test]
fn replays_every_shipped_transaction_after_a_restart() {
    let (journal, path) = journal();
    let mut state = JournalState::default();

    journal.append(&mut state, signature(1), 100).unwrap();
    journal.append(&mut state, signature(2), 101).unwrap();

    assert_eq!(
        entries(&path),
        vec![(signature(1), 100), (signature(2), 101)]
    );

    std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
}

/// A kill between the write and the newline must not cost the entries
/// before it, which are the ones that would otherwise be re-emitted.
#[test]
fn keeps_the_entries_before_a_torn_trailing_line() {
    let (journal, path) = journal();
    let mut state = JournalState::default();
    journal.append(&mut state, signature(1), 100).unwrap();
    std::fs::write(
        &path,
        format!("{} 100\n{}", signature(1), &signature(2).to_string()[..20]),
    )
    .unwrap();

    assert_eq!(entries(&path), vec![(signature(1), 100)]);

    std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
}

#[test]
fn compaction_drops_entries_below_the_replay_floor() {
    let (journal, path) = journal();
    let mut state = JournalState::default();
    journal.append(&mut state, signature(1), 90).unwrap();
    journal.append(&mut state, signature(2), 101).unwrap();

    journal.rewrite(&mut state, 100).unwrap();

    assert_eq!(entries(&path), vec![(signature(2), 101)]);
    assert!(!temporary_path(&path).exists());
    // A dropped entry must be re-journalable, or a rediscovered
    // transaction is silently never recorded again.
    assert!(!state.written.contains(&signature(1)));
    assert!(state.written.contains(&signature(2)));

    journal.append(&mut state, signature(3), 102).unwrap();
    assert_eq!(
        entries(&path),
        vec![(signature(2), 101), (signature(3), 102)]
    );

    std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
}

#[test]
fn compaction_leaves_a_journal_entirely_above_the_floor_alone() {
    let (journal, path) = journal();
    let mut state = JournalState::default();
    journal.append(&mut state, signature(1), 101).unwrap();

    journal.rewrite(&mut state, 100).unwrap();

    assert!(
        state.file.is_some(),
        "an untouched journal keeps its handle"
    );
    assert_eq!(entries(&path), vec![(signature(1), 101)]);

    std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
}

/// A journal kept across a change of deployment target would suppress the
/// new target's transactions, and nothing in the file itself says which
/// cluster or program it belongs to.
#[test]
fn purging_leaves_nothing_to_suppress_a_new_target() {
    let (journal, path) = journal();
    let mut state = JournalState::default();
    journal.append(&mut state, signature(1), 100).unwrap();

    assert!(journal.purge(&mut state).unwrap());

    assert!(!path.exists());
    assert!(state.written.is_empty());
    assert!(entries(&path).is_empty());
    // Purging must not wedge the journal for the run that follows it.
    journal.append(&mut state, signature(2), 200).unwrap();
    assert_eq!(entries(&path), vec![(signature(2), 200)]);

    std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
}

/// Removal fails without directory write permission; a journal left behind
/// there would resurface on the next restart against another target.
#[cfg(unix)]
#[test]
fn purging_truncates_when_the_journal_cannot_be_removed() {
    use std::os::unix::fs::PermissionsExt;

    let (journal, path) = journal();
    let mut state = JournalState::default();
    journal.append(&mut state, signature(1), 100).unwrap();
    let directory = path.parent().unwrap();
    std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o555)).unwrap();

    let purged = journal.purge(&mut state);
    std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o755)).unwrap();

    assert!(purged.unwrap());
    assert!(entries(&path).is_empty());

    std::fs::remove_dir_all(directory).unwrap();
}

/// The header is what a surviving journal is judged on, so it has to reach
/// the file before any entry does and outlive compaction.
#[test]
fn a_stamped_journal_keeps_its_identity_through_compaction() {
    let (journal, path) = journal();
    let mut state = JournalState {
        identity: Some("mainnet program address".to_owned()),
        ..JournalState::default()
    };
    journal.append(&mut state, signature(1), 90).unwrap();
    journal.append(&mut state, signature(2), 101).unwrap();

    journal.rewrite(&mut state, 100).unwrap();

    let (header, retained) = read_journal(&path).unwrap();
    assert_eq!(header.as_deref(), Some("mainnet program address"));
    assert_eq!(retained, vec![(signature(2), 101)]);

    std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
}

#[test]
fn purging_a_journal_that_was_never_written_is_not_an_error() {
    let (journal, _) = journal();

    assert!(!journal.purge(&mut JournalState::default()).unwrap());
}

#[test]
fn a_missing_journal_restores_nothing() {
    let (_, path) = journal();

    assert!(entries(&path).is_empty());
}
