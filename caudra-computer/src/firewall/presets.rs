use serde::Serialize;
use std::sync::LazyLock;

use super::{FirewallError, Mode, PUBLIC_ADDRESSES, Policy, Protocol, Rule, is_host_name};

const HTTP: u16 = 80;
const HTTPS: u16 = 443;
const WEB: &[u16] = &[HTTP, HTTPS];
const GITHUB: &[&str] = &[
    "github.com",
    "api.github.com",
    "codeload.github.com",
    "github.githubassets.com",
    "avatars.githubusercontent.com",
    "objects.githubusercontent.com",
    "raw.githubusercontent.com",
    "release-assets.githubusercontent.com",
];
const DEVELOPMENT: &[&str] = &[
    "registry.npmjs.org",
    "pypi.org",
    "files.pythonhosted.org",
    "index.crates.io",
    "static.crates.io",
    "static.rust-lang.org",
    "proxy.golang.org",
    "sum.golang.org",
];
const UBUNTU: &[&str] = &[
    "archive.ubuntu.com",
    "security.ubuntu.com",
    "ports.ubuntu.com",
];
const KALI: &[&str] = &["kali.download"];
/// The presets that reach a system's package mirrors, each named after its `/etc/os-release` ID.
const PACKAGE_MIRRORS: &[&str] = &["ubuntu", "kali"];
static PRESETS: LazyLock<[Preset; 7]> = LazyLock::new(|| {
    [
        Preset::new("offline", "Offline", 1, Policy::offline()),
        Preset::new("web", "Web browsing", 1, tcp(&[PUBLIC_ADDRESSES], WEB)),
        Preset::new("github", "GitHub", 1, tcp(GITHUB, &[HTTPS])),
        Preset::new("development", "Development", 1, tcp(DEVELOPMENT, &[HTTPS])),
        Preset::new("ubuntu", "Ubuntu updates", 1, tcp(UBUNTU, WEB)),
        Preset::new("kali", "Kali updates", 1, tcp(KALI, WEB)),
        Preset::new("internet", "Internet", 1, Policy::internet()),
    ]
});

#[derive(Debug, Serialize)]
pub struct Preset {
    pub id: &'static str,
    pub name: &'static str,
    pub version: u32,
    pub policy: Policy,
}

impl Preset {
    fn new(id: &'static str, name: &'static str, version: u32, policy: Policy) -> Self {
        Self {
            id,
            name,
            version,
            policy,
        }
    }
}

pub fn presets() -> &'static [Preset] {
    PRESETS.as_slice()
}

/// The first preset of `selection`, `id@version` joined by `+`, that this build does not know.
pub fn unknown_preset(selection: &str) -> Option<&str> {
    selection.split('+').find(|key| {
        !key.split_once('@').is_some_and(|(id, version)| {
            presets()
                .iter()
                .any(|preset| preset.id == id && version == preset.version.to_string())
        })
    })
}

/// The policy an update needs: the package mirrors of the system `/etc/os-release` names `os_id`,
/// if it has a package manager, and HTTPS to those of `hosts` that are host names, since another
/// machine may have sent them.
pub fn update_access(os_id: Option<&str>, hosts: &[String]) -> Option<Policy> {
    let mut policy = match os_id {
        None => Policy::restricted(Vec::new()),
        Some(id) if PACKAGE_MIRRORS.contains(&id) => {
            let preset = presets().iter().find(|preset| preset.id == id)?;
            preset.policy.clone()
        }
        Some(_) => return None,
    };
    let hosts: Vec<&str> = hosts
        .iter()
        .map(String::as_str)
        .filter(|host| is_host_name(host))
        .collect();
    policy.rules.extend(tcp(&hosts, &[HTTPS]).rules);
    Some(policy)
}

fn tcp(destinations: &[&str], ports: &[u16]) -> Policy {
    let mut rules = Vec::new();
    for destination in destinations {
        for &port in ports {
            rules.push(Rule {
                destination: (*destination).to_owned(),
                protocol: Protocol::Tcp,
                port,
                end_port: None,
                subdomains: false,
            });
        }
    }
    Policy::restricted(rules)
}

impl Policy {
    pub fn from_presets(selection: &str) -> Result<Self, FirewallError> {
        let mut selected = Vec::new();
        for key in selection.split('+') {
            let (id, version) = key.split_once('@').ok_or(FirewallError::Preset)?;
            let preset = presets()
                .iter()
                .find(|p| p.id == id && version == p.version.to_string())
                .ok_or(FirewallError::Preset)?;
            if selected.contains(&id) {
                return Err(FirewallError::Combination);
            }
            if preset.policy.mode != Mode::Restricted {
                return if key == selection {
                    Ok(preset.policy.clone())
                } else {
                    Err(FirewallError::Combination)
                };
            }
            selected.push(id);
        }
        let rules = presets()
            .iter()
            .filter(|p| selected.contains(&p.id))
            .flat_map(|p| p.policy.rules.iter().cloned())
            .collect();
        Ok(Self::restricted(rules).normalize()?.policy)
    }
}
