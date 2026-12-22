use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    io::ErrorKind,
    path::{Path, PathBuf},
    str::FromStr,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::Context;
use serde::{Deserialize, Serialize};
use solana_signature::Signature;
use tokio::io::AsyncWriteExt;

use super::signatures::AddressCursor;
use crate::files::temporary_path;

#[derive(Debug)]
pub(super) struct CheckpointMismatch(String);

impl fmt::Display for CheckpointMismatch {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for CheckpointMismatch {}

const CHECKPOINT_SCHEMA_VERSION: u32 = 1;
const CHECKPOINT_WRITE_INTERVAL: Duration = Duration::from_secs(60);
const CHECKPOINT_ACTIVITY_WRITE_INTERVAL: Duration = Duration::from_secs(10);

#[derive(Debug)]
pub(super) struct CheckpointStore {
    path: PathBuf,
    identity: CheckpointIdentity,
    cursor_fallbacks: BTreeMap<String, String>,
    cursor_addresses: Vec<String>,
    replay_window_slots: u64,
    last_write_completed_at: Option<Instant>,
}

#[derive(Debug)]
pub(super) struct CheckpointSnapshot {
    pub(super) cursors: BTreeMap<String, AddressCursor>,
    pub(super) recent_signatures: BTreeMap<Signature, u64>,
    pub(super) quarantined_signatures: BTreeSet<Signature>,
}

#[derive(Debug)]
pub(super) enum CheckpointLoadOutcome {
    Missing,
    Loaded(CheckpointSnapshot),
    Corrupt {
        backup_path: PathBuf,
        reason: String,
    },
}

/// A file `CheckpointStore::load` would quarantine yields `None`, so it
/// cannot reject endpoints and still reaches quarantine.
pub(super) async fn stored_genesis_hash(path: &Path) -> Option<String> {
    let raw = tokio::fs::read(path).await.ok()?;
    serde_json::from_slice::<CheckpointDocument>(&raw)
        .ok()
        .map(|document| document.genesis_hash)
}

impl CheckpointStore {
    pub(super) fn new(
        path: PathBuf,
        genesis_hash: String,
        program_id: String,
        mut addresses: Vec<String>,
        cursor_fallbacks: BTreeMap<String, String>,
        replay_window_slots: u64,
    ) -> Self {
        addresses.sort();
        addresses.dedup();
        let cursor_addresses = addresses
            .iter()
            .chain(cursor_fallbacks.keys())
            .cloned()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        Self {
            path,
            identity: CheckpointIdentity {
                genesis_hash,
                program_id,
                addresses,
            },
            cursor_fallbacks,
            cursor_addresses,
            replay_window_slots,
            last_write_completed_at: None,
        }
    }

    pub(super) async fn quarantined_file_count(&self) -> anyhow::Result<u64> {
        let parent = self
            .path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf();
        let prefix = match self.path.file_name().and_then(|name| name.to_str()) {
            Some(name) => format!("{name}.corrupt-"),
            None => return Ok(0),
        };
        let mut entries = match tokio::fs::read_dir(&parent).await {
            Ok(entries) => entries,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(0),
            Err(error) => {
                return Err(error).with_context(|| {
                    format!("reading RPC checkpoint directory {}", parent.display())
                })
            }
        };
        let mut count = 0;
        while let Some(entry) = entries
            .next_entry()
            .await
            .with_context(|| format!("reading RPC checkpoint directory {}", parent.display()))?
        {
            if entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.starts_with(&prefix))
            {
                count += 1;
            }
        }
        Ok(count)
    }

