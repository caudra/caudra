//! The node's newest commits and open board cards across its projects, for
//! the home page. A checkout that cannot be read is left out, and commits the
//! git engine cannot read are answered as an error beside the cards, so only
//! bad input refuses the request.

use std::cmp::Reverse;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use axum::Json;
use axum::extract::{Query, State};
use caudra_files::fs::confined::Root;
use caudra_files::scm::engine::{Checked, Engine};
use caudra_files::scm::repo::{Repo, ScmError};
use caudra_storage::id::{CardId, LaneId, SessionId};
use caudra_storage::sessions::SessionDatabase;
use http::StatusCode;
use serde::{Deserialize, Serialize};
use tracing::warn;

use super::git::{CommitOriginReply, origins_of, repository};
use super::{ApiError, Asked, STOPPING};
use crate::link::spawn_blocking;
use crate::node::NodeState;
use crate::projects::{Project, ProjectError, Worktree};

const DEFAULT_ITEMS: usize = 8;
pub(super) const MAX_ITEMS: usize = 50;
/// How many checkouts one overview reads, those with the latest session
/// activity.
const MAX_WORKTREES: usize = 32;
pub(super) const OVERVIEW_RANGE: &str = "Ask for 1 to 50 commits and 1 to 50 cards";
pub(super) const ONE_SCOPE: &str = "Scope the overview to a project or a worktree, not both";

#[derive(Deserialize)]
pub(super) struct OverviewQuery {
    #[serde(default = "default_items")]
    commits: usize,
    #[serde(default = "default_items")]
    cards: usize,
    project: Option<String>,
    worktree: Option<String>,
}

fn default_items() -> usize {
    DEFAULT_ITEMS
}

#[derive(Serialize)]
pub(super) struct OverviewReply {
    /// Newest first.
    commits: Vec<OverviewCommit>,
    /// Why no commit could be read, so an empty list is never taken for a history without any.
    #[serde(skip_serializing_if = "Option::is_none")]
    commits_error: Option<String>,
    /// Most recently updated first.
    cards: Vec<OverviewCard>,
}

/// `time` is in Unix seconds, as git records it.
#[derive(Serialize)]
struct OverviewCommit {
    project: String,
    worktree: String,
    branch: Option<String>,
    id: String,
    summary: String,
    author: String,
    time: i64,
    /// The session that made the commit, when a session the node shows did.
    origin: Option<CommitOriginReply>,
}

/// `updated` is in Unix milliseconds.
#[derive(Serialize)]
struct OverviewCard {
    project: String,
    worktree: String,
    repository: String,
    card: CardId,
    title: String,
    lane: LaneId,
    lane_name: String,
    updated: u64,
    /// The linked sessions the node shows.
    sessions: Vec<SessionId>,
}

enum Scope {
    All,
    Project(String),
    Worktree(String),
}

/// The checkouts of one repository the overview reads, the most active
/// first, which its cards are listed under.
struct Repository {
    key: PathBuf,
    project: String,
    checkouts: Vec<(Worktree, Repo)>,
}

pub(super) async fn overview(
    State(state): State<Arc<NodeState>>,
    Query(query): Query<OverviewQuery>,
) -> Result<Json<OverviewReply>, ApiError> {
    let range = 1..=MAX_ITEMS;
    if !range.contains(&query.commits) || !range.contains(&query.cards) {
        return Err(ApiError::bad(OVERVIEW_RANGE));
    }
    let scope = match (query.project, query.worktree) {
        (Some(_), Some(_)) => return Err(ApiError::bad(ONE_SCOPE)),
        (Some(project), None) => Scope::Project(project),
        (None, Some(worktree)) => Scope::Worktree(worktree),
        (None, None) => Scope::All,
    };
    let change = state
        .projects
        .changing()
        .start()
        .ok_or_else(|| ApiError::new(StatusCode::SERVICE_UNAVAILABLE, STOPPING))?;
    let asked = Asked::default();
    let gone = Arc::clone(&asked.0);
    spawn_blocking(move || {
        let _change = change;
        let repositories = repositories(&state, checkouts(state.projects.listing()?, &scope)?);
        let stop = || gone.load(Ordering::Relaxed);
        let (commits, commits_error) = match commits(&state, &repositories, query.commits, &stop)
        {
            Ok(commits) => (commits, None),
            Err(error) => {
                warn!(repositories = repositories.len(), %error, "could not read the checkouts' history");
                (Vec::new(), Some(error.to_string()))
            }
        };
        Ok(Json(OverviewReply {
            commits,
            commits_error,
            cards: cards(&state, &repositories, query.cards),
        }))
    })
    .await
    .map_err(|error| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, error))?
}

