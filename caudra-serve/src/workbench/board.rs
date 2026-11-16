//! The personal board of a worktree's repository: its lanes and cards. A
//! repository is the canonical git common directory, which every worktree of
//! a checkout shares, or the worktree's root outside git. Every change answers
//! the whole board, so the page shows what other writers did meanwhile too.

use std::path::PathBuf;
use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, State};
use axum::response::{IntoResponse, Response};
use caudra_files::fs::confined::Root;
use caudra_files::scm::repo::Repo;
use caudra_storage::board::{
    Board, BoardCard, BoardError, BoardLane, CardEdit, CardRef, CardSession, LinkKind, NewCard,
    Placement, RefKind,
};
use caudra_storage::id::CaudraId;
use caudra_storage::sessions::SessionDatabase;
use http::StatusCode;
use serde::{Deserialize, Serialize};

use super::{Access, ApiError, run};
use crate::node::NodeState;
use crate::sessions::SessionVisibility;

pub(super) const BOTH_PLACES: &str = "Place it before one sibling or after one, not both";
pub(super) const NO_LANE_CHANGE: &str = "Give the lane a new name or done state";

/// Why a board request was refused, for the page to act on.
#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum Reason {
    NotFound,
    Stale,
    LaneNotEmpty,
    LastLane,
    Invalid,
}

#[derive(Debug, Serialize)]
struct RefusalReply {
    error: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<Reason>,
    /// The card as it is now, when an edit was made against an older revision.
    #[serde(skip_serializing_if = "Option::is_none")]
    current: Option<Box<CardReply>>,
}

#[derive(Debug)]
pub(super) struct BoardRefusal {
    status: StatusCode,
    reply: RefusalReply,
}

impl BoardRefusal {
    fn new(status: StatusCode, reason: Reason, error: impl ToString) -> Self {
        Self {
            status,
            reply: RefusalReply {
                error: error.to_string(),
                reason: Some(reason),
                current: None,
            },
        }
    }

    fn invalid(error: impl ToString) -> Self {
        Self::new(StatusCode::BAD_REQUEST, Reason::Invalid, error)
    }

    fn of(error: BoardError, visible: &SessionVisibility) -> Self {
        let message = error.to_string();
        match error {
            BoardError::CardNotFound(_)
            | BoardError::LaneNotFound(_)
            | BoardError::SessionNotFound(_) => {
                Self::new(StatusCode::NOT_FOUND, Reason::NotFound, message)
            }
            BoardError::Stale { current, .. } => Self {
                status: StatusCode::CONFLICT,
                reply: RefusalReply {
                    error: message,
                    reason: Some(Reason::Stale),
                    current: Some(Box::new(CardReply::new(*current, visible))),
                },
            },
            BoardError::LaneNotEmpty { .. } => {
                Self::new(StatusCode::CONFLICT, Reason::LaneNotEmpty, message)
            }
            BoardError::LastLane(_) => Self::new(StatusCode::CONFLICT, Reason::LastLane, message),
            BoardError::DestinationIsDeleted(_)
            | BoardError::EmptyName
            | BoardError::EmptyTitle
            | BoardError::InvalidCommit(_)
            | BoardError::EmptyRef(_) => Self::invalid(message),
            BoardError::Storage(error) => {
                tracing::error!(%error, "could not read or write a board");
                ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, error).into()
            }
        }
    }
}

impl From<ApiError> for BoardRefusal {
    fn from(error: ApiError) -> Self {
        Self {
            status: error.status,
            reply: RefusalReply {
                error: error.message,
                reason: None,
                current: None,
            },
        }
    }
}

