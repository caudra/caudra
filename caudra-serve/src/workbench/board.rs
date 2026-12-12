//! The personal board of a worktree's repository: its lanes and cards. A
//! repository is the canonical git common directory, which every worktree of
//! a checkout shares, or the worktree's root outside git. Every change answers
//! the whole board, so the page shows what other writers did meanwhile too.

use std::path::PathBuf;
use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::response::{IntoResponse, Response};
use caudra_agent::code::board::repository_key;
use caudra_files::fs::confined::Root;
use caudra_files::scm::ops;
use caudra_storage::board::{
    Board, BoardCard, BoardError, BoardLane, CardEdit, CardRef, CardSession, CardsChange, LaneEdit,
    LinkKind, NewCard, Placement, RefKind,
};
use caudra_storage::id::{Card, CardId, Id, IdKind, Lane, LaneId, SessionId};
use caudra_storage::origin_spool::OriginSpool;
use caudra_storage::sessions::SessionDatabase;
use http::StatusCode;
use serde::{Deserialize, Serialize};

use super::git::CommitOriginReply;
use super::{Access, ApiError, run};
use crate::node::NodeState;
use crate::sessions::SessionVisibility;

pub(super) const BOTH_PLACES: &str = "Place it before one sibling or after one, not both";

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
            | BoardError::EmptyEdit
            | BoardError::InvalidCommit(_)
            | BoardError::EmptyRef(_)
            | BoardError::EmptyLabel
            | BoardError::NoCards
            | BoardError::TooManyCards(_) => Self::invalid(message),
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
    id: LaneId,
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
    id: CardId,
    lane: LaneId,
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
    session: SessionId,
    how: LinkKind,
    linked_at: u64,
    title: String,
    cwd: String,
}

