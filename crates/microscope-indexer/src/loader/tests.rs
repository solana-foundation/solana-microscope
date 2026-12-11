use std::{str::FromStr, sync::Arc};

use carbon_core::{
    datasource::{Datasource, DatasourceId, Update, UpdateType},
    instruction::InstructionDecoder,
    pipeline::{Pipeline, ShutdownStrategy},
    transaction::TransactionMetadata,
    transformers::extract_instructions_with_metadata,
};
use carbon_loader_v3_program_decoder::{
    instructions::{
        Close, CloseInstructionAccounts, ExtendProgram, ExtendProgramInstructionAccounts,
        SetAuthority, SetAuthorityChecked, SetAuthorityCheckedInstructionAccounts,
        SetAuthorityInstructionAccounts, Upgrade, UpgradeInstructionAccounts, Write,
        WriteInstructionAccounts,
    },
    LoaderV3ProgramDecoder,
};
use solana_signature::Signature;
use solana_transaction_status::EncodedConfirmedTransactionWithStatusMeta;

use super::*;
use crate::test_support::{
    backfill::{CAPTURED, FIXTURES},
    signature,
};

/// carbon-cli takes the IDL's address over `--program-id`, and a decoder built
/// for another address ignores every real loader instruction.
#[test]
fn the_generated_decoder_targets_the_deployed_loader() {
    assert_eq!(
        LOADER_ID.to_string(),
        "BPFLoaderUpgradeab1e11111111111111111111111"
    );
}

#[derive(Clone, Copy, Debug)]
enum Target {
    MonitoredProgram,
    OtherProgram,
    Buffer,
}

#[derive(Clone, Copy, Debug)]
enum Kind {
    Upgrade,
    SetAuthority,
    SetAuthorityToNone,
    SetAuthorityChecked,
    Close,
    Write,
    ExtendProgram,
}

struct TargetAccounts {
    account: Pubkey,
    program: Pubkey,
}

struct Accounts {
    monitored: Pubkey,
    other: Pubkey,
    buffer: Pubkey,
    authority: Pubkey,
    new_authority: Pubkey,
    recipient: Pubkey,
}

impl Accounts {
    fn new() -> Self {
        Self {
            monitored: Pubkey::new_unique(),
            other: Pubkey::new_unique(),
            buffer: Pubkey::new_unique(),
            authority: Pubkey::new_unique(),
            new_authority: Pubkey::new_unique(),
            recipient: Pubkey::new_unique(),
        }
    }

    fn programs(&self) -> HashMap<Pubkey, Pubkey> {
        HashMap::from([(programdata_address(&self.monitored), self.monitored)])
    }

    fn target(&self, target: Target) -> TargetAccounts {
        let program = |program: Pubkey| TargetAccounts {
            account: programdata_address(&program),
            program,
        };
        match target {
            Target::MonitoredProgram => program(self.monitored),
            Target::OtherProgram => program(self.other),
            Target::Buffer => TargetAccounts {
                account: self.buffer,
                program: Pubkey::new_unique(),
            },
        }
    }

    /// The accounts a record of `kind` on the monitored program must carry.
    fn recorded(&self, kind: Kind) -> ChangeAccounts {
        let authority = Some(self.authority);
        match kind {
            Kind::Upgrade => ChangeAccounts {
                authority,
                buffer: Some(self.buffer),
                spill: Some(self.recipient),
                ..ChangeAccounts::default()
            },
            Kind::SetAuthority | Kind::SetAuthorityChecked => ChangeAccounts {
                authority,
                new_authority: Some(self.new_authority),
                ..ChangeAccounts::default()
            },
            Kind::SetAuthorityToNone => ChangeAccounts {
                authority,
                ..ChangeAccounts::default()
            },
            Kind::Close => ChangeAccounts {
                authority,
                recipient: Some(self.recipient),
                ..ChangeAccounts::default()
            },
            Kind::Write | Kind::ExtendProgram => ChangeAccounts::default(),
        }
    }

