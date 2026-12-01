use std::sync::{Arc, Mutex};
use std::time::Instant;

use async_trait::async_trait;
use carbon_core::datasource::DatasourceDisconnection;
use carbon_core::{
    datasource::{Datasource, DatasourceId, TransactionUpdate, Update, UpdateType},
    error::CarbonResult,
};
use solana_signature::Signature;
use solana_transaction_status::TransactionStatusMeta;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::failover::{Failover, FAILOVER_AFTER};

pub fn transaction_update(signature: Signature, slot: u64) -> Update {
    Update::Transaction(Box::new(TransactionUpdate {
        signature,
        transaction: Default::default(),
        meta: TransactionStatusMeta::default(),
        is_vote: false,
        slot,
        index: None,
        block_time: None,
        block_hash: None,
    }))
}

pub struct StubDatasource {
    pub updates: Vec<(Signature, u64)>,
}

#[async_trait]
impl Datasource for StubDatasource {
    async fn consume(
        &self,
        id: DatasourceId,
        sender: mpsc::Sender<(Update, DatasourceId)>,
        _cancellation_token: CancellationToken,
    ) -> CarbonResult<()> {
        for (signature, slot) in &self.updates {
            let update = transaction_update(*signature, *slot);
            let _ = sender.send((update, id.clone())).await;
        }
        Ok(())
    }

    fn update_types(&self) -> Vec<UpdateType> {
        vec![UpdateType::Transaction]
    }
}

/// Mirrors carbon's yellowstone datasource, which never awaits a full
/// channel.
pub struct TrySendDatasource {
    pub updates: Vec<(Signature, u64)>,
    pub rejected: Arc<Mutex<Vec<Signature>>>,
}

#[async_trait]
impl Datasource for TrySendDatasource {
    async fn consume(
        &self,
        id: DatasourceId,
        sender: mpsc::Sender<(Update, DatasourceId)>,
        _cancellation_token: CancellationToken,
    ) -> CarbonResult<()> {
        for (signature, slot) in &self.updates {
            let update = transaction_update(*signature, *slot);
            if sender.try_send((update, id.clone())).is_err() {
                self.rejected.lock().unwrap().push(*signature);
            }
        }
        Ok(())
    }

    fn update_types(&self) -> Vec<UpdateType> {
        vec![UpdateType::Transaction]
    }
}

pub fn disconnection(missed_slots: u64) -> DatasourceDisconnection {
    DatasourceDisconnection {
        source: "yellowstone-grpc".to_string(),
        disconnect_time: chrono::Utc::now(),
        last_slot_before_disconnect: 100,
        first_slot_after_reconnect: 100 + missed_slots,
        missed_slots,
    }
}

pub fn failover_due(now: Instant) -> Failover {
    let mut failover = Failover::new(2, 0);
    failover.record(0, false, now - FAILOVER_AFTER);
    failover.record(1, true, now - FAILOVER_AFTER);
    failover
}
