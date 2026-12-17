//! The images a computer can start from: Caudra's own, embedded from `computer-images/`, and the
//! `[computers] images` entries, which replace an image of the same id. An image declares what it
//! offers with `ai.caudra.computer.*` labels, which come from a registry and so are untrusted.

use std::collections::BTreeMap;

use caudra_config::computers::ComputerImageEntry;
use serde::{Deserialize, Serialize};
use thiserror::Error;

const BUILTIN_CATALOG: &str = include_str!("../../computer-images/catalog.json");
const CATALOG_VERSION: u32 = 1;
pub const VNC_LABEL: &str = "ai.caudra.computer.vnc";
/// The path of the image's accessibility helper. It runs inside the guest as the image's user,
/// so an image can ship any program there, and its output is guest data Caudra bounds and never
/// trusts.
pub const A11Y_LABEL: &str = "ai.caudra.computer.a11y";
pub const USER_LABEL: &str = "ai.caudra.computer.user";
pub const TITLE_LABEL: &str = "ai.caudra.computer.title";
const MAX_A11Y_PATH_BYTES: usize = 1024;
/// `useradd` refuses longer names.
const MAX_USER_BYTES: usize = 32;
const MAX_TITLE_CHARS: usize = 80;

#[derive(Debug, Error)]
pub enum CatalogError {
    #[error("the built-in image catalog is unreadable: {0}")]
    Unreadable(#[from] serde_json::Error),
    #[error(
        "the built-in image catalog has version {0}, but this build reads version {CATALOG_VERSION}"
    )]
    Version(u32),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogImage {
    pub id: String,
    #[serde(rename = "ref")]
    pub reference: String,
    #[serde(default)]
    pub digest: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub desktop: bool,
    #[serde(default)]
    pub arch: Vec<String>,
    #[serde(default)]
    pub size_bytes: Option<u64>,
}

impl CatalogImage {
    /// The reference to pull, pinned to the published digest when the catalog has one.
    pub fn pull_reference(&self) -> String {
        match &self.digest {
            Some(digest) => format!("{}@{digest}", self.reference),
            None => self.reference.clone(),
        }
    }
}

impl From<&ComputerImageEntry> for CatalogImage {
    fn from(entry: &ComputerImageEntry) -> Self {
        Self {
            id: entry.id.clone(),
            reference: entry.reference.clone(),
            digest: None,
            title: entry.title.clone(),
            description: entry.description.clone(),
            desktop: false,
            arch: Vec::new(),
            size_bytes: None,
        }
    }
}

#[derive(Deserialize)]
struct CatalogFile {
    version: u32,
    images: Vec<CatalogImage>,
}

/// What a computer starts from: a catalog image, or any OCI reference.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedImage {
    pub catalog_id: Option<String>,
    pub reference: String,
}

#[derive(Debug, Clone)]
pub struct Catalog {
    images: Vec<CatalogImage>,
}

impl Catalog {
    pub fn new(extra: &[ComputerImageEntry]) -> Result<Self, CatalogError> {
        let builtin: CatalogFile = serde_json::from_str(BUILTIN_CATALOG)?;
        if builtin.version != CATALOG_VERSION {
            return Err(CatalogError::Version(builtin.version));
        }
        let mut images = builtin.images;
        for entry in extra {
            let image = CatalogImage::from(entry);
            match images.iter_mut().find(|known| known.id == entry.id) {
                Some(known) => *known = image,
                None => images.push(image),
            }
        }
        Ok(Self { images })
    }

    pub fn images(&self) -> &[CatalogImage] {
        &self.images
    }

    /// A catalog id names its image; anything else is taken as an OCI reference.
    pub fn resolve(&self, image: &str) -> ResolvedImage {
        match self.images.iter().find(|known| known.id == image) {
            Some(known) => ResolvedImage {
                catalog_id: Some(known.id.clone()),
                reference: known.pull_reference(),
            },
            None => ResolvedImage {
                catalog_id: None,
                reference: image.to_owned(),
            },
        }
    }
}

/// What an image offers beyond terminals and commands, read from its labels.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageCapabilities {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vnc_port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub a11y: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

impl ImageCapabilities {
    /// Keeps each label that is well formed and ignores, with a warning, one that is not.
    pub fn from_labels(labels: &BTreeMap<String, String>) -> Self {
        Self {
            vnc_port: label(labels, VNC_LABEL, vnc_port),
            a11y: label(labels, A11Y_LABEL, a11y_path),
            user: label(labels, USER_LABEL, user_name),
            title: label(labels, TITLE_LABEL, title),
        }
    }

    pub fn has_desktop(&self) -> bool {
        self.vnc_port.is_some()
    }
}

fn label<T>(
    labels: &BTreeMap<String, String>,
    key: &'static str,
    parse: fn(&str) -> Option<T>,
) -> Option<T> {
    let value = labels.get(key)?;
    let parsed = parse(value);
    if parsed.is_none() {
        tracing::warn!(
            label = key,
            bytes = value.len(),
            "ignoring a malformed image label"
        );
    }
    parsed
}

fn vnc_port(value: &str) -> Option<u16> {
    value.parse::<u16>().ok().filter(|port| *port != 0)
}

fn a11y_path(value: &str) -> Option<String> {
    (value.len() <= MAX_A11Y_PATH_BYTES
        && value.starts_with('/')
        && !value.chars().any(char::is_control))
    .then(|| value.to_owned())
}

