//! Display facts about the owning Machine.
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct MachineFactsUnavailable;

/// Presentation facts from the connected owning server. They grant no host maintenance authority.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MachineFacts {
    #[serde(deserialize_with = "deserialize_core_fact")]
    pub machine: String,
    #[serde(deserialize_with = "deserialize_core_fact")]
    pub operating_system: String,
    #[serde(deserialize_with = "deserialize_core_fact")]
    pub version: String,
}

fn deserialize_core_fact<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<String, D::Error> {
    let value = String::deserialize(deserializer)?;
    MachineFacts::bounded(&value)
        .map_err(|_| serde::de::Error::custom("server fact is unavailable"))
}

impl MachineFacts {
    /// Removes control and invisible formatting characters and bounds each field to 256 bytes.
    /// A missing display value is a typed failure, never a guessed client-side fact.
    pub fn new(
        machine: &str,
        operating_system: &str,
        version: &str,
    ) -> Result<Self, MachineFactsUnavailable> {
        Ok(Self {
            machine: Self::bounded(machine)?,
            operating_system: Self::bounded(operating_system)?,
            version: Self::bounded(version)?,
        })
    }

    fn bounded(value: &str) -> Result<String, MachineFactsUnavailable> {
        let mut value = crate::pane::metadata::sanitize(value, 256);
        let mut end = value.len().min(256);
        while !value.is_char_boundary(end) {
            end -= 1;
        }
        value.truncate(end);
        let value = value.trim().to_owned();
        if value.is_empty() {
            return Err(MachineFactsUnavailable);
        }
        Ok(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn machine_facts_sanitize_and_bound_display_values_without_splitting_utf8() {
        let facts = MachineFacts::new(
            &format!(" \u{202e}{}\u{1b}", "界".repeat(100)),
            "\u{2066}Linux\u{2069}",
            "\t0.1.0\n",
        )
        .unwrap();
        assert_eq!(facts.machine, "界".repeat(85));
        assert_eq!(facts.operating_system, "Linux");
        assert_eq!(facts.version, "0.1.0");
    }

    #[test]
    fn machine_facts_refuse_empty_metadata_instead_of_inventing_values() {
        assert_eq!(
            MachineFacts::new("\u{202e}\u{1b} ", "Linux", "0.1.0"),
            Err(MachineFactsUnavailable)
        );
        assert_eq!(
            MachineFacts::new("server", "Linux", " \n"),
            Err(MachineFactsUnavailable)
        );
    }

    #[test]
    fn machine_facts_apply_display_bounds_to_values_received_over_the_protocol() {
        let facts: MachineFacts = serde_json::from_value(serde_json::json!({
            "machine": format!("\u{202e}{}", "界".repeat(100)),
            "operating_system": "\u{2066}Linux\u{2069}",
            "version": "\t0.1.0\n",
        }))
        .unwrap();
        assert_eq!(facts.machine, "界".repeat(85));
        assert_eq!(facts.operating_system, "Linux");
        assert_eq!(facts.version, "0.1.0");
    }
}
