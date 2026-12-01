use std::sync::Arc;

use carbon_core::{
    datasource::Update,
    instruction::{NestedInstruction, NestedInstructions},
    transaction::TransactionMetadata,
    transformers::extract_instructions_with_metadata,
};

pub fn redelivered_instruction() -> NestedInstruction {
    let (signature, fetched) = crate::test_support::squads_v4_vault_execute();
    let Update::Transaction(update) = crate::backfill::transaction_update(signature, fetched)
        .expect("fixture converts to an update")
    else {
        panic!("expected a transaction update");
    };
    let metadata: Arc<TransactionMetadata> =
        Arc::new((*update.clone()).try_into().expect("metadata converts"));
    let (metadata, instruction) = extract_instructions_with_metadata(&metadata, &update)
        .expect("instructions extract")
        .into_iter()
        .next()
        .expect("the fixture carries instructions");

    NestedInstruction {
        metadata,
        instruction,
        inner_instructions: NestedInstructions::default(),
    }
}

pub struct CancellingDatasource;

#[async_trait::async_trait]
impl carbon_core::datasource::Datasource for CancellingDatasource {
    async fn consume(
        &self,
        _id: carbon_core::datasource::DatasourceId,
        _sender: tokio::sync::mpsc::Sender<(
            carbon_core::datasource::Update,
            carbon_core::datasource::DatasourceId,
        )>,
        cancellation_token: tokio_util::sync::CancellationToken,
    ) -> carbon_core::error::CarbonResult<()> {
        cancellation_token.cancel();
        Ok(())
    }

    fn update_types(&self) -> Vec<carbon_core::datasource::UpdateType> {
        vec![carbon_core::datasource::UpdateType::Transaction]
    }
}
