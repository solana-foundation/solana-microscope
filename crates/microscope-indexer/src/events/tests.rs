use base64::{engine::general_purpose::STANDARD, Engine as _};
use microscope_programs::p0::{Decoder as FirstProgram, PROGRAM_ID};
use solana_pubkey::Pubkey;

use super::{decode_logs, EventSource};
use crate::test_support::events::{
    child_instruction, metadata, metadata_at_path, subscription_created_payload,
    subscription_created_payload_at, EVENT_CPI_PREFIX,
};

#[test]
fn decodes_generated_event_from_program_logs() {
    let payload = subscription_created_payload();
    let metadata = metadata(vec![
        format!("Program {PROGRAM_ID} invoke [1]"),
        format!("Program data: {}", STANDARD.encode(payload)),
        format!("Program {PROGRAM_ID} success"),
    ]);

    let events = decode_logs::<FirstProgram>(&metadata).events;

    assert_eq!(events.len(), 1);
    assert_eq!(events[0].name, "subscription_created_event");
    assert_eq!(events[0].source, EventSource::Log);
    assert_eq!(events[0].data["created_ts"], 1_700_000_000_i64);
    assert_eq!(
        events[0].data["plan"],
        Pubkey::new_from_array([1; 32]).to_string()
    );
}

#[test]
fn ignores_forged_success_lines_that_would_shift_attribution() {
    let forged = subscription_created_payload_at(9);
    let genuine = subscription_created_payload_at(1_700_000_000);
    let metadata = metadata(vec![
        format!("Program {PROGRAM_ID} invoke [1]"),
        "Program 11111111111111111111111111111111 invoke [2]".to_string(),
        "Program log: Program spoof success".to_string(),
        format!("Program log: forged {}", STANDARD.encode(&forged)),
        "Program 11111111111111111111111111111111 success".to_string(),
        format!("Program data: {}", STANDARD.encode(&genuine)),
        format!("Program {PROGRAM_ID} success"),
    ]);

    let events = decode_logs::<FirstProgram>(&metadata).events;

    assert_eq!(events.len(), 1);
    assert_eq!(events[0].data["created_ts"], 1_700_000_000_i64);
}

#[test]
fn ignores_event_payloads_emitted_on_program_log_lines() {
    let metadata = metadata(vec![
        format!("Program {PROGRAM_ID} invoke [1]"),
        format!(
            "Program log: {}",
            STANDARD.encode(subscription_created_payload())
        ),
        format!("Program {PROGRAM_ID} success"),
    ]);

    assert!(decode_logs::<FirstProgram>(&metadata).events.is_empty());
}

#[test]
fn ignores_event_payloads_emitted_as_return_data() {
    let metadata = metadata(vec![
        format!("Program {PROGRAM_ID} invoke [1]"),
        format!(
            "Program return: {PROGRAM_ID} {}",
            STANDARD.encode(subscription_created_payload())
        ),
        format!("Program {PROGRAM_ID} success"),
    ]);

    assert!(decode_logs::<FirstProgram>(&metadata).events.is_empty());
}

#[test]
fn ignores_forged_invoke_lines_from_a_sibling_instruction() {
    let forged = subscription_created_payload_at(9);
    let genuine = subscription_created_payload_at(1_700_000_000);
    let metadata = metadata_at_path(
        vec![
            "Program AttackerLoggerProgram11111111111111111111 invoke [1]".to_string(),
            "Program log: invoke [1]".to_string(),
            format!("Program log: forged {}", STANDARD.encode(&forged)),
            "Program AttackerLoggerProgram11111111111111111111 success".to_string(),
            format!("Program {PROGRAM_ID} invoke [1]"),
            format!("Program data: {}", STANDARD.encode(&genuine)),
            format!("Program {PROGRAM_ID} success"),
        ],
        vec![1],
    );

    let events = decode_logs::<FirstProgram>(&metadata).events;

    assert_eq!(events.len(), 1);
    assert_eq!(events[0].data["created_ts"], 1_700_000_000_i64);
}

#[test]
fn counts_undecodable_event_payloads_as_rejected() {
    let unknown_discriminator = vec![9_u8; 16];
    let mut truncated = subscription_created_payload();
    truncated.truncate(12);
    let metadata = metadata(vec![
        format!("Program {PROGRAM_ID} invoke [1]"),
        format!("Program data: {}", STANDARD.encode(&unknown_discriminator)),
        format!("Program data: {}", STANDARD.encode(&truncated)),
        format!("Program {PROGRAM_ID} success"),
    ]);

    let decoded = decode_logs::<FirstProgram>(&metadata);

    assert!(decoded.events.is_empty());
    assert_eq!(decoded.rejected, 2);
}

#[test]
fn decodes_events_from_event_self_cpi_children() {
    let event_data = [
        EVENT_CPI_PREFIX.as_slice(),
        subscription_created_payload().as_slice(),
    ]
    .concat();
    let children = carbon_core::instruction::NestedInstructions(vec![
        child_instruction(Pubkey::new_unique(), event_data.clone()),
        child_instruction(PROGRAM_ID, event_data),
    ]);

    let decoded = super::decode_child_events::<FirstProgram>(&children, &PROGRAM_ID);

    assert_eq!(decoded.events.len(), 1);
    assert_eq!(decoded.events[0].name, "subscription_created_event");
    assert_eq!(decoded.events[0].source, EventSource::Cpi);
    assert_eq!(decoded.events[0].data["created_ts"], 1_700_000_000_i64);
    assert_eq!(
        decoded.events[0].data["subscriber"],
        Pubkey::new_from_array([2; 32]).to_string()
    );
}

#[test]
fn ignores_children_that_are_not_events() {
    let children = carbon_core::instruction::NestedInstructions(vec![child_instruction(
        PROGRAM_ID,
        vec![7; 32],
    )]);

    let decoded = super::decode_child_events::<FirstProgram>(&children, &PROGRAM_ID);

    assert!(decoded.events.is_empty());
    assert_eq!(decoded.rejected, 0);
}