    fn instruction(&self, kind: Kind, target: Target) -> LoaderV3ProgramInstruction {
        let TargetAccounts { account, program } = self.target(target);
        let program_id = LOADER_ID;
        match kind {
            Kind::Upgrade => LoaderV3ProgramInstruction::Upgrade {
                program_id,
                data: Upgrade {},
                accounts: UpgradeInstructionAccounts {
                    program_data_account: account,
                    program_account: program,
                    buffer_account: self.buffer,
                    spill_account: self.recipient,
                    rent_sysvar: Pubkey::new_unique(),
                    clock_sysvar: Pubkey::new_unique(),
                    authority: self.authority,
                    remaining: vec![],
                },
            },
            Kind::SetAuthority | Kind::SetAuthorityToNone => {
                LoaderV3ProgramInstruction::SetAuthority {
                    program_id,
                    data: SetAuthority {},
                    accounts: SetAuthorityInstructionAccounts {
                        buffer_or_program_data_account: account,
                        current_authority: self.authority,
                        new_authority: matches!(kind, Kind::SetAuthority)
                            .then_some(self.new_authority),
                        remaining: vec![],
                    },
                }
            }
            Kind::SetAuthorityChecked => LoaderV3ProgramInstruction::SetAuthorityChecked {
                program_id,
                data: SetAuthorityChecked {},
                accounts: SetAuthorityCheckedInstructionAccounts {
                    buffer_or_program_data_account: account,
                    current_authority: self.authority,
                    new_authority: self.new_authority,
                    remaining: vec![],
                },
            },
            Kind::Close => LoaderV3ProgramInstruction::Close {
                program_id,
                data: Close {},
                accounts: CloseInstructionAccounts {
                    buffer_or_program_data_account: account,
                    destination_account: self.recipient,
                    authority: Some(self.authority),
                    program_account: (!matches!(target, Target::Buffer)).then_some(program),
                    remaining: vec![],
                },
            },
            Kind::Write => LoaderV3ProgramInstruction::Write {
                program_id,
                data: Write {
                    offset: 0,
                    bytes: vec![1, 2, 3],
                },
                accounts: WriteInstructionAccounts {
                    buffer_account: account,
                    buffer_authority: self.authority,
                    remaining: vec![],
                },
            },
            Kind::ExtendProgram => LoaderV3ProgramInstruction::ExtendProgram {
                program_id,
                data: ExtendProgram {
                    additional_bytes: 1_024,
                },
                accounts: ExtendProgramInstructionAccounts {
                    program_data_account: account,
                    program_account: program,
                    system_program: None,
                    payer: Some(self.authority),
                    remaining: vec![],
                },
            },
        }
    }
}

#[test]
fn matches_only_changes_to_a_monitored_program() {
    use Kind::*;
    use Target::*;

    let cases = [
        (Upgrade, MonitoredProgram, Some(Action::ProgramUpgraded)),
        (Upgrade, OtherProgram, None),
        (
            SetAuthority,
            MonitoredProgram,
            Some(Action::UpgradeAuthorityChanged),
        ),
        (SetAuthority, OtherProgram, None),
        (SetAuthority, Buffer, None),
        (
            SetAuthorityToNone,
            MonitoredProgram,
            Some(Action::ProgramMadeImmutable),
        ),
        (SetAuthorityToNone, OtherProgram, None),
        (SetAuthorityToNone, Buffer, None),
        (
            SetAuthorityChecked,
            MonitoredProgram,
            Some(Action::UpgradeAuthorityChanged),
        ),
        (SetAuthorityChecked, OtherProgram, None),
        (SetAuthorityChecked, Buffer, None),
        (Close, MonitoredProgram, Some(Action::ProgramClosed)),
        (Close, OtherProgram, None),
        (Close, Buffer, None),
        (Write, Buffer, None),
        (ExtendProgram, MonitoredProgram, None),
    ];

    for (kind, target, expected) in cases {
        let accounts = Accounts::new();
        let matched = program_change(&accounts.instruction(kind, target), &accounts.programs());
        assert_eq!(
            matched.as_ref().map(|matched| matched.change.action()),
            expected,
            "{kind:?} on {target:?}"
        );
        if let Some(matched) = matched {
            assert_eq!(matched.program_id, accounts.monitored);
            assert_eq!(
                matched.programdata,
                programdata_address(&accounts.monitored)
            );
            assert_eq!(
                matched.change.accounts(),
                accounts.recorded(kind),
                "{kind:?} on {target:?}"
            );
        }
    }
}

#[test]
fn accepts_an_upgrade_with_a_trailing_flag_byte() {
    for data in [vec![3, 0, 0, 0], vec![3, 0, 0, 0, 1]] {
        let instruction = solana_instruction::Instruction {
            program_id: LOADER_ID,
            accounts: (0..7)
                .map(|_| solana_instruction::AccountMeta::new(Pubkey::new_unique(), false))
                .collect(),
            data,
        };
        assert!(matches!(
            LoaderV3ProgramDecoder.decode_instruction(&instruction),
            Some(LoaderV3ProgramInstruction::Upgrade { .. })
        ));
    }
}

const SQUADS_UPGRADE: usize = 0;
const SQUADS_SET_AUTHORITY: usize = 1;

fn fixture(index: usize) -> (Signature, EncodedConfirmedTransactionWithStatusMeta) {
    let (json, signature) = FIXTURES[index];
    (
        Signature::from_str(signature).unwrap(),
        serde_json::from_str(json).unwrap(),
    )
}

fn loader_instructions(index: usize) -> Vec<(u32, LoaderV3ProgramInstruction)> {
    let (signature, fetched) = fixture(index);
    let Some(Update::Transaction(update)) = crate::backfill::transaction_update(signature, fetched)
    else {
        panic!("fixture converts to a transaction update");
    };
    let metadata: Arc<TransactionMetadata> = Arc::new((*update.clone()).try_into().unwrap());
    extract_instructions_with_metadata(&metadata, &update)
        .unwrap()
        .into_iter()
        .filter(|(_, instruction)| instruction.program_id == LOADER_ID)
        .map(|(metadata, instruction)| {
            let decoded = LoaderV3ProgramDecoder
                .decode_instruction(&instruction)
                .expect("the loader decoder decodes a mainnet loader instruction");
            (metadata.stack_height, decoded)
        })
        .collect()
}

