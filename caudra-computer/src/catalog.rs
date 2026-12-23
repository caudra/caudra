//! The images a computer can start from: Caudra's own, embedded from `computer-images/`, and the
//! `[computers] images` entries, which replace an image of the same id. An image declares what it
//! offers with `ai.caudra.computer.*` labels, which come from a registry and so are untrusted.

use std::collections::BTreeMap;
use std::env::consts::ARCH;
use std::ops::Not;

use caudra_config::computers::ComputerImageEntry;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::backend;
use crate::firewall::is_host_name;

const BUILTIN_CATALOG: &str = include_str!("../../computer-images/catalog.json");
const CATALOG_VERSION: u32 = 1;
pub const VNC_LABEL: &str = "ai.caudra.computer.vnc";
/// The path of the image's accessibility helper. It runs inside the guest as the image's user,
/// so an image can ship any program there, and its output is guest data Caudra bounds and never
/// trusts.
pub const A11Y_LABEL: &str = "ai.caudra.computer.a11y";
pub const USER_LABEL: &str = "ai.caudra.computer.user";
pub const TITLE_LABEL: &str = "ai.caudra.computer.title";
/// Set to [`WINDOWS_ON`] by an image whose accessibility helper also lists the desktop's windows
/// when run with `--windows`.
pub const WINDOWS_LABEL: &str = "ai.caudra.computer.windows";
pub const WINDOWS_ON: &str = "1";
/// The memory in MiB the image's programs need to run well. A computer with less still starts,
/// with a warning.
pub const MEMORY_LABEL: &str = "ai.caudra.computer.memory";
/// The hosts, separated by spaces, that the image's scripts in `/etc/caudra/upgrade.d` download
/// from. A firewall that blocks them lets them through on TCP port 443 while the computer updates.
/// A script cannot name its own, because any program with root in the computer can add one.
pub const UPDATE_HOSTS_LABEL: &str = "ai.caudra.computer.update-hosts";
const MAX_UPDATE_HOSTS: usize = 16;
const MAX_A11Y_PATH_BYTES: usize = 1024;
/// `useradd` refuses longer names.
const MAX_USER_BYTES: usize = 32;
const MAX_TITLE_CHARS: usize = 80;
/// The default of `[computers] max_memory_mib`.
const MAX_RECOMMENDED_MEMORY_MIB: u32 = 256 * 1024;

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
    /// What its [`MEMORY_LABEL`] says, known before the image is pulled. A computer's own label
    /// wins.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommended_memory_mib: Option<u32>,
    /// An image this build has no digests for, listed only once it is on this machine. A release
    /// publishes it and embeds a catalog that pins it.
    #[serde(default, skip_serializing_if = "Not::not")]
    pub preview: bool,
    /// From `[computers] images`, whose reference the user stands behind.
    #[serde(skip)]
    pub configured: bool,
}

/// Whether a new computer can start from an image.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Availability {
    /// The image is on this machine.
    Local,
    /// A create downloads it.
    Download,
    /// Caudra has not published it for this machine, and no archive was loaded for it.
    Unavailable,
}

impl CatalogImage {
    /// Whether a registry serves the image for this machine. Configured images are always tried.
    pub fn published(&self) -> bool {
        self.configured || self.digest.is_some()
    }

    pub fn availability(&self, local: bool) -> Availability {
        match (local, self.published()) {
            (true, _) => Availability::Local,
            (false, true) => Availability::Download,
            (false, false) => Availability::Unavailable,
        }
    }

    /// Whether a new computer is offered the image, given its `availability`.
    pub fn listed(&self, availability: Availability) -> bool {
        !self.preview || availability == Availability::Local
    }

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
            recommended_memory_mib: None,
            preview: false,
            configured: true,
        }
    }
}

#[derive(Deserialize)]
struct CatalogFile {
    version: u32,
    images: Vec<BuiltinImage>,
}

#[derive(Deserialize)]
struct BuiltinImage {
    #[serde(flatten)]
    image: CatalogImage,
    #[serde(default)]
    manifests: BTreeMap<String, String>,
}

/// What a computer starts from: a catalog image, or any OCI reference.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedImage {
    pub catalog_id: Option<String>,
    /// What a create pulls: a catalog image's reference pinned to its published digest.
    pub reference: String,
    /// The reference without a digest, which an archive loaded for the image is named by.
    pub tag: String,
    /// False for a catalog image not published for this machine.
    pub published: bool,
}

#[derive(Debug, Clone)]
pub struct Catalog {
    images: Vec<CatalogImage>,
}