fn user_name(value: &str) -> Option<String> {
    let mut chars = value.chars();
    let starts_well = chars
        .next()
        .is_some_and(|first| first.is_ascii_lowercase() || first == '_');
    (starts_well
        && value.len() <= MAX_USER_BYTES
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-'))
    .then(|| value.to_owned())
}

fn title(value: &str) -> Option<String> {
    let value = value.trim();
    (!value.is_empty()
        && value.chars().count() <= MAX_TITLE_CHARS
        && !value.chars().any(char::is_control))
    .then(|| value.to_owned())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use caudra_config::computers::ComputerImageEntry;
    use test_case::test_case;

    use super::{
        A11Y_LABEL, Catalog, ImageCapabilities, MAX_A11Y_PATH_BYTES, MAX_TITLE_CHARS,
        MAX_USER_BYTES, TITLE_LABEL, USER_LABEL, VNC_LABEL,
    };

    const DESKTOP_ID: &str = "desktop-ubuntu";
    const DEV_ID: &str = "dev-ubuntu";
    const MINE_REF: &str = "ghcr.io/me/desk:1";
    const A11Y: &str = "/usr/local/bin/caudra-a11y";

    fn entry(id: &str, reference: &str) -> ComputerImageEntry {
        ComputerImageEntry {
            id: id.to_owned(),
            reference: reference.to_owned(),
            title: Some("Mine".to_owned()),
            description: None,
        }
    }

    fn labels(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect()
    }

    #[test]
    fn the_builtin_catalog_offers_caudras_images() {
        let catalog = Catalog::new(&[]).unwrap();
        let ids: Vec<&str> = catalog
            .images()
            .iter()
            .map(|image| image.id.as_str())
            .collect();
        assert_eq!(ids, [DESKTOP_ID, DEV_ID]);
    }

    #[test]
    fn a_config_entry_replaces_the_image_of_its_id_and_adds_new_ones() {
        let catalog = Catalog::new(&[entry(DEV_ID, MINE_REF), entry("mine", MINE_REF)]).unwrap();
        let ids: Vec<&str> = catalog
            .images()
            .iter()
            .map(|image| image.id.as_str())
            .collect();
        assert_eq!(ids, [DESKTOP_ID, DEV_ID, "mine"]);
        let dev = catalog.resolve(DEV_ID);
        assert_eq!(dev.reference, MINE_REF);
        assert_eq!(dev.catalog_id.as_deref(), Some(DEV_ID));
    }

    #[test_case("ubuntu:24.04"; "docker_hub_name")]
    #[test_case(MINE_REF; "registry_reference")]
    fn an_unknown_image_is_taken_as_a_reference(image: &str) {
        let resolved = Catalog::new(&[]).unwrap().resolve(image);
        assert_eq!(resolved.catalog_id, None);
        assert_eq!(resolved.reference, image);
    }

    #[test]
    fn well_formed_labels_declare_a_desktop() {
        let capabilities = ImageCapabilities::from_labels(&labels(&[
            (VNC_LABEL, "5901"),
            (A11Y_LABEL, A11Y),
            (USER_LABEL, "ubuntu"),
            (TITLE_LABEL, " Ubuntu desktop "),
            ("org.opencontainers.image.title", "ignored"),
        ]));
        assert_eq!(
            capabilities,
            ImageCapabilities {
                vnc_port: Some(5901),
                a11y: Some(A11Y.to_owned()),
                user: Some("ubuntu".to_owned()),
                title: Some("Ubuntu desktop".to_owned()),
            }
        );
        assert!(capabilities.has_desktop());
    }

    #[test_case(VNC_LABEL, "0"; "port_zero")]
    #[test_case(VNC_LABEL, "65536"; "port_out_of_range")]
    #[test_case(VNC_LABEL, "59o1"; "port_not_a_number")]
    #[test_case(A11Y_LABEL, "caudra-a11y"; "relative_helper")]
    #[test_case(A11Y_LABEL, "/bin/a\nb"; "helper_with_newline")]
    #[test_case(USER_LABEL, "Ubuntu"; "uppercase_user")]
    #[test_case(USER_LABEL, "root;rm"; "user_with_punctuation")]
    #[test_case(TITLE_LABEL, "   "; "blank_title")]
    #[test_case(TITLE_LABEL, "a\u{1b}[31mred"; "title_with_escape")]
    fn malformed_labels_are_ignored(key: &str, value: &str) {
        let capabilities = ImageCapabilities::from_labels(&labels(&[(key, value)]));
        assert_eq!(capabilities, ImageCapabilities::default());
    }

    #[test_case(A11Y_LABEL, MAX_A11Y_PATH_BYTES + 1; "helper_path")]
    #[test_case(USER_LABEL, MAX_USER_BYTES + 1; "user")]
    #[test_case(TITLE_LABEL, MAX_TITLE_CHARS + 1; "title")]
    fn oversized_labels_are_ignored(key: &str, length: usize) {
        let value = match key {
            A11Y_LABEL => format!("/{}", "a".repeat(length - 1)),
            _ => "a".repeat(length),
        };
        let capabilities = ImageCapabilities::from_labels(&labels(&[(key, &value)]));
        assert_eq!(capabilities, ImageCapabilities::default());
    }
}
