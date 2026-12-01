use std::str::FromStr;

use carbon_core::datasource::Update;
use solana_client::{
    client_error::ClientErrorKind,
    rpc_request::{RpcError, RpcResponseErrorData},
};
use solana_signature::Signature;
use solana_transaction_status::EncodedConfirmedTransactionWithStatusMeta;

use crate::backfill::transaction_update;

pub const FIXTURES: &[(&str, &str)] = &[
    (
        include_str!("../../tests/fixtures/squads_v4_vault_execute.json"),
        "DTJvwK9o6DjaUZs5NF598Qbhk89uahfXyorkXUWhhr8iH5x3QHbQAGum97LEUqzC7LiJ8FYeK19P2vJMKVo74DS",
    ),
    (
        include_str!("../../tests/fixtures/squads_v4_vault_execute_jul9.json"),
        "2KMkE4KfmvHRyd975JLqhrnGyhGVKLRUpR1HVPsran6XkCmhQ5XST99p5coFkCwNrPRrodLD1CGtL7XT6yjJQEX6",
    ),
];

pub struct FixtureDatasource;

#[async_trait::async_trait]
impl carbon_core::datasource::Datasource for FixtureDatasource {
    async fn consume(
        &self,
        id: carbon_core::datasource::DatasourceId,
        sender: tokio::sync::mpsc::Sender<(Update, carbon_core::datasource::DatasourceId)>,
        _cancellation_token: tokio_util::sync::CancellationToken,
    ) -> carbon_core::error::CarbonResult<()> {
        for (fixture, signature) in FIXTURES {
            let fetched: EncodedConfirmedTransactionWithStatusMeta =
                serde_json::from_str(fixture).expect("fixture deserializes");
            let signature = Signature::from_str(signature).unwrap();
            let update = transaction_update(signature, fetched).expect("fixture converts");
            sender
                .send((update, id.clone()))
                .await
                .expect("update queues");
        }
        Ok(())
    }

    fn update_types(&self) -> Vec<carbon_core::datasource::UpdateType> {
        vec![carbon_core::datasource::UpdateType::Transaction]
    }
}

pub struct CaptureLogger(pub std::sync::Mutex<Vec<String>>);

impl log::Log for CaptureLogger {
    fn enabled(&self, _metadata: &log::Metadata) -> bool {
        true
    }

    fn log(&self, record: &log::Record) {
        if record.target().starts_with("microscope::") {
            self.0.lock().unwrap().push(record.args().to_string());
        }
    }

    fn flush(&self) {}
}

pub static CAPTURED: CaptureLogger = CaptureLogger(std::sync::Mutex::new(Vec::new()));

pub fn rpc_response_error(code: i64) -> ClientErrorKind {
    ClientErrorKind::RpcError(RpcError::RpcResponseError {
        code,
        message: "server error".to_string(),
        data: RpcResponseErrorData::Empty,
    })
}