    pub(super) async fn load(&self) -> anyhow::Result<CheckpointLoadOutcome> {
        let raw = match tokio::fs::read(&self.path).await {
            Ok(raw) => raw,
            Err(error) if error.kind() == ErrorKind::NotFound => {
                return Ok(CheckpointLoadOutcome::Missing)
            }
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("reading RPC checkpoint {}", self.path.display()))
            }
        };
        let document: CheckpointDocument = match serde_json::from_slice(&raw) {
            Ok(document) => document,
            Err(error) => {
                return self
                    .quarantine_corrupt(format!("checkpoint JSON is invalid: {error}"))
                    .await
            }
        };
        self.validate_identity(&document)?;

        let mut stored_cursors = document.cursors;
        for (address, source) in &self.cursor_fallbacks {
            if stored_cursors.contains_key(address) {
                continue;
            }
            if let Some(&scanned_slot) = stored_cursors.get(source) {
                stored_cursors.insert(address.clone(), scanned_slot);
            }
        }
        if stored_cursors.keys().cloned().collect::<Vec<_>>() != self.cursor_addresses {
            return self
                .quarantine_corrupt("checkpoint has incomplete cursor data".to_string())
                .await;
        }

        let recent_signatures = match document
            .recent_signatures
            .into_iter()
            .map(|(encoded, slot)| {
                Signature::from_str(&encoded)
                    .map(|signature| (signature, slot))
                    .with_context(|| format!("checkpoint contains invalid signature {encoded}"))
            })
            .collect::<anyhow::Result<BTreeMap<_, _>>>()
        {
            Ok(signatures) => signatures,
            Err(error) => return self.quarantine_corrupt(format!("{error:#}")).await,
        };
        let cursors = stored_cursors
            .into_iter()
            .map(|(address, scanned_slot)| {
                (
                    address,
                    AddressCursor {
                        scanned_slot: scanned_slot.saturating_sub(self.replay_window_slots),
                    },
                )
            })
            .collect();

        let quarantined_signatures = match document
            .quarantined_signatures
            .into_iter()
            .map(|encoded| {
                Signature::from_str(&encoded).with_context(|| {
                    format!("checkpoint contains invalid quarantined signature {encoded}")
                })
            })
            .collect::<anyhow::Result<BTreeSet<_>>>()
        {
            Ok(signatures) => signatures,
            Err(error) => return self.quarantine_corrupt(format!("{error:#}")).await,
        };

        Ok(CheckpointLoadOutcome::Loaded(CheckpointSnapshot {
            cursors,
            recent_signatures,
            quarantined_signatures,
        }))
    }

    pub(super) async fn save_if_due(
        &mut self,
        cursors: &BTreeMap<String, AddressCursor>,
        recent_signatures: &BTreeMap<Signature, u64>,
        quarantined_signatures: &BTreeSet<Signature>,
        activity: bool,
    ) -> anyhow::Result<bool> {
        // `load` rejects a partial cursor set as corrupt, so writing one before
        // the first poll installs them all quarantines a valid checkpoint.
        if cursors.keys().cloned().collect::<Vec<_>>() != self.cursor_addresses {
            return Ok(false);
        }

        let interval = if activity {
            CHECKPOINT_ACTIVITY_WRITE_INTERVAL
        } else {
            CHECKPOINT_WRITE_INTERVAL
        };
        if self
            .last_write_completed_at
            .is_some_and(|saved| saved.elapsed() < interval)
        {
            return Ok(false);
        }

        let document = CheckpointDocument {
            schema_version: CHECKPOINT_SCHEMA_VERSION,
            genesis_hash: self.identity.genesis_hash.clone(),
            program_id: self.identity.program_id.clone(),
            addresses: self.identity.addresses.clone(),
            cursors: cursors
                .iter()
                .map(|(address, cursor)| (address.clone(), cursor.scanned_slot))
                .collect(),
            recent_signatures: recent_signatures
                .iter()
                .map(|(signature, slot)| (signature.to_string(), *slot))
                .collect(),
            quarantined_signatures: quarantined_signatures
                .iter()
                .map(ToString::to_string)
                .collect(),
        };
        let mut encoded =
            serde_json::to_vec_pretty(&document).context("serializing the RPC checkpoint")?;
        encoded.push(b'\n');

        let parent = self.path.parent().unwrap_or_else(|| Path::new("."));
        tokio::fs::create_dir_all(parent)
            .await
            .with_context(|| format!("creating RPC checkpoint directory {}", parent.display()))?;
        let temporary_path = temporary_path(&self.path);
        let mut temporary = tokio::fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(&temporary_path)
            .await
            .with_context(|| {
                format!(
                    "opening temporary RPC checkpoint {}",
                    temporary_path.display()
                )
            })?;
        temporary
            .write_all(&encoded)
            .await
            .context("writing the RPC checkpoint")?;
        temporary
            .sync_all()
            .await
            .context("syncing the RPC checkpoint")?;
        drop(temporary);
        tokio::fs::rename(&temporary_path, &self.path)
            .await
            .with_context(|| {
                format!(
                    "renaming temporary RPC checkpoint {} to {}",
                    temporary_path.display(),
                    self.path.display()
                )
            })?;
        sync_directory(parent).await?;

        self.last_write_completed_at = Some(Instant::now());
        Ok(true)
    }

    fn validate_identity(&self, document: &CheckpointDocument) -> anyhow::Result<()> {
        let mismatch = |reason: String| Err(CheckpointMismatch(reason).into());
        if document.schema_version != CHECKPOINT_SCHEMA_VERSION {
            return mismatch(format!(
                "RPC checkpoint {} uses schema version {}, expected {}",
                self.path.display(),
                document.schema_version,
                CHECKPOINT_SCHEMA_VERSION
            ));
        }
        if document.genesis_hash != self.identity.genesis_hash {
            return mismatch(format!(
                "RPC checkpoint {} belongs to genesis hash {}, not {}",
                self.path.display(),
                document.genesis_hash,
                self.identity.genesis_hash
            ));
        }
        if document.program_id != self.identity.program_id {
            return mismatch(format!(
                "RPC checkpoint {} belongs to program {}, not {}",
                self.path.display(),
                document.program_id,
                self.identity.program_id
            ));
        }
        if document.addresses != self.identity.addresses {
            return mismatch(format!(
                "RPC checkpoint {} monitors different addresses; remove it before changing the deployment target",
                self.path.display()
            ));
        }
        Ok(())
    }

    async fn quarantine_corrupt(&self, reason: String) -> anyhow::Result<CheckpointLoadOutcome> {
        let backup_path = corrupt_path(&self.path);
        tokio::fs::rename(&self.path, &backup_path)
            .await
            .with_context(|| {
                format!(
                    "moving corrupt RPC checkpoint {} to {}",
                    self.path.display(),
                    backup_path.display()
                )
            })?;
        sync_directory(self.path.parent().unwrap_or_else(|| Path::new("."))).await?;
        Ok(CheckpointLoadOutcome::Corrupt {
            backup_path,
            reason,
        })
    }
}

#[derive(Debug)]
struct CheckpointIdentity {
    genesis_hash: String,
    program_id: String,
    addresses: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CheckpointDocument {
    schema_version: u32,
    genesis_hash: String,
    program_id: String,
    addresses: Vec<String>,
    cursors: BTreeMap<String, u64>,
    #[serde(default)]
    recent_signatures: BTreeMap<String, u64>,
    #[serde(default)]
    quarantined_signatures: BTreeSet<String>,
}

async fn sync_directory(path: &Path) -> anyhow::Result<()> {
    let path = path.to_path_buf();
    tokio::task::spawn_blocking(move || std::fs::File::open(path)?.sync_all())
        .await
        .context("joining the RPC checkpoint directory sync")?
        .context("syncing the RPC checkpoint directory")
}

fn corrupt_path(path: &Path) -> PathBuf {
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock predates the unix epoch")
        .as_nanos();
    let mut file_name = path
        .file_name()
        .expect("the RPC checkpoint path must include a file name")
        .to_os_string();
    file_name.push(format!(".corrupt-{timestamp}"));
    path.with_file_name(file_name)
}

#[cfg(test)]
mod tests;