/// The checkouts `scope` names, each with its project, the ones with the
/// latest session activity first.
fn checkouts(
    projects: Vec<Project>,
    scope: &Scope,
) -> Result<Vec<(String, Worktree)>, ProjectError> {
    let projects = match scope {
        Scope::Project(id) => vec![
            projects
                .into_iter()
                .find(|project| project.id == *id)
                .ok_or_else(|| ProjectError::UnknownProject(id.clone()))?,
        ],
        _ => projects,
    };
    let mut checkouts: Vec<(String, Worktree)> = projects
        .into_iter()
        .flat_map(|project| {
            let id = project.id;
            project
                .worktrees
                .into_iter()
                .flatten()
                .map(move |worktree| (id.clone(), worktree))
        })
        .collect();
    if let Scope::Worktree(id) = scope {
        checkouts.retain(|(_, worktree)| worktree.id == *id);
        if checkouts.is_empty() {
            return Err(ProjectError::UnknownWorktree(id.clone()));
        }
    }
    checkouts.sort_by_key(|(_, worktree)| Reverse(last_active(worktree)));
    checkouts.truncate(MAX_WORKTREES);
    Ok(checkouts)
}

fn last_active(worktree: &Worktree) -> u64 {
    worktree
        .sessions
        .iter()
        .map(|session| session.updated_at)
        .max()
        .unwrap_or_default()
}

/// The repositories of `checkouts`, in the order their most active checkout
/// came, leaving out each checkout git cannot open or a removal claimed.
fn repositories(node: &NodeState, checkouts: Vec<(String, Worktree)>) -> Vec<Repository> {
    let removals = node.projects.removals();
    let mut repositories: Vec<Repository> = Vec::new();
    for (project, worktree) in checkouts {
        if removals.is_removing(&worktree.root) {
            continue;
        }
        let opened = open(&worktree.root).and_then(|repo| Ok((repo.common_dir()?, repo)));
        let (key, repo) = match opened {
            Ok(opened) => opened,
            Err(error) => {
                warn!(
                    worktree = %worktree.id,
                    root = %worktree.root.display(),
                    error = %error.message,
                    "left a checkout out of the overview"
                );
                continue;
            }
        };
        match repositories.iter_mut().find(|known| known.key == key) {
            Some(known) => known.checkouts.push((worktree, repo)),
            None => repositories.push(Repository {
                key,
                project,
                checkouts: vec![(worktree, repo)],
            }),
        }
    }
    repositories
}

fn open(root: &Path) -> Result<Repo, ApiError> {
    repository(&Root::new(root)?)
}

