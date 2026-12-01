use std::{
    collections::HashSet,
    fs::{File, OpenOptions},
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
    str::FromStr,
    sync::{Mutex, MutexGuard, OnceLock},
};

use anyhow::Context;
use carbon_core::{
    collection::InstructionDecoderCollection, error::CarbonResult, processor::Processor,
    transaction::TransactionProcessorInputType,
};
use serde::Serialize;
use solana_signature::Signature;

use crate::files::temporary_path;

/// Records each transaction once its records are logged, so a restart cannot
/// replay it. The in-memory deduplication filter dies with the process and the
/// checkpoint is written on an interval, so anything shipped since the last
/// write returns through the poller's replay window as a duplicate.
static JOURNAL: OnceLock<Journal> = OnceLock::new();

struct Journal {
    path: PathBuf,
    state: Mutex<JournalState>,
}

#[derive(Default)]
struct JournalState {
    file: Option<File>,
    written: HashSet<Signature>,
    identity: Option<String>,
}

/// Names the cluster, program and addresses the entries below it belong to. A
/// journal that survives a failed removal cannot suppress another target's
/// transactions, because its header no longer matches.
const IDENTITY_PREFIX: &str = "identity ";

/// Only a running RPC poller reads and compacts the journal, so installing it
/// without one would grow a file nothing ever consumes.
pub(crate) fn install(path: PathBuf) {
    let _ = JOURNAL.set(Journal {
        path,
        state: Mutex::new(JournalState::default()),
    });
}

/// Carbon runs transaction pipes only after every instruction pipe has handled
/// the transaction, the one point where all of its records are logged.
/// Journalling from an instruction processor would let a restart suppress
/// records the later instructions never got to emit.
pub struct ShippedProcessor;

impl Processor<TransactionProcessorInputType<'_, NoInstructions>> for ShippedProcessor {
    async fn process(
        &mut self,
        input: &TransactionProcessorInputType<'_, NoInstructions>,
    ) -> CarbonResult<()> {
        record(input.metadata.signature, input.metadata.slot);
        Ok(())
    }
}

/// The pipe needs a decoder collection to route instructions through; this one
/// journals whole transactions and reads none of them.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize)]
pub struct NoInstructions;

impl InstructionDecoderCollection for NoInstructions {
    type InstructionType = ();

    fn parse_instruction(_instruction: &solana_instruction::Instruction) -> Option<Self> {
        None
    }

    fn get_type(&self) -> Self::InstructionType {}
}

fn locked_journal() -> Option<(&'static Journal, MutexGuard<'static, JournalState>)> {
    let journal = JOURNAL.get()?;
    let state = journal
        .state
        .lock()
        .expect("the shipped journal is poisoned");
    Some((journal, state))
}

fn record(signature: Signature, slot: u64) {
    let Some((journal, mut state)) = locked_journal() else {
        return;
    };
    if !state.written.insert(signature) {
        return;
    }
    if let Err(error) = journal.append(&mut state, signature, slot) {
        state.written.remove(&signature);
        log::error!("failed to journal shipped transaction {signature}: {error:#}");
    }
}

pub(crate) fn restore(identity: String) -> Vec<(Signature, u64)> {
    let Some((journal, mut state)) = locked_journal() else {
        return Vec::new();
    };
    let entries = match read_journal(&journal.path) {
        Ok((header, entries)) if header.as_deref() == Some(identity.as_str()) => entries,
        Ok((header, _)) => {
            if header.is_some() {
                log::warn!(
                    "the shipped-transaction journal {} belongs to another deployment target and will not suppress anything",
                    journal.path.display()
                );
            }
            let _ = journal.purge(&mut state);
            Vec::new()
        }
        Err(error) => {
            log::error!(
                "failed to read the shipped-transaction journal {}, so transactions shipped since the last checkpoint may be re-emitted: {error:#}",
                journal.path.display()
            );
            Vec::new()
        }
    };
    state.written = entries.iter().map(|(signature, _)| *signature).collect();
    state.identity = Some(identity);
    entries
}

/// Drops a journal that has no checkpoint to vouch for it: entries with no
/// durable progress behind them suppress nothing a restart can rediscover.
pub(crate) fn discard(identity: String) {
    let Some((journal, mut state)) = locked_journal() else {
        return;
    };
    let purged = journal.purge(&mut state);
    state.identity = Some(identity);
    match purged {
        Ok(true) => log::warn!(
            "cleared the shipped-transaction journal {}, which has no checkpoint to establish what deployment it belongs to",
            journal.path.display()
        ),
        Ok(false) => {}
        Err(error) => log::error!(
            "failed to remove the shipped-transaction journal {}: {error:#}",
            journal.path.display()
        ),
    }
}

