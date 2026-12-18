//! Caudra's own directories, served as worktrees of their own so every file
//! route works in them unchanged: `caudra.config` for the config directory,
//! and `caudra.<kind>.<worktree id>` for the plans, memories, and scratch of
//! that worktree's project, the ones the TUI workbench lists as well, and the
//! downloads of its built-in browser, which no route writes.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::Json;
use axum::extract::{Path as UrlPath, State};
use caudra_config::LinkService;
use caudra_storage::StateDir;
use caudra_storage::paths::{self, ensure_private_dir};
use caudra_storage::projects::{project_document_dirs, project_root, project_scratch_name};
use http::StatusCode;
use serde::Serialize;

use super::ApiError;
use crate::browser::project_downloads;
use crate::link::spawn_blocking;
use crate::node::NodeState;
use crate::projects::project_id;

const PREFIX: &str = "caudra";
const SEPARATOR: char = '.';
pub(crate) const CONFIG_NEEDS_TERMINAL: &str = "Caudra's config directory can hold credentials, so a node serves it only while it serves terminals";
const NO_CONFIG: &str = "This machine has no Caudra config directory";
const NO_SCRATCH: &str = "This machine has no Caudra scratch directory";
const NO_PROJECT: &str = "This folder belongs to no project, so it has no browser downloads";
pub(crate) const DOWNLOADS_READ_ONLY: &str =
    "Browser downloads cannot be changed here. Save a copy to the project to edit it.";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Kind {
    Config,
    Plans,
    Memories,
    Scratch,
    Downloads,
}

impl Kind {
    const ALL: [Self; 5] = [
        Self::Config,
        Self::Plans,
        Self::Memories,
        Self::Scratch,
        Self::Downloads,
    ];

    fn name(self) -> &'static str {
        match self {
            Self::Config => "config",
            Self::Plans => "plans",
            Self::Memories => "memories",
            Self::Scratch => "scratch",
            Self::Downloads => "downloads",
        }
    }

    fn named(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.name() == name)
    }
}

/// One of Caudra's directories by id: the config directory, which every
/// project shares, or a directory of the project of the `parent` worktree.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct CaudraRoot<'a> {
    kind: Kind,
    parent: Option<&'a str>,
}

/// The directories of this machine that hold Caudra's config and every
/// project's scratch, `None` where they cannot be resolved.
#[derive(Clone, Debug)]
pub(crate) struct CaudraDirs {
    config: Option<PathBuf>,
    scratch: Option<PathBuf>,
}

impl CaudraDirs {
    pub(crate) fn resolve() -> Self {
        Self {
            config: paths::config_dir_path().ok(),
            scratch: paths::scratch_root_path().ok(),
        }
    }

    #[cfg(test)]
    pub(crate) fn at(config: PathBuf, scratch: PathBuf) -> Self {
        Self {
            config: Some(config),
            scratch: Some(scratch),
        }
    }

    /// The directory every project's scratch directory sits under.
    pub(crate) fn scratch(&self) -> Option<&Path> {
        self.scratch.as_deref()
    }

    /// Where `kind` lives for the project checked out at `worktree`, and the
    /// existing directory it may be created below.
    fn place(&self, storage: &StateDir, kind: Kind, worktree: &Path) -> Option<(PathBuf, PathBuf)> {
        let documents = || project_document_dirs(storage, worktree);
        let persistent = || storage.persistent_path().to_path_buf();
        match kind {
            Kind::Config => self.config.clone().map(|config| (config.clone(), config)),
            Kind::Plans => {
                let [plans, _] = documents();
                Some((plans, persistent()))
            }
            Kind::Memories => {
                let [_, memories] = documents();
                Some((memories, persistent()))
            }
            Kind::Scratch => self.scratch.as_ref().map(|scratch| {
                let base = scratch.parent().unwrap_or(scratch).to_path_buf();
                (
                    scratch.join(project_scratch_name(&project_root(worktree))),
                    base,
                )
            }),
            Kind::Downloads => project_id(worktree)
                .map(|project| (project_downloads(storage, &project), persistent())),
        }
    }
}

#[derive(Serialize)]
pub(super) struct Mount {
    pub kind: Kind,
    pub id: String,
    pub root: String,
}

#[derive(Serialize)]
pub(super) struct MountsReply {
    pub mounts: Vec<Mount>,
}

pub(super) fn parse(id: &str) -> Option<CaudraRoot<'_>> {
    let rest = id.strip_prefix(PREFIX)?.strip_prefix(SEPARATOR)?;
    let (kind, parent) = match rest.split_once(SEPARATOR) {
        Some((kind, parent)) => (kind, Some(parent)),
        None => (rest, None),
    };
    let kind = Kind::named(kind)?;
    match (kind, parent) {
        (Kind::Config, None) => Some(CaudraRoot { kind, parent }),
        (Kind::Config, Some(_)) | (_, None) => None,
        (_, Some(worktree)) => (!worktree.is_empty() && !worktree.contains(SEPARATOR))
            .then_some(CaudraRoot { kind, parent }),
    }
}

fn id(kind: Kind, worktree: &str) -> String {
    match kind {
        Kind::Config => format!("{PREFIX}{SEPARATOR}{}", kind.name()),
        _ => format!("{PREFIX}{SEPARATOR}{}{SEPARATOR}{worktree}", kind.name()),
    }
}