impl From<CardSession> for SessionReply {
    fn from(link: CardSession) -> Self {
        Self {
            session: link.session,
            how: link.how,
            linked_at: link.linked_at,
            title: link.title,
            cwd: link.cwd,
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
#[serde(bound = "")]
pub(super) struct Place<K: IdKind> {
    #[serde(default)]
    before: Option<Id<K>>,
    #[serde(default)]
    after: Option<Id<K>>,
}

impl<K: IdKind> Place<K> {
    fn placement(&self) -> Result<Placement<K>, BoardRefusal> {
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
    place: Place<Lane>,
}

#[derive(Deserialize)]
pub(super) struct LaneUpdate {
    lane: LaneId,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    done: Option<bool>,
}

#[derive(Deserialize)]
pub(super) struct LaneMove {
    lane: LaneId,
    #[serde(flatten)]
    place: Place<Lane>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct LaneDelete {
    lane: LaneId,
    /// Where the lane's cards go; required when it holds any.
    #[serde(default)]
    move_to: Option<LaneId>,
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
    lane: Option<LaneId>,
}

#[derive(Deserialize)]
pub(super) struct CardUpdate {
    card: CardId,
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
    /// Moves the card to the end of this lane in the same change.
    #[serde(default)]
    lane: Option<LaneId>,
}

#[derive(Deserialize)]
pub(super) struct CardMove {
    card: CardId,
    lane: LaneId,
    #[serde(flatten)]
    place: Place<Card>,
}

#[derive(Deserialize)]
pub(super) struct CardDelete {
    card: CardId,
}

#[derive(Deserialize)]
pub(super) struct CardsBulk {
    cards: Vec<CardId>,
    #[serde(flatten)]
    action: BulkAction,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "camelCase")]
enum BulkAction {
    Move { lane: LaneId },
    AddLabel { label: String },
    RemoveLabel { label: String },
    Archive,
    Unarchive,
    Delete,
}

impl From<BulkAction> for CardsChange {
    fn from(action: BulkAction) -> Self {
        match action {
            BulkAction::Move { lane } => Self::Move(lane),
            BulkAction::AddLabel { label } => Self::AddLabel(label),
            BulkAction::RemoveLabel { label } => Self::RemoveLabel(label),
            BulkAction::Archive => Self::Archive(true),
            BulkAction::Unarchive => Self::Archive(false),
            BulkAction::Delete => Self::Delete,
        }
    }
}

#[derive(Deserialize)]
pub(super) struct SessionLink {
    card: CardId,
    session: SessionId,
    /// Whether the session was started from the card, rather than linked to
    /// it afterwards.
    #[serde(default)]
    launched: bool,
}

#[derive(Deserialize)]
pub(super) struct SessionUnlink {
    card: CardId,
    session: SessionId,
}

#[derive(Deserialize)]
pub(super) struct RefChange {
    card: CardId,
    kind: RefKind,
    value: String,
}

#[derive(Deserialize)]
pub(super) struct CardQuery {
    card: CardId,
}

#[derive(Deserialize)]
pub(super) struct SessionQuery {
    session: SessionId,
}

#[derive(Deserialize)]
pub(super) struct CommitQuery {
    commit: String,
}

#[derive(Serialize)]
pub(super) struct CardCommitsReply {
    /// Newest recorded first.
    commits: Vec<CardCommitReply>,
}

#[derive(Serialize)]
struct CardCommitReply {
    commit: String,
    #[serde(flatten)]
    origin: CommitOriginReply,
}

/// Cards of this worktree's board, with the clock the board had when they
/// were read, so the page reads them again once the board moves on.
#[derive(Debug, Serialize)]
pub(super) struct CardsReply {
    repository: String,
    clock: u64,
    cards: Vec<CardSummary>,
}

#[derive(Debug, Serialize)]
struct CardSummary {
    id: CardId,
    title: String,
    /// Whether the card pins the commit asked about.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pinned: bool,
}

impl From<BoardCard> for CardSummary {
    fn from(card: BoardCard) -> Self {
        Self {
            id: card.id,
            title: card.title,
            pinned: false,
        }
    }
}

/// The board of one repository in the node's store, and the sessions the
/// node shows.
struct Scope {
    database: SessionDatabase,
    repository: PathBuf,
    visible: SessionVisibility,
    spool: OriginSpool,
}

impl Scope {
    fn open(node: &NodeState, root: &Root) -> Result<Self, ApiError> {
        let internal = |error| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, error);
        Ok(Self {
            database: SessionDatabase::open_state(&node.state_dir).map_err(internal)?,
            repository: repository_key(root.path())
                .map_err(|error| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, error))?,
            visible: node
                .host
                .session_visibility()
                .snapshot(&node.state_dir)
                .map_err(internal)?,
            spool: OriginSpool::new(&node.state_dir),
        })
    }

    /// Refuses `session` as unknown unless the node shows it.
    fn shown(&self, session: SessionId) -> Result<(), BoardError> {
        if self.visible.contains(session) {
            Ok(())
        } else {
            Err(BoardError::SessionNotFound(session))
        }
    }

    /// Stores the commits sessions made since the spool was last read, so
    /// they count as made. The board only reads them, so a spool that
    /// cannot be read leaves them for later.
    fn ingest_commits(&self) {
        if let Err(error) = self.database.ingest_origin_spool(&self.spool) {
            tracing::warn!(%error, "could not store the commits waiting in the commit spool");
        }
    }

    fn cards(&self, cards: Vec<CardSummary>, clock: u64) -> CardsReply {
        CardsReply {
            repository: self.repository.to_string_lossy().into_owned(),
            clock,
            cards,
        }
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

/// Answers what `work` reads of the board of worktree `id`. A board lives in
/// the node's store, never in the worktree, so it only reads the worktree.
async fn in_scope<T: Send + 'static>(
    state: Arc<NodeState>,
    id: String,
    work: impl FnOnce(&Scope) -> Result<T, BoardError> + Send + 'static,
) -> Result<Json<T>, BoardRefusal> {
    let node = Arc::clone(&state);
    run(state, id, Access::Read, move |root, _| {
        let scope = Scope::open(&node, root)?;
        Ok(work(&scope).map_err(|error| BoardRefusal::of(error, &scope.visible)))
    })
    .await?
    .map(Json)
}

/// Runs `change` on the board of worktree `id`, then answers the board.
async fn on_board(
    state: Arc<NodeState>,
    id: String,
    change: impl FnOnce(&Scope) -> Result<(), BoardError> + Send + 'static,
) -> Result<Json<BoardReply>, BoardRefusal> {
    in_scope(state, id, move |scope| {
        change(scope)?;
        scope.board()
    })
    .await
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
    on_board(state, id, move |scope| {
        let edit = LaneEdit {
            name: request.name,
            done: request.done,
        };
        scope
            .database
            .update_lane(&scope.repository, request.lane, edit)
            .map(drop)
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
            lane: request.lane,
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

pub(super) async fn change_cards(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Json(request): Json<CardsBulk>,
) -> Result<Json<BoardReply>, BoardRefusal> {
    on_board(state, id, move |scope| {
        scope
            .database
            .change_cards(&scope.repository, &request.cards, request.action.into())
    })
    .await
}

pub(super) async fn link_session(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Json(request): Json<SessionLink>,
) -> Result<Json<BoardReply>, BoardRefusal> {
    let how = if request.launched {
        LinkKind::Launched
    } else {
        LinkKind::Manual
    };
    on_board(state, id, move |scope| {
        scope.shown(request.session)?;
        scope
            .database
            .link_card_session(&scope.repository, request.card, request.session, how)
    })
    .await
}

pub(super) async fn unlink_session(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Json(request): Json<SessionUnlink>,
) -> Result<Json<BoardReply>, BoardRefusal> {
    on_board(state, id, move |scope| {
        scope
            .database
            .unlink_card_session(&scope.repository, request.card, request.session)
    })
    .await
}

pub(super) async fn add_ref(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Json(request): Json<RefChange>,
) -> Result<Json<BoardReply>, BoardRefusal> {
    on_board(state, id, move |scope| {
        let reference = CardRef {
            kind: request.kind,
            value: request.value,
        };
        scope
            .database
            .add_card_ref(&scope.repository, request.card, reference)
    })
    .await
}

pub(super) async fn remove_ref(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Json(request): Json<RefChange>,
) -> Result<Json<BoardReply>, BoardRefusal> {
    on_board(state, id, move |scope| {
        let reference = CardRef {
            kind: request.kind,
            value: request.value,
        };
        scope
            .database
            .remove_card_ref(&scope.repository, request.card, &reference)
    })
    .await
}

/// The commits the sessions linked to a card made, those the node shows.
pub(super) async fn card_commits(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Query(query): Query<CardQuery>,
) -> Result<Json<CardCommitsReply>, BoardRefusal> {
    in_scope(state, id, move |scope| {
        scope.ingest_commits();
        let commits = scope
            .database
            .card_commits(&scope.repository, query.card)?
            .into_iter()
            .filter(|(_, origin)| scope.visible.contains(origin.session))
            .map(|(commit, origin)| CardCommitReply {
                commit,
                origin: origin.into(),
            })
            .collect();
        Ok(CardCommitsReply { commits })
    })
    .await
}

/// The cards of this worktree's board linked to a session the node shows.
/// It only reads, so a repository without a board yet keeps none.
pub(super) async fn session_cards(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Query(query): Query<SessionQuery>,
) -> Result<Json<CardsReply>, BoardRefusal> {
    in_scope(state, id, move |scope| {
        scope.shown(query.session)?;
        let (cards, clock) = scope
            .database
            .session_cards(&scope.repository, query.session)?;
        Ok(scope.cards(cards.into_iter().map(CardSummary::from).collect(), clock))
    })
    .await
}

/// The cards of this worktree's board that pin a commit or are linked to the
/// session that made it, where the node shows that session.
pub(super) async fn commit_cards(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Query(query): Query<CommitQuery>,
) -> Result<Json<CardsReply>, BoardRefusal> {
    ops::checked_id(&query.commit).map_err(ApiError::from)?;
    in_scope(state, id, move |scope| {
        scope.ingest_commits();
        let (found_cards, clock) = scope
            .database
            .commit_cards(&scope.repository, &query.commit)?;
        let mut cards: Vec<CardSummary> = Vec::new();
        for found in found_cards {
            if found
                .session
                .is_some_and(|session| !scope.visible.contains(session))
            {
                continue;
            }
            let pinned = found.session.is_none();
            match cards.iter_mut().find(|card| card.id == found.card) {
                Some(card) => card.pinned |= pinned,
                None => cards.push(CardSummary {
                    id: found.card,
                    title: found.title,
                    pinned,
                }),
            }
        }
        Ok(scope.cards(cards, clock))
    })
    .await
}
