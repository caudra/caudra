//! Computers: microVMs `caudra serve` starts from OCI images. `[computers]` sets what a new
//! computer gets when its request names nothing else, how many may run at once, when an idle one
//! stops, the images the catalog offers beside Caudra's own, and who drives `computer.run`.

use caudra_config_macro::ConfigSection;
use serde::{Deserialize, Serialize};

use crate::browser::BrowserDriver;
use crate::{ConfigError, ConfigField, ConfigValue, FieldScope, check};

pub const COMPUTERS_TABLE: &str = "computers";
const DEFAULT_CPUS: u32 = 2;
const DEFAULT_MEMORY_MIB: u32 = 4096;
const DEFAULT_DISK_GIB: u32 = 16;
const DEFAULT_MAX_RUNNING: u32 = 4;
const DEFAULT_IDLE_STOP_MINUTES: u32 = 60;
const MAX_CPUS: u32 = 64;
const MIN_MEMORY_MIB: u32 = 256;
const MIN_DISK_GIB: u32 = 1;

/// What a new computer may reach on the network.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComputerNetwork {
    /// The internet, but not this machine's loopback or private networks.
    #[default]
    Public,
    None,
}

/// An image the catalog offers beside Caudra's own, as a `[[computers.images]]` table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComputerImageEntry {
    pub id: String,
    #[serde(rename = "ref")]
    pub reference: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[derive(Deserialize, Serialize, Debug, Clone, PartialEq, Eq, ConfigSection)]
#[serde(default, deny_unknown_fields)]
#[config(section = "computers", scope = "global")]
pub struct ComputersConfig {
    #[config(
        default = DEFAULT_CPUS,
        min = 1,
        desc = "Virtual CPUs a new computer gets when its request names none"
    )]
    pub cpus: u32,
    #[config(
        default = DEFAULT_MEMORY_MIB,
        min = MIN_MEMORY_MIB,
        desc = "Memory in MiB a new computer gets when its request names none"
    )]
    pub memory_mib: u32,
    #[config(
        default = DEFAULT_DISK_GIB,
        min = MIN_DISK_GIB,
        desc = "Size in GiB of a new computer's writable disk when its request names none. Where the file system cannot share blocks between files, each computer's disk is a full copy"
    )]
    pub disk_gib: u32,
    #[config(
        default = DEFAULT_MAX_RUNNING,
        min = 1,
        desc = "Computers that may run at once on this machine. Caudra refuses to start one more until another stops"
    )]
    pub max_running: u32,
    #[config(
        default = DEFAULT_IDLE_STOP_MINUTES,
        desc = "Caudra stops a computer after this many minutes in which no command, terminal, desktop viewer or agent call used it. 0 keeps it running"
    )]
    pub idle_stop_minutes: u32,
    #[config(
        default = ComputerNetwork::Public,
        ty = "string",
        default_doc = "public",
        desc = "What a new computer may reach when its request says nothing: `public` reaches the internet but not this machine or its private networks, `none` reaches nothing",
        choices = ["public", "none"]
    )]
    pub network: ComputerNetwork,
    #[config(
        default = Vec::new(),
        ty = "table",
        default_doc = "[]",
        desc = "Images the catalog offers beside Caudra's own, each a `[[computers.images]]` table with `id`, `ref` (an OCI image reference), and optional `title` and `description`. An image declares a desktop and accessibility support with its `ai.caudra.computer.*` labels"
    )]
    pub images: Vec<ComputerImageEntry>,
    #[config(
        default = BrowserDriver::Auto,
        ty = "string",
        default_doc = "auto",
        desc = "Who drives `computer.run` when the call names no `driver`: `decisions` has the decision engine pick each action, `agent` hands the screen back to the calling agent, and `auto` uses the engine while a decision endpoint is active",
        choices = ["auto", "decisions", "agent"]
    )]
    pub driver: BrowserDriver,
}

impl ComputersConfig {
    pub(crate) fn validated(self) -> Result<Self, ConfigError> {
        self.validate()?;
        let invalid = |field: &'static str, message: &'static str| {
            Err(ConfigError::Computers { field, message })
        };
        if self.cpus > MAX_CPUS {
            return invalid("cpus", "must be at most 64");
        }
        let mut ids = std::collections::BTreeSet::new();
        for image in &self.images {
            if image.id.is_empty() || image.reference.is_empty() {
                return invalid("images", "each entry needs an `id` and a `ref`");
            }
            if !ids.insert(image.id.as_str()) {
                return invalid("images", "names the same `id` twice");
            }
        }
        Ok(self)
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::{ComputerNetwork, ComputersConfig};
    use crate::ConfigError;

    fn parse(text: &str) -> Result<ComputersConfig, ConfigError> {
        toml::from_str::<ComputersConfig>(text)
            .expect("valid TOML")
            .validated()
    }

    #[test]
    fn an_empty_table_takes_every_default() {
        assert_eq!(parse("").unwrap(), ComputersConfig::default());
    }

    #[test]
    fn extra_images_and_network_parse() {
        let config = parse(
            "network = \"none\"\n[[images]]\nid = \"mine\"\nref = \"ghcr.io/me/desk:1\"\ntitle = \"Mine\"\n",
        )
        .unwrap();
        assert_eq!(config.network, ComputerNetwork::None);
        assert_eq!(config.images[0].reference, "ghcr.io/me/desk:1");
    }

    #[test_case("cpus = 0", "cpus"; "no_cpus")]
    #[test_case("memory_mib = 64", "memory_mib"; "too_little_memory")]
    #[test_case("max_running = 0", "max_running"; "none_running")]
    fn values_below_their_minimum_are_refused(text: &str, expected: &str) {
        match parse(text) {
            Err(ConfigError::BelowMinimum { field, .. }) => assert_eq!(field, expected),
            other => panic!("expected a refusal of {expected}, got {other:?}"),
        }
    }

    #[test_case("cpus = 65", "cpus"; "too_many_cpus")]
    #[test_case("[[images]]\nid = \"a\"\nref = \"x\"\n[[images]]\nid = \"a\"\nref = \"y\"\n", "images"; "duplicate_image")]
    fn invalid_values_are_refused(text: &str, expected: &str) {
        match parse(text) {
            Err(ConfigError::Computers { field, .. }) => assert_eq!(field, expected),
            other => panic!("expected a refusal of {expected}, got {other:?}"),
        }
    }
}