/// The newest `limit` commits on the heads of the checkouts, each listed
/// once per repository, under its most active checkout that has it. The git
/// engine walks every checkout in one job, which ends once `stop` answers
/// true.
fn commits(
    node: &NodeState,
    repositories: &[Repository],
    limit: usize,
    stop: &dyn Fn() -> bool,
) -> Result<Vec<OverviewCommit>, ScmError> {
    let mut walked: Vec<Vec<usize>> = Vec::new();
    let mut approved: Vec<Vec<Checked>> = Vec::new();
    for repository in repositories {
        let (mut indices, mut checked) = (Vec::new(), Vec::new());
        for (checkout_index, (worktree, repo)) in repository.checkouts.iter().enumerate() {
            match Checked::worktree(repo) {
                Ok(approved) => {
                    indices.push(checkout_index);
                    checked.push(approved);
                }
                Err(error) => {
                    warn!(worktree = %worktree.id, %error, "could not read a checkout's history");
                }
            }
        }
        walked.push(indices);
        approved.push(checked);
    }
    let logs = Engine::current().logs(approved, limit, stop)?;
    for unread in logs.unread {
        let checkout = walked[unread.repository][unread.checkout];
        let (worktree, _) = &repositories[unread.repository].checkouts[checkout];
        warn!(worktree = %worktree.id, error = %unread.error, "could not read a checkout's history");
    }
    let mut origins: HashMap<usize, _> = HashMap::new();
    for (index, repository) in repositories.iter().enumerate() {
        let ids: Vec<&str> = logs
            .commits
            .iter()
            .filter(|logged| logged.repository == index)
            .map(|logged| logged.id.as_str())
            .collect();
        if !ids.is_empty() {
            origins.insert(index, origins_of(node, &repository.checkouts[0].1, &ids));
        }
    }
    Ok(logs
        .commits
        .into_iter()
        .map(|logged| {
            let repository = &repositories[logged.repository];
            let (worktree, _) = &repository.checkouts[walked[logged.repository][logged.checkout]];
            OverviewCommit {
                project: repository.project.clone(),
                worktree: worktree.id.clone(),
                branch: worktree.branch.clone(),
                origin: origins
                    .get_mut(&logged.repository)
                    .and_then(|origins| origins.remove(&logged.id)),
                id: logged.id,
                summary: logged.summary,
                author: logged.author,
                time: logged.committed,
            }
        })
        .collect())
}

/// The `limit` most recently updated cards of the repositories' boards that
/// are neither archived nor in a done lane. It reads the boards as stored,
/// so a repository whose board was never opened has none.
fn cards(node: &NodeState, repositories: &[Repository], limit: usize) -> Vec<OverviewCard> {
    let opened = SessionDatabase::open_state(&node.state_dir).and_then(|database| {
        let visible = node.host.session_visibility().snapshot(&node.state_dir)?;
        Ok((database, visible))
    });
    let (database, visible) = match opened {
        Ok(opened) => opened,
        Err(error) => {
            warn!(%error, "could not read the boards for the overview");
            return Vec::new();
        }
    };
    let mut cards: Vec<OverviewCard> = Vec::new();
    for repository in repositories {
        let board = match database.read_board(&repository.key) {
            Ok(board) => board,
            Err(error) => {
                warn!(
                    repository = %repository.key.display(),
                    %error,
                    "could not read a board for the overview"
                );
                continue;
            }
        };
        let lanes: HashMap<LaneId, _> = board
            .lanes
            .into_iter()
            .filter(|lane| !lane.done)
            .map(|lane| (lane.id, lane.name))
            .collect();
        let worktree = &repository.checkouts[0].0;
        cards.extend(
            board
                .cards
                .into_iter()
                .filter(|card| card.archived_at.is_none())
                .filter_map(|card| {
                    Some(OverviewCard {
                        lane_name: lanes.get(&card.lane)?.clone(),
                        project: repository.project.clone(),
                        worktree: worktree.id.clone(),
                        repository: repository.key.to_string_lossy().into_owned(),
                        card: card.id,
                        title: card.title,
                        lane: card.lane,
                        updated: card.updated_at,
                        sessions: card
                            .sessions
                            .into_iter()
                            .map(|link| link.session)
                            .filter(|session| visible.contains(*session))
                            .collect(),
                    })
                }),
        );
    }
    cards.sort_by_key(|card| Reverse(card.updated));
    cards.truncate(limit);
    cards
}
