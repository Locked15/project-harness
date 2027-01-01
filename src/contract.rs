//! Compatibility of the connector-facing API, independent of package versions.
//! Capabilities describe implementations, never the caller's authority to act.
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

pub const PACKAGE_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Contract {
    pub major: u16,
    pub minor: u16,
    pub features: BTreeSet<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Requirements<'a> {
    pub major: u16,
    pub min_minor: u16,
    pub required: &'a [&'a str],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Incompatible<'a> {
    Major,
    Minor,
    Missing(&'a str),
}

pub fn current() -> Contract {
    let mut features: BTreeSet<_> = [
        "checks.approach",
        "dialogue.adapter",
        "memory.checkpoints",
        "social.observations",
        "tools.scoped",
        "models.litellm",
        "models.mock",
    ]
    .into_iter()
    .map(String::from)
    .collect();
    if cfg!(feature = "microphone") {
        features.insert("audio.capture".into());
    }
    Contract {
        major: 1,
        minor: 1,
        features,
    }
}

impl Contract {
    pub fn check<'a>(&self, needs: Requirements<'a>) -> Result<(), Incompatible<'a>> {
        if self.major != needs.major {
            return Err(Incompatible::Major);
        }
        if self.minor < needs.min_minor {
            return Err(Incompatible::Minor);
        }
        for &feature in needs.required {
            if !self.features.contains(feature) {
                return Err(Incompatible::Missing(feature));
            }
        }
        Ok(())
    }
}
