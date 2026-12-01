pub(crate) mod common;
mod smart_account;
mod v3;
mod v4;
mod verification;

pub use smart_account::SmartAccountProcessor;
pub use v3::SquadsV3Processor;
pub use v4::SquadsV4Processor;
pub use verification::{verify, VerifiedMultisig};

use crate::config::MultisigVersion;

pub(crate) fn action_names(version: MultisigVersion) -> &'static [&'static str] {
    match version {
        MultisigVersion::V3 => v3::ACTIONS,
        MultisigVersion::V4 => v4::ACTIONS,
        MultisigVersion::V5 => smart_account::ACTIONS,
    }
}

#[cfg(test)]
mod tests;