/// Mirrors the checkpoint's recent-signature retention: below the replay floor
/// the poller cannot rediscover the transaction, so the entry suppresses nothing.
pub(crate) fn compact(minimum_slot: u64) {
    let Some((journal, mut state)) = locked_journal() else {
        return;
    };
    if let Err(error) = journal.rewrite(&mut state, minimum_slot) {
        log::warn!(
            "failed to compact the shipped-transaction journal {}: {error:#}",
            journal.path.display()
        );
    }
}

impl Journal {
    fn append(
        &self,
        state: &mut JournalState,
        signature: Signature,
        slot: u64,
    ) -> anyhow::Result<()> {
        if state.file.is_none() {
            let parent = self.path.parent().unwrap_or_else(|| Path::new("."));
            std::fs::create_dir_all(parent).with_context(|| {
                format!("creating shipped-journal directory {}", parent.display())
            })?;
            let mut file = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.path)
                .with_context(|| format!("opening shipped journal {}", self.path.display()))?;
            let empty = file
                .metadata()
                .with_context(|| format!("reading shipped journal {}", self.path.display()))?
                .len()
                == 0;
            if empty {
                if let Some(identity) = &state.identity {
                    file.write_all(format!("{IDENTITY_PREFIX}{identity}\n").as_bytes())
                        .with_context(|| {
                            format!("stamping shipped journal {}", self.path.display())
                        })?;
                }
            }
            state.file = Some(file);
        }
        // Unbuffered, unsynced: the write reaches the page cache, which is what
        // a killed process needs. Only a host crash loses it, and that degrades
        // to the duplicates this journal exists to avoid, never to loss.
        state
            .file
            .as_mut()
            .expect("the journal file was just opened")
            .write_all(format!("{signature} {slot}\n").as_bytes())
            .with_context(|| format!("appending to shipped journal {}", self.path.display()))
    }

    fn purge(&self, state: &mut JournalState) -> anyhow::Result<bool> {
        state.file = None;
        state.written.clear();
        match std::fs::remove_file(&self.path) {
            Ok(()) => Ok(true),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
            // Removal needs directory write permission, truncation only the
            // file's; an entry left behind would resurface on the next restart
            // and suppress another target's transactions.
            Err(remove_error) => match File::create(&self.path) {
                Ok(_) => Ok(true),
                Err(_) => Err(remove_error)
                    .with_context(|| format!("removing shipped journal {}", self.path.display())),
            },
        }
    }

    fn rewrite(&self, state: &mut JournalState, minimum_slot: u64) -> anyhow::Result<()> {
        let (header, entries) = read_journal(&self.path)?;
        let retained = entries
            .iter()
            .filter(|(_, slot)| *slot > minimum_slot)
            .collect::<Vec<_>>();
        if retained.len() == entries.len() {
            return Ok(());
        }

        let temporary_path = temporary_path(&self.path);
        let mut temporary = File::create(&temporary_path).with_context(|| {
            format!(
                "creating temporary shipped journal {}",
                temporary_path.display()
            )
        })?;
        if let Some(header) = header {
            temporary
                .write_all(format!("{IDENTITY_PREFIX}{header}\n").as_bytes())
                .context("writing the compacted shipped journal")?;
        }
        for (signature, slot) in &retained {
            temporary
                .write_all(format!("{signature} {slot}\n").as_bytes())
                .context("writing the compacted shipped journal")?;
        }
        drop(temporary);
        std::fs::rename(&temporary_path, &self.path).with_context(|| {
            format!(
                "renaming temporary shipped journal {} to {}",
                temporary_path.display(),
                self.path.display()
            )
        })?;

        state.file = None;
        state.written = retained.iter().map(|(signature, _)| *signature).collect();
        Ok(())
    }
}

type JournalContents = (Option<String>, Vec<(Signature, u64)>);

fn read_journal(path: &Path) -> anyhow::Result<JournalContents> {
    let raw = match std::fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok((None, Vec::new())),
        Err(error) => {
            return Err(error)
                .with_context(|| format!("reading shipped journal {}", path.display()))
        }
    };
    let mut lines = raw.lines().peekable();
    let header = lines
        .peek()
        .and_then(|line| line.strip_prefix(IDENTITY_PREFIX))
        .map(ToOwned::to_owned);
    if header.is_some() {
        lines.next();
    }
    let mut entries = Vec::new();
    let mut skipped = 0;
    for line in lines {
        match parse_entry(line) {
            Some(entry) => entries.push(entry),
            // A kill mid-write leaves a partial trailing line; dropping it only
            // costs the duplicate suppression for that one transaction.
            None if !line.is_empty() => skipped += 1,
            None => {}
        }
    }
    if skipped > 0 {
        log::warn!(
            "skipped {skipped} unreadable shipped-journal entry(s) in {}",
            path.display()
        );
    }
    Ok((header, entries))
}

fn parse_entry(line: &str) -> Option<(Signature, u64)> {
    let (signature, slot) = line.split_once(' ')?;
    Some((Signature::from_str(signature).ok()?, slot.parse().ok()?))
}

#[cfg(test)]
mod tests;
