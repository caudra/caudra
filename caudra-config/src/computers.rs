//! Computers: microVMs `caudra serve` starts from OCI images. `[computers]` sets what a new
//! computer gets when its request names nothing else, how many may run at once, and the images the
//! catalog offers beside Caudra's own.

use std::collections::BTreeSet;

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
const DEFAULT_MAX_CPUS: u32 = 64;
const DEFAULT_MAX_MEMORY_MIB: u32 = 256 * 1024;
const DEFAULT_MAX_DISK_GIB: u32 = 4096;
/// The most CPUs the VM runtime gives a guest.
const GUEST_MAX_CPUS: u32 = u8::MAX as u32;
const MIN_MEMORY_MIB: u32 = 256;
const MIN_DISK_GIB: u32 = 1;
/// How `caudra serve` names a screenshot: this prefix, then 128 random bits in 32 lowercase hex
/// digits, so no session can guess the name of another's.
pub const SCREENSHOT_ID_PREFIX: &str = "shot-";
pub const OBSERVATION_ID_PREFIX: &str = "obs-";
const ID_DIGITS: usize = 32;
/// The largest PNG a screenshot answers with.
pub const MAX_SCREENSHOT_PNG_BYTES: usize = 4 * 1024 * 1024;
/// The largest PNG of the screen around a desktop call's target that its approval card shows.
pub const MAX_PREVIEW_PNG_BYTES: usize = 96 * 1024;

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
        desc = "Memory in MiB a new computer gets when its request names none and its image recommends no more"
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
        desc = "Computers that may run at once on this machine. Caudra refuses to create or start one more until another stops"
    )]
    pub max_running: u32,
    #[config(
        default = DEFAULT_MAX_CPUS,
        min = 1,
        desc = "The most virtual CPUs a computer may have, at most 255"
    )]
    pub max_cpus: u32,
    #[config(
        default = DEFAULT_MAX_MEMORY_MIB,
        min = MIN_MEMORY_MIB,
        desc = "The most memory in MiB a computer may have"
    )]
    pub max_memory_mib: u32,
    #[config(
        default = DEFAULT_MAX_DISK_GIB,
        min = MIN_DISK_GIB,
        desc = "The most disk in GiB a computer may have"
    )]
    pub max_disk_gib: u32,
    #[config(
        default = DEFAULT_IDLE_STOP_MINUTES,
        desc = "Minutes a running computer may sit idle before `caudra serve` or `caudra node` stops it: no terminal open in it, no desktop viewer, and no command, run or agent call. `0` never stops one"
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
        desc = "Images the catalog offers beside Caudra's own, each a `[[computers.images]]` table with `id`, `ref` (an OCI image reference), and optional `title` and `description`"
    )]
    pub images: Vec<ComputerImageEntry>,
    #[config(
        default = BrowserDriver::Auto,
        ty = "string",
        default_doc = "auto",
        desc = "Reserved for driving a computer's desktop. It has no effect yet",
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
        if self.max_cpus > GUEST_MAX_CPUS {
            return invalid("max_cpus", "must be at most 255");
        }
        if self.cpus > self.max_cpus {
            return invalid("cpus", "must be at most `max_cpus`");
        }
        if self.memory_mib > self.max_memory_mib {
            return invalid("memory_mib", "must be at most `max_memory_mib`");
        }
        if self.disk_gib > self.max_disk_gib {
            return invalid("disk_gib", "must be at most `max_disk_gib`");
        }
        let mut ids = BTreeSet::new();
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

/// The name of the screenshot that drew `random`.
pub fn screenshot_id(random: u128) -> String {
    format!("{SCREENSHOT_ID_PREFIX}{random:032x}")
}

/// The name of the desktop observation that drew `random`.
pub fn observation_id(random: u128) -> String {
    format!("{OBSERVATION_ID_PREFIX}{random:032x}")
}

/// Whether `id` is exactly a name [`screenshot_id`] gives, which is safe as a file name.
pub fn is_screenshot_id(id: &str) -> bool {
    is_named(id, SCREENSHOT_ID_PREFIX)
}

/// Whether `id` is exactly a name [`observation_id`] gives, which is safe as a file name.
pub fn is_observation_id(id: &str) -> bool {
    is_named(id, OBSERVATION_ID_PREFIX)
}

fn is_named(id: &str, prefix: &str) -> bool {
    id.strip_prefix(prefix).is_some_and(|random| {
        random.len() == ID_DIGITS
            && random
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    })
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::{
        ComputerNetwork, ComputersConfig, is_observation_id, is_screenshot_id, observation_id,
        screenshot_id,
    };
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
    #[test_case("max_cpus = 8\ncpus = 9", "cpus"; "more_cpus_than_max_cpus")]
    #[test_case("max_cpus = 256", "max_cpus"; "more_cpus_than_a_guest_takes")]
    #[test_case("max_memory_mib = 1024\nmemory_mib = 2048", "memory_mib"; "more_memory_than_max_memory_mib")]
    #[test_case("max_disk_gib = 8\ndisk_gib = 16", "disk_gib"; "more_disk_than_max_disk_gib")]
    #[test_case("[[images]]\nid = \"a\"\nref = \"x\"\n[[images]]\nid = \"a\"\nref = \"y\"\n", "images"; "duplicate_image")]
    fn invalid_values_are_refused(text: &str, expected: &str) {
        match parse(text) {
            Err(ConfigError::Computers { field, .. }) => assert_eq!(field, expected),
            other => panic!("expected a refusal of {expected}, got {other:?}"),
        }
    }

    #[test_case(&screenshot_id(u128::MAX), true ; "a_name_the_server_gives")]
    #[test_case(&screenshot_id(1), true ; "a_small_number_padded")]
    #[test_case("shot-000000000000000000000000000000FF", false ; "uppercase_hex")]
    #[test_case("shot-ff", false ; "too_short")]
    #[test_case("shot-0000000000000000000000000000000ff", false ; "too_long")]
    #[test_case("shot-00000000000000ff-1", false ; "the_old_counted_name")]
    #[test_case("shot-../../00000000000000000000000000", false ; "a_path")]
    #[test_case("png-000000000000000000000000000000ff", false ; "another_prefix")]
    fn only_exact_screenshot_names_are_accepted(id: &str, expected: bool) {
        assert_eq!(is_screenshot_id(id), expected);
    }

    #[test_case(&observation_id(1), true ; "a_name_the_server_gives")]
    #[test_case(&screenshot_id(1), false ; "a_screenshot_name")]
    #[test_case("obs-../../0000000000000000000000000000", false ; "a_path")]
    fn only_exact_observation_names_are_accepted(id: &str, expected: bool) {
        assert_eq!(is_observation_id(id), expected);
    }
}
