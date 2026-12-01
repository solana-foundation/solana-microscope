use crate::config::{
    AlertRule, Config, MultisigConfig, MultisigVersion, ProgramConfig, SlackMention,
};

pub const IDL: &str = "tests/fixtures/idl.json";

pub fn config(program_id: &str, vault_address: &str, idl_path: &str) -> Config {
    let mut config = crate::test_support::config();
    config.programs = vec![ProgramConfig {
        program_id: program_id.to_string(),
        idl_path: idl_path.to_string(),
    }];
    config.multisigs = vec![MultisigConfig {
        vault_address: vault_address.to_string(),
        state_address: vault_address.to_string(),
        version: MultisigVersion::V4,
    }];
    config
}

pub fn mention(raw: &str) -> Result<SlackMention, toml::de::Error> {
    toml::from_str::<AlertRule>(&format!(
        "name = \"created\"\nseverity = \"warning\"\nchannels = [\"slack\"]\n\
             slack_mention = {raw:?}"
    ))
    .map(|alert| alert.slack_mention.unwrap())
}
