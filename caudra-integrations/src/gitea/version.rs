//! Which product a server runs and at which version, and what that version
//! offers. A connection's answer is kept once its probe or first call read
//! it, as a server's version changes only when it is upgraded.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex, PoisonError};

use super::Flavor;
use super::api::Api;
use crate::IntegrationError;
use crate::connection::Connection;

const RELEASE_SEPARATOR: char = '.';
const SUFFIX_MARKS: [char; 2] = ['+', '-'];
const KEY_SEPARATOR: char = '\n';
/// The first Gitea that resolves a review thread.
const GITEA_RESOLVES: Version = Version::new(1, 26, 0);
/// The first Gitea that replies to a review thread.
const GITEA_REPLIES: Version = Version::new(1, 27, 0);
/// The first Gitea that names the merge form's fields in snake case.
const GITEA_SNAKE_MERGE_FIELDS: Version = Version::new(1, 26, 0);
/// The first Gitea whose workflow runs wait for approval through the API.
const GITEA_APPROVES_RUNS: Version = Version::new(28, 0, 0);
/// The first Forgejo that replies to and resolves a review thread.
const FORGEJO_THREADS: Version = Version::new(18, 0, 0);
/// The first Forgejo whose line comments span several lines.
const FORGEJO_RANGES: Version = Version::new(16, 0, 0);
const RUNS_GITEA: &str = "This server runs Gitea. Connect it as Gitea";
const RUNS_FORGEJO: &str = "This server runs Forgejo. Connect it as Forgejo";
pub(super) const NOT_A_FORGE: &str = "This server does not answer as Gitea or Forgejo";

static SERVERS: LazyLock<Mutex<HashMap<String, Server>>> = LazyLock::new(Default::default);

/// A release number, such as `1.24.3`, `28.3.0` or Forgejo's `16.0.6`,
/// without its build suffix.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Version {
    major: u32,
    minor: u32,
    patch: u32,
}

impl Version {
    pub const fn new(major: u32, minor: u32, patch: u32) -> Self {
        Self {
            major,
            minor,
            patch,
        }
    }

    /// Reads `major.minor[.patch]`, ignoring anything from the first `+` or
    /// `-` on, such as `+gitea-1.22.0` or `-100-2254cb0`.
    pub fn parse(text: &str) -> Option<Self> {
        let release = text.trim().split(SUFFIX_MARKS).next()?;
        let mut parts = release.split(RELEASE_SEPARATOR);
        let mut number = || parts.next().map(str::parse::<u32>);
        let major = number()?.ok()?;
        let minor = number()?.ok()?;
        let patch = number().transpose().ok()?.unwrap_or(0);
        parts
            .next()
            .is_none()
            .then_some(Self::new(major, minor, patch))
    }
}

/// The product and version a connection's server runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Server {
    pub flavor: Flavor,
    pub version: Version,
}

impl Server {
    pub fn replies(&self) -> bool {
        match self.flavor {
            Flavor::Gitea => self.version >= GITEA_REPLIES,
            Flavor::Forgejo => self.version >= FORGEJO_THREADS,
        }
    }

    pub fn resolves(&self) -> bool {
        match self.flavor {
            Flavor::Gitea => self.version >= GITEA_RESOLVES,
            Flavor::Forgejo => self.version >= FORGEJO_THREADS,
        }
    }

    pub fn comments_on_ranges(&self) -> bool {
        self.flavor == Flavor::Forgejo && self.version >= FORGEJO_RANGES
    }

    pub fn approves_runs(&self) -> bool {
        self.flavor == Flavor::Gitea && self.version >= GITEA_APPROVES_RUNS
    }

    /// Whether the merge form takes `do` and `merge_title_field` rather
    /// than `Do` and `MergeTitleField`.
    pub fn snake_merge_fields(&self) -> bool {
        self.flavor == Flavor::Gitea && self.version >= GITEA_SNAKE_MERGE_FIELDS
    }
}

/// The sentence that refuses connecting a server as the other product.
pub(super) fn runs(flavor: Flavor) -> &'static str {
    match flavor {
        Flavor::Gitea => RUNS_GITEA,
        Flavor::Forgejo => RUNS_FORGEJO,
    }
}

/// Asks the server what it runs: `/api/v1/version` answers on both
/// products, and only Forgejo answers its own `/api/forgejo/v1/version`.
pub(super) fn detect(api: &Api<'_>) -> Result<Server, IntegrationError> {
    let version = api
        .version()?
        .and_then(|reply| Version::parse(&reply.version))
        .ok_or_else(|| IntegrationError::Invalid(NOT_A_FORGE.to_owned()))?;
    let flavor = match api.forgejo_version()? {
        Some(_) => Flavor::Forgejo,
        None => Flavor::Gitea,
    };
    Ok(Server { flavor, version })
}

/// The server behind `api`, as its probe found it, else as `/version`
/// tells now. A version it cannot read offers no gated route.
pub(super) fn server(api: &Api<'_>, flavor: Flavor) -> Result<Server, IntegrationError> {
    let connection = api.connection();
    let known = SERVERS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&key(connection))
        .cloned();
    if let Some(known) = known {
        return Ok(known);
    }
    let version = api
        .version()?
        .and_then(|reply| Version::parse(&reply.version))
        .unwrap_or(Version::new(0, 0, 0));
    let server = Server { flavor, version };
    remember(connection, server.clone());
    Ok(server)
}

pub(super) fn remember(connection: &Connection, server: Server) {
    SERVERS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(key(connection), server);
}

/// What a connection's kept answers about its server are found by.
pub(super) fn key(connection: &Connection) -> String {
    format!("{}{KEY_SEPARATOR}{}", connection.id(), connection.host())
}