pub(crate) fn oci_arch(arch: &str) -> &str {
    match arch {
        "aarch64" => "arm64",
        "x86_64" => "amd64",
        other => other,
    }
}

impl Catalog {
    pub fn new(extra: &[ComputerImageEntry]) -> Result<Self, CatalogError> {
        Self::for_arch(extra, ARCH)
    }

    fn for_arch(extra: &[ComputerImageEntry], arch: &str) -> Result<Self, CatalogError> {
        let builtin: CatalogFile = serde_json::from_str(BUILTIN_CATALOG)?;
        if builtin.version != CATALOG_VERSION {
            return Err(CatalogError::Version(builtin.version));
        }
        let platform = oci_arch(arch);
        let mut images = Vec::with_capacity(builtin.images.len() + extra.len());
        for BuiltinImage {
            mut image,
            mut manifests,
        } in builtin.images
        {
            if image.digest.is_some() && image.arch.len() > 1 {
                image.digest = manifests.remove(platform);
            }
            if !image.arch.iter().any(|known| known == platform) {
                image.digest = None;
                image.size_bytes = None;
            }
            images.push(image);
        }
        for entry in extra {
            let image = CatalogImage::from(entry);
            match images.iter_mut().find(|known| known.id == entry.id) {
                Some(known) => *known = image,
                None => images.push(image),
            }
        }
        Ok(Self { images })
    }

    #[cfg(test)]
    pub(crate) fn of(images: Vec<CatalogImage>) -> Self {
        Self { images }
    }

    pub fn images(&self) -> &[CatalogImage] {
        &self.images
    }

    pub fn image(&self, id: &str) -> Option<&CatalogImage> {
        self.images.iter().find(|image| image.id == id)
    }

    /// A catalog id names its image; anything else is taken as an OCI reference.
    pub fn resolve(&self, image: &str) -> ResolvedImage {
        match self.image(image) {
            Some(known) => ResolvedImage {
                catalog_id: Some(known.id.clone()),
                reference: known.pull_reference(),
                tag: known.reference.clone(),
                published: known.published(),
            },
            None => ResolvedImage {
                catalog_id: None,
                reference: image.to_owned(),
                tag: image.to_owned(),
                published: true,
            },
        }
    }

    /// The catalog image an archive holds: the one of the same repository name as one of its
    /// `references`, whatever the registry and tag. A title alone names no image.
    pub fn matching(&self, references: &[String]) -> Option<&CatalogImage> {
        self.images.iter().find(|image| {
            references
                .iter()
                .any(|reference| repository_name(reference) == repository_name(&image.reference))
        })
    }
}

/// The last path segment of `reference`'s repository: `computer-desktop-ubuntu` for
/// `ghcr.io/caudra/computer-desktop-ubuntu:latest`.
pub(crate) fn repository_name(reference: &str) -> &str {
    let repository = reference.split('@').next().unwrap_or(reference);
    let name = repository.rsplit('/').next().unwrap_or(repository);
    name.split(':').next().unwrap_or(name)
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
    #[serde(default, skip_serializing_if = "Not::not")]
    pub windows: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommended_memory_mib: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub update_hosts: Vec<String>,
}