/// The directory `root` names, which may not exist yet, for a route that `writes` to it or
/// only reads. Blocks.
pub(super) fn resolve(
    state: &NodeState,
    root: &CaudraRoot,
    writes: bool,
) -> Result<PathBuf, ApiError> {
    if root.kind == Kind::Config && !state.serves(LinkService::Terminal) {
        return Err(ApiError::new(StatusCode::FORBIDDEN, CONFIG_NEEDS_TERMINAL));
    }
    if root.kind == Kind::Downloads && writes {
        return Err(ApiError::new(StatusCode::FORBIDDEN, DOWNLOADS_READ_ONLY));
    }
    let worktree = match root.parent {
        Some(parent) => state.projects.browsable(parent)?.0,
        None => PathBuf::new(),
    };
    state
        .projects
        .caudra_dirs()
        .place(&state.state_dir, root.kind, &worktree)
        .map(|(directory, _)| directory)
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, unresolved(root.kind)))
}

fn unresolved(kind: Kind) -> &'static str {
    match kind {
        Kind::Config => NO_CONFIG,
        Kind::Downloads => NO_PROJECT,
        _ => NO_SCRATCH,
    }
}

/// Caudra's directories for the project of the listed worktree or folder `id`, in the
/// order the page stacks them. Those a session would make are made now,
/// owner-only, so the page can watch them before the first file lands. The
/// config directory is left out where it is missing or not served.
pub(super) async fn mounts(
    State(state): State<Arc<NodeState>>,
    UrlPath(id): UrlPath<String>,
) -> Result<Json<MountsReply>, ApiError> {
    spawn_blocking(move || listed(&state, &id))
        .await
        .map_err(|error| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, error))?
        .map(Json)
}

fn listed(state: &NodeState, worktree_id: &str) -> Result<MountsReply, ApiError> {
    let (root, _) = state.projects.browsable(worktree_id)?;
    let serves_config = state.serves(LinkService::Terminal);
    let dirs = state.projects.caudra_dirs();
    let mounts = Kind::ALL
        .into_iter()
        .filter(|kind| *kind != Kind::Config || serves_config)
        .filter_map(|kind| {
            let (directory, base) = dirs.place(&state.state_dir, kind, &root)?;
            let ready = match kind {
                Kind::Config => Ok(directory.is_dir()),
                _ => ensure_below(&base, &directory).map(|()| true),
            };
            match ready {
                Ok(ready) => ready.then(|| Mount {
                    kind,
                    id: id(kind, worktree_id),
                    root: directory.to_string_lossy().into_owned(),
                }),
                Err(error) => {
                    tracing::warn!(kind = kind.name(), directory = %directory.display(), %error, "a Caudra directory could not be made");
                    None
                }
            }
        })
        .collect();
    Ok(MountsReply { mounts })
}

/// Makes each missing directory from `base` down to `directory`, one level
/// at a time and owner-only, refusing a link on the way.
fn ensure_below(base: &Path, directory: &Path) -> io::Result<()> {
    let relative = directory
        .strip_prefix(base)
        .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    let mut path = base.to_path_buf();
    for component in relative.components() {
        path.push(component);
        ensure_private_dir(&path)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::{CaudraRoot, Kind, id, parse};

    const WORKTREE: &str = "AbC-_9";

    #[test_case("caudra.config", Some(CaudraRoot { kind: Kind::Config, parent: None }) ; "config")]
    #[test_case("caudra.plans.AbC-_9", Some(CaudraRoot { kind: Kind::Plans, parent: Some(WORKTREE) }) ; "plans")]
    #[test_case("caudra.memories.AbC-_9", Some(CaudraRoot { kind: Kind::Memories, parent: Some(WORKTREE) }) ; "memories")]
    #[test_case("caudra.scratch.AbC-_9", Some(CaudraRoot { kind: Kind::Scratch, parent: Some(WORKTREE) }) ; "scratch")]
    #[test_case("caudra.downloads.AbC-_9", Some(CaudraRoot { kind: Kind::Downloads, parent: Some(WORKTREE) }) ; "downloads")]
    #[test_case("caudra.config.AbC-_9", None ; "config_with_a_worktree")]
    #[test_case("caudra.plans", None ; "plans_without_a_worktree")]
    #[test_case("caudra.plans.", None ; "plans_with_an_empty_worktree")]
    #[test_case("caudra.plans.a.b", None ; "plans_with_a_dotted_worktree")]
    #[test_case("caudra.bogus.AbC-_9", None ; "unknown_kind")]
    #[test_case("caudraplans.AbC-_9", None ; "no_separator")]
    #[test_case("AbC-_9", None ; "a_worktree_id")]
    fn parses(id: &str, expected: Option<CaudraRoot<'static>>) {
        assert_eq!(parse(id), expected);
    }

    #[test_case(Kind::Config ; "config")]
    #[test_case(Kind::Plans ; "plans")]
    #[test_case(Kind::Memories ; "memories")]
    #[test_case(Kind::Scratch ; "scratch")]
    #[test_case(Kind::Downloads ; "downloads")]
    fn an_id_parses_back_to_its_kind(kind: Kind) {
        let made = id(kind, WORKTREE);
        assert_eq!(parse(&made).map(|root| root.kind), Some(kind));
    }
}