impl IntoResponse for BoardRefusal {
    fn into_response(self) -> Response {
        (self.status, Json(self.reply)).into_response()
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct BoardReply {
    repository: String,
    clock: u64,
    lanes: Vec<LaneReply>,
    /// By lane, then position, archived cards included.
    cards: Vec<CardReply>,
}

#[derive(Debug, Serialize)]
struct LaneReply {
    id: CaudraId,
    name: String,
    done: bool,
}

impl From<BoardLane> for LaneReply {
    fn from(lane: BoardLane) -> Self {
        Self {
            id: lane.id,
            name: lane.name,
            done: lane.done,
        }
    }
}

/// Timestamps are Unix milliseconds.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct CardReply {
    id: CaudraId,
    lane: CaudraId,
    title: String,
    description: String,
    labels: Vec<String>,
    revision: u64,
    created_at: u64,
    updated_at: u64,
    archived_at: Option<u64>,
    /// The linked sessions this node shows.
    sessions: Vec<SessionReply>,
    refs: Vec<RefReply>,
}

impl CardReply {
    fn new(card: BoardCard, visible: &SessionVisibility) -> Self {
        Self {
            id: card.id,
            lane: card.lane,
            title: card.title,
            description: card.description,
            labels: card.labels,
            revision: card.revision,
            created_at: card.created_at,
            updated_at: card.updated_at,
            archived_at: card.archived_at,
            sessions: card
                .sessions
                .into_iter()
                .filter(|link| visible.contains(link.session))
                .map(SessionReply::from)
                .collect(),
            refs: card.refs.into_iter().map(RefReply::from).collect(),
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct SessionReply {
    session: CaudraId,
    how: LinkKind,
    linked_at: u64,
}

impl From<CardSession> for SessionReply {
    fn from(link: CardSession) -> Self {
        Self {
            session: link.session,
            how: link.how,
            linked_at: link.linked_at,
        }
    }
}

#[derive(Debug, Serialize)]
struct RefReply {
    kind: RefKind,
    value: String,
}

impl From<CardRef> for RefReply {
    fn from(reference: CardRef) -> Self {
        Self {
            kind: reference.kind,
            value: reference.value,
        }
    }
}

/// Where a lane or card goes among its siblings: at the end when neither is
/// named.
#[derive(Deserialize)]
pub(super) struct Place {
    #[serde(default)]
    before: Option<CaudraId>,
    #[serde(default)]
    after: Option<CaudraId>,
}

impl Place {
    fn placement(&self) -> Result<Placement, BoardRefusal> {
        match (self.before, self.after) {
            (None, None) => Ok(Placement::End),
            (Some(sibling), None) => Ok(Placement::Before(sibling)),
            (None, Some(sibling)) => Ok(Placement::After(sibling)),
            (Some(_), Some(_)) => Err(BoardRefusal::invalid(BOTH_PLACES)),
        }
    }
}

#[derive(Deserialize)]
pub(super) struct LaneCreate {
    name: String,
    #[serde(flatten)]
    place: Place,
}

#[derive(Deserialize)]
pub(super) struct LaneUpdate {
    lane: CaudraId,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    done: Option<bool>,
}

#[derive(Deserialize)]
pub(super) struct LaneMove {
    lane: CaudraId,
    #[serde(flatten)]
    place: Place,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct LaneDelete {
    lane: CaudraId,
    /// Where the lane's cards go; required when it holds any.
    #[serde(default)]
    move_to: Option<CaudraId>,
}

#[derive(Deserialize)]
pub(super) struct CardCreate {
    title: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    labels: Vec<String>,
    /// The board's first lane when absent.
    #[serde(default)]
    lane: Option<CaudraId>,
}

#[derive(Deserialize)]
pub(super) struct CardUpdate {
    card: CaudraId,
    /// The revision the edit was made against.
    revision: u64,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    labels: Option<Vec<String>>,
    #[serde(default)]
    archived: Option<bool>,
}

#[derive(Deserialize)]
pub(super) struct CardMove {
    card: CaudraId,
    lane: CaudraId,
    #[serde(flatten)]
    place: Place,
}

#[derive(Deserialize)]
pub(super) struct CardDelete {
    card: CaudraId,
}

/// The board of one repository in the node's store, and the sessions the
/// node shows.
struct Scope {
    database: SessionDatabase,
    repository: PathBuf,
    visible: SessionVisibility,
}

impl Scope {
    fn open(node: &NodeState, root: &Root) -> Result<Self, ApiError> {
        let internal = |error| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, error);
        Ok(Self {
            database: SessionDatabase::open_state(&node.state_dir).map_err(internal)?,
            repository: repository(root),
            visible: node
                .host
                .session_visibility()
                .snapshot(&node.state_dir)
                .map_err(internal)?,
        })
    }

    fn board(&self) -> Result<BoardReply, BoardError> {
        let Board {
            lanes,
            cards,
            clock,
        } = self.database.board(&self.repository)?;
        Ok(BoardReply {
            repository: self.repository.to_string_lossy().into_owned(),
            clock,
            lanes: lanes.into_iter().map(LaneReply::from).collect(),
            cards: cards
                .into_iter()
                .map(|card| CardReply::new(card, &self.visible))
                .collect(),
        })
    }
}

/// The key of the board `root` shows: the canonical common directory of the
/// repository it is in, else `root` itself, as commit origins are keyed.
fn repository(root: &Root) -> PathBuf {
    Repo::discover(root.path())
        .and_then(|repo| repo.common_dir())
        .unwrap_or_else(|_| root.path().to_path_buf())
}

/// Runs `change` on the board of worktree `id`, then answers the board. A
/// board lives in the node's store, never in the worktree, so it only reads
/// the worktree.
async fn on_board(
    state: Arc<NodeState>,
    id: String,
    change: impl FnOnce(&Scope) -> Result<(), BoardError> + Send + 'static,
) -> Result<Json<BoardReply>, BoardRefusal> {
    let node = Arc::clone(&state);
    run(state, id, Access::Read, move |root, _| {
        let scope = Scope::open(&node, root)?;
        Ok(change(&scope)
            .and_then(|()| scope.board())
            .map_err(|error| BoardRefusal::of(error, &scope.visible)))
    })
    .await?
    .map(Json)
}

pub(super) async fn board(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
) -> Result<Json<BoardReply>, BoardRefusal> {
    on_board(state, id, |_| Ok(())).await
}

pub(super) async fn create_lane(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Json(request): Json<LaneCreate>,
) -> Result<Json<BoardReply>, BoardRefusal> {
    let placement = request.place.placement()?;
    on_board(state, id, move |scope| {
        scope
            .database
            .create_lane(&scope.repository, &request.name, placement)
            .map(drop)
    })
    .await
}

pub(super) async fn update_lane(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Json(request): Json<LaneUpdate>,
) -> Result<Json<BoardReply>, BoardRefusal> {
    if request.name.is_none() && request.done.is_none() {
        return Err(BoardRefusal::invalid(NO_LANE_CHANGE));
    }
    on_board(state, id, move |scope| {
        if let Some(name) = &request.name {
            scope
                .database
                .rename_lane(&scope.repository, request.lane, name)?;
        }
        if let Some(done) = request.done {
            scope
                .database
                .set_lane_done(&scope.repository, request.lane, done)?;
        }
        Ok(())
    })
    .await
}

pub(super) async fn move_lane(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Json(request): Json<LaneMove>,
) -> Result<Json<BoardReply>, BoardRefusal> {
    let placement = request.place.placement()?;
    on_board(state, id, move |scope| {
        scope
            .database
            .move_lane(&scope.repository, request.lane, placement)
            .map(drop)
    })
    .await
}

pub(super) async fn delete_lane(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Json(request): Json<LaneDelete>,
) -> Result<Json<BoardReply>, BoardRefusal> {
    on_board(state, id, move |scope| {
        scope
            .database
            .delete_lane(&scope.repository, request.lane, request.move_to)
    })
    .await
}

pub(super) async fn create_card(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Json(request): Json<CardCreate>,
) -> Result<Json<BoardReply>, BoardRefusal> {
    on_board(state, id, move |scope| {
        let card = NewCard {
            title: request.title,
            description: request.description,
            labels: request.labels,
            lane: request.lane,
        };
        scope
            .database
            .create_card(&scope.repository, card)
            .map(drop)
    })
    .await
}

pub(super) async fn update_card(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Json(request): Json<CardUpdate>,
) -> Result<Json<BoardReply>, BoardRefusal> {
    on_board(state, id, move |scope| {
        let edit = CardEdit {
            title: request.title,
            description: request.description,
            labels: request.labels,
            archived: request.archived,
        };
        scope
            .database
            .update_card(&scope.repository, request.card, request.revision, edit)
            .map(drop)
    })
    .await
}

pub(super) async fn move_card(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Json(request): Json<CardMove>,
) -> Result<Json<BoardReply>, BoardRefusal> {
    let placement = request.place.placement()?;
    on_board(state, id, move |scope| {
        scope
            .database
            .move_card(&scope.repository, request.card, request.lane, placement)
            .map(drop)
    })
    .await
}

pub(super) async fn delete_card(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Json(request): Json<CardDelete>,
) -> Result<Json<BoardReply>, BoardRefusal> {
    on_board(state, id, move |scope| {
        scope.database.delete_card(&scope.repository, request.card)
    })
    .await
}
