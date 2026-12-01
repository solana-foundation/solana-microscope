use carbon_squads_v4_decoder::{
    instructions::{
        ProposalActivate, ProposalActivateInstructionAccounts, SquadsMultisigProgramInstruction,
    },
    PROGRAM_ID,
};

use super::to_log_data;

/// Uses a pinned Squads decoder rather than the deployment's own, which is
/// generated from whichever IDL the operator configured and declares no
/// instruction this test could name.
#[test]
fn serializes_generated_instruction_to_structured_data() {
    let instruction = SquadsMultisigProgramInstruction::ProposalActivate {
        program_id: PROGRAM_ID,
        data: ProposalActivate {},
        accounts: ProposalActivateInstructionAccounts {
            multisig: PROGRAM_ID,
            member: PROGRAM_ID,
            proposal: PROGRAM_ID,
            remaining: Vec::new(),
        },
    };

    let instruction = to_log_data(&instruction).expect("instruction serializes");

    let program_id = serde_json::to_value(PROGRAM_ID).expect("pubkey serializes");

    assert_eq!(instruction.name, "proposal_activate");
    assert!(instruction.data.get("type").is_none());
    assert_eq!(instruction.data["data"], serde_json::json!({}));
    assert_eq!(instruction.data["program_id"], program_id);
    assert_eq!(instruction.data["accounts"]["multisig"], program_id);
}