#[test]
fn matches_a_squads_authority_change_by_programdata() {
    let instructions = loader_instructions(SQUADS_SET_AUTHORITY);
    let [(stack_height, instruction)] = instructions.as_slice() else {
        panic!("expected one loader instruction, got {instructions:?}");
    };
    let LoaderV3ProgramInstruction::SetAuthority { accounts, .. } = instruction else {
        panic!("expected SetAuthority, got {instruction:?}");
    };
    assert_eq!(*stack_height, 2);

    let program_id = Pubkey::new_unique();
    let monitored = HashMap::from([(accounts.buffer_or_program_data_account, program_id)]);
    let matched = program_change(instruction, &monitored).unwrap();
    assert_eq!(matched.change.action(), Action::UpgradeAuthorityChanged);
    assert_eq!(matched.program_id, program_id);

    let unrelated = Pubkey::new_unique();
    let elsewhere = HashMap::from([(programdata_address(&unrelated), unrelated)]);
    assert_eq!(program_change(instruction, &elsewhere), None);
}

struct Transactions(Vec<(Signature, EncodedConfirmedTransactionWithStatusMeta)>);

#[async_trait::async_trait]
impl Datasource for Transactions {
    async fn consume(
        &self,
        id: DatasourceId,
        sender: tokio::sync::mpsc::Sender<(Update, DatasourceId)>,
        _cancellation_token: tokio_util::sync::CancellationToken,
    ) -> CarbonResult<()> {
        for (signature, fetched) in self.0.clone() {
            let update = crate::backfill::transaction_update(signature, fetched).unwrap();
            sender.send((update, id.clone())).await.unwrap();
        }
        Ok(())
    }

    fn update_types(&self) -> Vec<UpdateType> {
        vec![UpdateType::Transaction]
    }
}

fn failed(
    fetched: EncodedConfirmedTransactionWithStatusMeta,
) -> EncodedConfirmedTransactionWithStatusMeta {
    let mut value = serde_json::to_value(&fetched).unwrap();
    let error = serde_json::json!({ "InstructionError": [3, "InvalidAccountData"] });
    value["meta"]["err"] = error.clone();
    value["meta"]["status"] = serde_json::json!({ "Err": error });
    serde_json::from_value(value).unwrap()
}

#[tokio::test]
async fn records_a_squads_upgrade_of_a_monitored_program() {
    let _ = log::set_logger(&CAPTURED);
    log::set_max_level(log::LevelFilter::Info);
    let instructions = loader_instructions(SQUADS_UPGRADE);
    let [(_, LoaderV3ProgramInstruction::Upgrade { accounts, .. })] = instructions.as_slice()
    else {
        panic!("the first fixture is a single loader upgrade");
    };
    let upgraded = accounts.clone();
    assert_eq!(
        programdata_address(&upgraded.program_account),
        upgraded.program_data_account
    );

    let (succeeded, fetched) = fixture(SQUADS_UPGRADE);
    let failed_copy = signature(39);
    let builder = Pipeline::builder().datasource(Transactions(vec![
        (succeeded, fetched.clone()),
        // Yellowstone and the RPC poller can both deliver one transaction.
        (succeeded, fetched.clone()),
        (failed_copy, failed(fetched)),
    ]));
    crate::with_instruction_pipes(
        builder,
        &[upgraded.program_account, Pubkey::new_unique()],
        &[],
    )
    .shutdown_strategy(ShutdownStrategy::ProcessPending)
    .build()
    .unwrap()
    .run()
    .await
    .unwrap();

    let records = CAPTURED
        .0
        .lock()
        .unwrap()
        .iter()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .filter(|record| record["kind"] == "program_upgrade")
        .collect::<Vec<_>>();
    let record_for = |signature: Signature| {
        let matching = records
            .iter()
            .filter(|record| record["signature"] == signature.to_string())
            .collect::<Vec<_>>();
        assert_eq!(matching.len(), 1, "{records:?}");
        matching[0].clone()
    };

    let record = record_for(succeeded);
    assert_eq!(record["action"], "program_upgraded");
    assert_eq!(record["instruction"], "upgrade");
    assert_eq!(record["program_id"], upgraded.program_account.to_string());
    assert_eq!(
        record["programdata_address"],
        upgraded.program_data_account.to_string()
    );
    assert_eq!(record["authority"], upgraded.authority.to_string());
    assert_eq!(record["buffer"], upgraded.buffer_account.to_string());
    assert_eq!(record["spill"], upgraded.spill_account.to_string());
    assert!(record["new_authority"].is_null());
    assert!(record["recipient"].is_null());
    assert_eq!(record["instruction_path"], "3.0");
    assert_eq!(record["stack_height"], 2);
    assert_eq!(record["failed"], false);

    assert_eq!(record_for(failed_copy)["failed"], true);
}