impl ImageCapabilities {
    /// Keeps each label that is well formed and ignores, with a warning, one that is not.
    pub fn from_labels(labels: &BTreeMap<String, String>) -> Self {
        Self {
            vnc_port: label(labels, VNC_LABEL, vnc_port),
            a11y: label(labels, A11Y_LABEL, a11y_path),
            user: label(labels, USER_LABEL, user_name),
            title: label(labels, TITLE_LABEL, title),
            windows: label(labels, WINDOWS_LABEL, windows).is_some(),
            recommended_memory_mib: recommended_memory_mib(labels),
            update_hosts: label(labels, UPDATE_HOSTS_LABEL, update_hosts).unwrap_or_default(),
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

/// What a well-formed [`MEMORY_LABEL`] among `labels` recommends.
pub(crate) fn recommended_memory_mib(labels: &BTreeMap<String, String>) -> Option<u32> {
    label(labels, MEMORY_LABEL, memory_mib)
}

fn memory_mib(value: &str) -> Option<u32> {
    value
        .parse::<u32>()
        .ok()
        .filter(|mib| (1..=MAX_RECOMMENDED_MEMORY_MIB).contains(mib))
}

/// What a computer with `memory_mib` of memory is told when its image recommends more.
pub fn memory_warning(recommended_mib: Option<u32>, memory_mib: u32) -> Option<String> {
    let recommended = recommended_mib.filter(|recommended| memory_mib < *recommended)?;
    Some(format!(
        "Browsers and other large apps may crash with less than {} of memory.",
        backend::memory(recommended)
    ))
}

fn update_hosts(value: &str) -> Option<Vec<String>> {
    let hosts: Vec<String> = value.split_whitespace().map(str::to_owned).collect();
    (hosts.len() <= MAX_UPDATE_HOSTS && hosts.iter().all(|host| is_host_name(host)))
        .then_some(hosts)
}

fn windows(value: &str) -> Option<()> {
    (value == WINDOWS_ON).then_some(())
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
    use std::slice;

    use caudra_config::computers::ComputerImageEntry;
    use test_case::test_case;

    use super::{
        A11Y_LABEL, Availability, Catalog, CatalogImage, ImageCapabilities, MAX_A11Y_PATH_BYTES,
        MAX_RECOMMENDED_MEMORY_MIB, MAX_TITLE_CHARS, MAX_UPDATE_HOSTS, MAX_USER_BYTES,
        MEMORY_LABEL, TITLE_LABEL, UPDATE_HOSTS_LABEL, USER_LABEL, VNC_LABEL, WINDOWS_LABEL,
        memory_warning,
    };

    const DESKTOP_ID: &str = "desktop-ubuntu";
    const DEV_ID: &str = "dev-ubuntu";
    const KALI_DESKTOP_ID: &str = "desktop-kali";
    const KALI_DEV_ID: &str = "dev-kali";
    const MINE_ID: &str = "mine";
    const MINE_REF: &str = "ghcr.io/me/desk:1";
    const DIGEST: &str = "sha256:0123";
    const A11Y: &str = "/usr/local/bin/caudra-a11y";
    const DESKTOP_MEMORY_MIB: u32 = 2048;
    const ODD_MEMORY_MIB: u32 = 1536;
    const LESS_MEMORY_MIB: u32 = 1024;
    const MORE_MEMORY_MIB: u32 = 4096;
    const TWO_GIB_WARNING: &str =
        "Browsers and other large apps may crash with less than 2 GiB of memory.";
    const ODD_WARNING: &str =
        "Browsers and other large apps may crash with less than 1536 MiB of memory.";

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
        assert_eq!(ids, [DESKTOP_ID, DEV_ID, KALI_DESKTOP_ID, KALI_DEV_ID]);
    }

    #[test_case("x86_64", DESKTOP_ID; "desktop_on_amd64")]
    #[test_case("x86_64", DEV_ID; "development_on_amd64")]
    #[test_case("aarch64", DEV_ID; "development_on_arm64")]
    fn a_native_image_downloads_by_digest(arch: &str, id: &str) {
        let catalog = Catalog::for_arch(&[], arch).unwrap();

        let resolved = catalog.resolve(id);

        assert!(resolved.published);
        assert!(resolved.reference.contains("@sha256:"));
    }

    #[test]
    fn multi_platform_pins_match_the_manifest_the_runtime_records() {
        let amd = Catalog::for_arch(&[], "x86_64").unwrap().resolve(DEV_ID);
        let arm = Catalog::for_arch(&[], "aarch64").unwrap().resolve(DEV_ID);
        assert_eq!(amd.tag, arm.tag);
        assert_ne!(amd.reference, arm.reference);
    }

    #[test]
    fn the_staged_arm64_desktop_needs_a_local_archive() {
        let catalog = Catalog::for_arch(&[], "aarch64").unwrap();
        let resolved = catalog.resolve(DESKTOP_ID);
        let image = catalog.matching(slice::from_ref(&resolved.tag)).unwrap();

        assert!(!resolved.published);
        assert_eq!(resolved.reference, resolved.tag);
        assert_eq!(image.id, DESKTOP_ID);
        assert_eq!(image.size_bytes, None);
        assert_eq!(image.availability(false), Availability::Unavailable);
        assert_eq!(image.availability(true), Availability::Local);
        assert!(image.listed(Availability::Unavailable));
    }

    #[test]
    fn a_configured_image_can_replace_a_non_native_pin() {
        let catalog = Catalog::for_arch(&[entry(DESKTOP_ID, MINE_REF)], "aarch64").unwrap();

        let resolved = catalog.resolve(DESKTOP_ID);

        assert!(resolved.published);
        assert_eq!(resolved.reference, MINE_REF);
    }

    #[test]
    fn a_config_entry_replaces_the_image_of_its_id_and_adds_new_ones() {
        let catalog = Catalog::new(&[entry(DEV_ID, MINE_REF), entry(MINE_ID, MINE_REF)]).unwrap();
        let ids: Vec<&str> = catalog
            .images()
            .iter()
            .map(|image| image.id.as_str())
            .collect();
        assert_eq!(
            ids,
            [DESKTOP_ID, DEV_ID, KALI_DESKTOP_ID, KALI_DEV_ID, MINE_ID]
        );
        let dev = catalog.resolve(DEV_ID);
        assert_eq!(dev.reference, MINE_REF);
        assert_eq!(dev.catalog_id.as_deref(), Some(DEV_ID));
    }

    #[test_case(DESKTOP_ID, Some(DESKTOP_MEMORY_MIB); "the_desktop_before_it_is_pulled")]
    #[test_case(DEV_ID, None; "an_image_without_a_recommendation")]
    #[test_case(MINE_ID, None; "a_configured_image")]
    fn the_catalog_recommends_memory_before_a_pull(id: &str, expected: Option<u32>) {
        let catalog = Catalog::new(&[entry(MINE_ID, MINE_REF)]).unwrap();
        let image = catalog
            .images()
            .iter()
            .find(|image| image.id == id)
            .unwrap();

        assert_eq!(image.recommended_memory_mib, expected);
    }

    #[test_case(None, false, false, Availability::Unavailable; "an_unpublished_image_not_loaded")]
    #[test_case(None, false, true, Availability::Local; "an_unpublished_image_loaded_from_an_archive")]
    #[test_case(Some(DIGEST), false, false, Availability::Download; "a_published_image")]
    #[test_case(None, true, false, Availability::Download; "a_configured_image")]
    fn an_image_is_available_when_here_or_published(
        digest: Option<&str>,
        configured: bool,
        local: bool,
        expected: Availability,
    ) {
        let image = CatalogImage {
            digest: digest.map(str::to_owned),
            configured,
            ..CatalogImage::from(&entry(MINE_ID, MINE_REF))
        };

        assert_eq!(image.availability(local), expected);
    }

    #[test_case(false, Availability::Download, true; "a_published_image")]
    #[test_case(true, Availability::Unavailable, false; "a_preview_not_loaded")]
    #[test_case(true, Availability::Local, true; "a_preview_loaded_from_an_archive")]
    fn a_preview_image_is_listed_only_once_here(
        preview: bool,
        availability: Availability,
        expected: bool,
    ) {
        let image = CatalogImage {
            preview,
            ..CatalogImage::from(&entry(MINE_ID, MINE_REF))
        };

        assert_eq!(image.listed(availability), expected);
    }

    #[test_case(&["caudra/computer-desktop-ubuntu:local"], Some(DESKTOP_ID); "same_repository_elsewhere")]
    #[test_case(&["docker.io/me/computer-dev-ubuntu@sha256:0123"], Some(DEV_ID); "same_repository_by_digest")]
    #[test_case(&["me/desk:2"], Some(MINE_ID); "a_configured_image")]
    #[test_case(&["me/other:1"], None; "another_repository_whatever_its_title")]
    fn an_archive_matches_the_catalog_image_it_holds(references: &[&str], expected: Option<&str>) {
        let catalog = Catalog::new(&[entry(MINE_ID, MINE_REF)]).unwrap();
        let references: Vec<String> = references
            .iter()
            .map(|&reference| reference.to_owned())
            .collect();

        let matched = catalog.matching(&references);

        assert_eq!(matched.map(|image| image.id.as_str()), expected);
    }

    #[test]
    fn a_digest_pinned_image_is_tagged_without_its_digest() {
        let image = CatalogImage {
            digest: Some(DIGEST.to_owned()),
            ..CatalogImage::from(&entry(MINE_ID, MINE_REF))
        };

        let resolved = Catalog::of(vec![image]).resolve(MINE_ID);

        assert_eq!(resolved.reference, format!("{MINE_REF}@{DIGEST}"));
        assert_eq!(resolved.tag, MINE_REF);
    }

    #[test]
    fn a_configured_image_resolves_as_published() {
        let catalog = Catalog::new(&[entry(MINE_ID, MINE_REF)]).unwrap();

        assert!(catalog.resolve(MINE_ID).published);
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
        let memory = DESKTOP_MEMORY_MIB.to_string();
        let capabilities = ImageCapabilities::from_labels(&labels(&[
            (VNC_LABEL, "5901"),
            (A11Y_LABEL, A11Y),
            (USER_LABEL, "ubuntu"),
            (TITLE_LABEL, " Ubuntu desktop "),
            (WINDOWS_LABEL, "1"),
            (MEMORY_LABEL, memory.as_str()),
            (UPDATE_HOSTS_LABEL, " registry.npmjs.org  pypi.org "),
            ("org.opencontainers.image.title", "ignored"),
        ]));
        assert_eq!(
            capabilities,
            ImageCapabilities {
                vnc_port: Some(5901),
                a11y: Some(A11Y.to_owned()),
                user: Some("ubuntu".to_owned()),
                title: Some("Ubuntu desktop".to_owned()),
                windows: true,
                recommended_memory_mib: Some(DESKTOP_MEMORY_MIB),
                update_hosts: vec!["registry.npmjs.org".to_owned(), "pypi.org".to_owned()],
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
    #[test_case(WINDOWS_LABEL, "yes"; "windows_not_one")]
    #[test_case(MEMORY_LABEL, "0"; "memory_zero")]
    #[test_case(MEMORY_LABEL, "-2048"; "memory_negative")]
    #[test_case(MEMORY_LABEL, "2GiB"; "memory_with_a_unit")]
    #[test_case(MEMORY_LABEL, "1.5"; "memory_fractional")]
    #[test_case(MEMORY_LABEL, "4294967296"; "memory_past_u32")]
    #[test_case(UPDATE_HOSTS_LABEL, "@public"; "every_public_address")]
    #[test_case(UPDATE_HOSTS_LABEL, "pypi.org 0.0.0.0/0"; "update_network")]
    #[test_case(UPDATE_HOSTS_LABEL, "pypi.org 1.1.1.1"; "update_address")]
    #[test_case(UPDATE_HOSTS_LABEL, "*.pypi.org"; "update_wildcard")]
    #[test_case(UPDATE_HOSTS_LABEL, "https://pypi.org"; "update_url")]
    #[test_case(UPDATE_HOSTS_LABEL, "metadata.internal"; "update_internal_host")]
    fn malformed_labels_are_ignored(key: &str, value: &str) {
        let capabilities = ImageCapabilities::from_labels(&labels(&[(key, value)]));
        assert_eq!(capabilities, ImageCapabilities::default());
    }

    #[test_case(A11Y_LABEL, MAX_A11Y_PATH_BYTES + 1; "helper_path")]
    #[test_case(USER_LABEL, MAX_USER_BYTES + 1; "user")]
    #[test_case(TITLE_LABEL, MAX_TITLE_CHARS + 1; "title")]
    #[test_case(UPDATE_HOSTS_LABEL, MAX_UPDATE_HOSTS + 1; "update_hosts")]
    fn oversized_labels_are_ignored(key: &str, length: usize) {
        let value = match key {
            A11Y_LABEL => format!("/{}", "a".repeat(length - 1)),
            UPDATE_HOSTS_LABEL => "pypi.org ".repeat(length),
            _ => "a".repeat(length),
        };
        let capabilities = ImageCapabilities::from_labels(&labels(&[(key, &value)]));
        assert_eq!(capabilities, ImageCapabilities::default());
    }

    #[test]
    fn a_recommendation_past_the_most_memory_is_ignored() {
        let past = (MAX_RECOMMENDED_MEMORY_MIB + 1).to_string();
        let capabilities = ImageCapabilities::from_labels(&labels(&[(MEMORY_LABEL, &past)]));
        assert_eq!(capabilities, ImageCapabilities::default());
    }

    #[test_case(Some(DESKTOP_MEMORY_MIB), LESS_MEMORY_MIB, Some(TWO_GIB_WARNING); "less_than_recommended")]
    #[test_case(Some(ODD_MEMORY_MIB), LESS_MEMORY_MIB, Some(ODD_WARNING); "a_recommendation_in_mib")]
    #[test_case(Some(DESKTOP_MEMORY_MIB), DESKTOP_MEMORY_MIB, None; "exactly_recommended")]
    #[test_case(Some(DESKTOP_MEMORY_MIB), MORE_MEMORY_MIB, None; "more_than_recommended")]
    #[test_case(None, LESS_MEMORY_MIB, None; "no_recommendation")]
    fn less_memory_than_recommended_is_warned_about(
        recommended: Option<u32>,
        memory: u32,
        expected: Option<&str>,
    ) {
        assert_eq!(memory_warning(recommended, memory).as_deref(), expected);
    }
}
