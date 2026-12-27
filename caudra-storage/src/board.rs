//! A personal kanban board per repository. A repository is keyed like
//! [`commit_origins`](crate::commit_origins): the canonical path of its git
//! common directory, or the project root outside git. Lanes and cards are
//! ordered by fractional position keys, so a move rewrites one row. Every
//! write bumps the repository's clock in the same transaction, which lets a
//! client poll [`SessionDatabase::board_clocks`] instead of the whole board.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::Path;
use std::str::FromStr;

use rusqlite::types::ToSql;
use rusqlite::{
    Connection, OptionalExtension, Params, Row, Transaction, TransactionBehavior, params,
};
use serde::{Deserialize, Serialize};

use crate::auth::now_millis;
use crate::columns::{UnknownVariant, parse_column, text_enum};
use crate::commit_origins::CommitOrigin;
use crate::id::{Card, CardId, Id, IdKind, Lane, LaneId, SessionId};
use crate::sessions::{
    SessionDatabase, SessionError, deserialize_json, from_i64, id_from_row, to_i64,
};

const DEFAULT_LANES: [(&str, bool); 5] = [
    ("Backlog", false),
    ("Todo", false),
    ("In progress", false),
    ("Review", false),
    ("Done", true),
];
/// Position digits in ascending byte order, so SQLite's BINARY collation
/// orders keys as [`key_between`] does.
const DIGITS: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
const BASE: u8 = DIGITS.len() as u8;
const COMMIT_ID_LENGTHS: [usize; 2] = [40, 64];
const FIRST_REVISION: i64 = 1;
/// The most cards one change to several cards takes.
pub const MAX_BULK_CARDS: usize = 500;

const LABELS_FIELD: &str = "board_cards.labels";
const REVISION_FIELD: &str = "board_cards.revision";
const CREATED_AT_FIELD: &str = "board_cards.created_at";
const UPDATED_AT_FIELD: &str = "board_cards.updated_at";
const ARCHIVED_AT_FIELD: &str = "board_cards.archived_at";
const HOW_FIELD: &str = "board_card_sessions.how";
const LINKED_AT_FIELD: &str = "board_card_sessions.linked_at";
const REF_KIND_FIELD: &str = "board_card_refs.kind";
const CLOCK_FIELD: &str = "board_clocks.clock";

const BUMP_CLOCK: &str = "INSERT INTO board_clocks (repository, clock) VALUES (?1, 1) \
     ON CONFLICT (repository) DO UPDATE SET clock = clock + 1";
const BUMP_LINKED_CLOCKS: &str = "INSERT INTO board_clocks (repository, clock) \
     SELECT DISTINCT card.repository, 1 FROM board_card_sessions AS link \
     JOIN board_cards AS card ON card.id = link.card_id WHERE link.session_id = ?1 \
     ON CONFLICT (repository) DO UPDATE SET clock = clock + 1";
const SELECT_CLOCK: &str = "SELECT clock FROM board_clocks WHERE repository = ?1";
const SELECT_CLOCKS: &str = "SELECT repository, clock FROM board_clocks";

const HAS_LANES: &str = "SELECT EXISTS (SELECT 1 FROM board_lanes WHERE repository = ?1)";
const COUNT_LANES: &str = "SELECT count(*) FROM board_lanes WHERE repository = ?1";
const SELECT_LANES: &str = "SELECT id, name, position, done FROM board_lanes \
     WHERE repository = ?1 ORDER BY position, id";
const SELECT_LANE: &str =
    "SELECT id, name, position, done FROM board_lanes WHERE repository = ?1 AND id = ?2";
const FIRST_LANE: &str =
    "SELECT id FROM board_lanes WHERE repository = ?1 ORDER BY position, id LIMIT 1";
const INSERT_LANE: &str =
    "INSERT INTO board_lanes (id, repository, name, position, done) VALUES (?1, ?2, ?3, ?4, ?5)";
const UPDATE_LANE: &str = "UPDATE board_lanes SET name = coalesce(?3, name), \
     done = coalesce(?4, done) WHERE repository = ?1 AND id = ?2";
const MOVE_LANE: &str = "UPDATE board_lanes SET position = ?3 WHERE repository = ?1 AND id = ?2";
const DELETE_LANE: &str = "DELETE FROM board_lanes WHERE repository = ?1 AND id = ?2";
const LANE_CARDS: &str = "SELECT id FROM board_cards WHERE lane_id = ?1 ORDER BY position, id";

macro_rules! card_columns {
    () => {
        "card.repository, card.id, card.lane_id, card.position, card.title, card.description, \
         card.labels, card.revision, card.created_at, card.updated_at, card.archived_at"
    };
}
const SELECT_BOARD_CARDS: &str = concat!(
    "SELECT ",
    card_columns!(),
    " FROM board_cards AS card JOIN board_lanes AS lane ON lane.id = card.lane_id \
     WHERE card.repository = ?1 ORDER BY lane.position, lane.id, card.position, card.id"
);
const SELECT_CARD: &str = concat!(
    "SELECT ",
    card_columns!(),
    " FROM board_cards AS card WHERE card.repository = ?1 AND card.id = ?2"
);
const SELECT_SESSION_CARDS: &str = concat!(
    "SELECT ",
    card_columns!(),
    " FROM board_card_sessions AS link JOIN board_cards AS card ON card.id = link.card_id \
     WHERE link.session_id = ?1 AND card.repository = ?2 ORDER BY link.linked_at, card.id"
);
const HAS_CARDS: &str = "SELECT EXISTS (SELECT 1 FROM board_cards WHERE repository = ?1)";
const HAS_CARD: &str =
    "SELECT EXISTS (SELECT 1 FROM board_cards WHERE repository = ?1 AND id = ?2)";
const INSERT_CARD: &str = "INSERT INTO board_cards (id, repository, lane_id, position, title, \
     description, labels, revision, created_at, updated_at) \
     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9)";
const UPDATE_CARD: &str = "UPDATE board_cards SET title = coalesce(?3, title), \
     description = coalesce(?4, description), labels = coalesce(?5, labels), \
     archived_at = CASE ?6 WHEN 1 THEN coalesce(archived_at, ?7) WHEN 0 THEN NULL ELSE archived_at END, \
     lane_id = coalesce(?8, lane_id), position = coalesce(?9, position), \
     revision = revision + 1, updated_at = ?7 WHERE repository = ?1 AND id = ?2";
const MOVE_CARD: &str = "UPDATE board_cards SET lane_id = ?3, position = ?4, \
     revision = revision + 1, updated_at = ?5 WHERE repository = ?1 AND id = ?2";
const DELETE_CARD: &str = "DELETE FROM board_cards WHERE repository = ?1 AND id = ?2";

/// The sessions and references of the cards a query selects, both keyed by
/// that query's `?1`.
const BOARD_EXTRAS: [&str; 2] = [
    "SELECT link.card_id, link.session_id, link.how, link.linked_at, session.title, session.cwd \
     FROM board_card_sessions AS link JOIN board_cards AS card ON card.id = link.card_id \
     JOIN sessions AS session ON session.id = link.session_id \
     WHERE card.repository = ?1 ORDER BY link.linked_at, link.session_id",
    "SELECT card_ref.card_id, card_ref.kind, card_ref.value \
     FROM board_card_refs AS card_ref JOIN board_cards AS card ON card.id = card_ref.card_id \
     WHERE card.repository = ?1 ORDER BY card_ref.kind, card_ref.value",
];
const CARD_EXTRAS: [&str; 2] = [
    "SELECT link.card_id, link.session_id, link.how, link.linked_at, session.title, session.cwd \
     FROM board_card_sessions AS link JOIN sessions AS session ON session.id = link.session_id \
     WHERE link.card_id = ?1 ORDER BY link.linked_at, link.session_id",
    "SELECT card_id, kind, value FROM board_card_refs WHERE card_id = ?1 ORDER BY kind, value",
];
const SESSION_EXTRAS: [&str; 2] = [
    "SELECT link.card_id, link.session_id, link.how, link.linked_at, session.title, session.cwd \
     FROM board_card_sessions AS link JOIN sessions AS session ON session.id = link.session_id \
     WHERE link.card_id IN (SELECT card_id FROM board_card_sessions WHERE session_id = ?1) \
     ORDER BY link.linked_at, link.session_id",
    "SELECT card_id, kind, value FROM board_card_refs \
     WHERE card_id IN (SELECT card_id FROM board_card_sessions WHERE session_id = ?1) \
     ORDER BY kind, value",
];
const HAS_SESSION: &str = "SELECT EXISTS (SELECT 1 FROM sessions WHERE id = ?1)";
const LINK_SESSION: &str = "INSERT INTO board_card_sessions (card_id, session_id, how, linked_at) \
     VALUES (?1, ?2, ?3, ?4) ON CONFLICT DO NOTHING";
const UNLINK_SESSION: &str =
    "DELETE FROM board_card_sessions WHERE card_id = ?1 AND session_id = ?2";
const ADD_REF: &str = "INSERT INTO board_card_refs (card_id, kind, value) VALUES (?1, ?2, ?3) \
     ON CONFLICT DO NOTHING";
const REMOVE_REF: &str =
    "DELETE FROM board_card_refs WHERE card_id = ?1 AND kind = ?2 AND value = ?3";

const CARD_COMMITS: &str = "SELECT origin.commit_id, origin.session_id, session.title, session.cwd \
     FROM board_card_sessions AS link \
     JOIN commit_origins AS origin ON origin.session_id = link.session_id \
     JOIN sessions AS session ON session.id = origin.session_id \
     WHERE link.card_id = ?1 AND origin.repository = ?2 \
     ORDER BY origin.recorded_at DESC, origin.commit_id";
const COMMIT_CARDS: &str = "SELECT card.id, card.title, NULL \
     FROM board_card_refs AS card_ref JOIN board_cards AS card ON card.id = card_ref.card_id \
     WHERE card.repository = ?1 AND card_ref.kind = ?3 AND card_ref.value = ?2 \
     UNION ALL \
     SELECT card.id, card.title, link.session_id \
     FROM commit_origins AS origin \
     JOIN board_card_sessions AS link ON link.session_id = origin.session_id \
     JOIN board_cards AS card ON card.id = link.card_id \
     WHERE origin.repository = ?1 AND origin.commit_id = ?2 AND card.repository = ?1";

const LANE_SIBLINGS: Siblings<Lane> = Siblings {
    position: "SELECT position FROM board_lanes WHERE repository = ?1 AND id = ?2",
    below: "SELECT max(position) FROM board_lanes \
         WHERE repository = ?1 AND position < ?2 AND id <> ?3",
    above: "SELECT min(position) FROM board_lanes \
         WHERE repository = ?1 AND position > ?2 AND id <> ?3",
    last: "SELECT max(position) FROM board_lanes WHERE repository = ?1 AND id <> ?2",
    missing: BoardError::LaneNotFound,
};
const CARD_SIBLINGS: Siblings<Card> = Siblings {
    position: "SELECT position FROM board_cards WHERE lane_id = ?1 AND id = ?2",
    below: "SELECT max(position) FROM board_cards \
         WHERE lane_id = ?1 AND position < ?2 AND id <> ?3",
    above: "SELECT min(position) FROM board_cards \
         WHERE lane_id = ?1 AND position > ?2 AND id <> ?3",
    last: "SELECT max(position) FROM board_cards WHERE lane_id = ?1 AND id <> ?2",
    missing: BoardError::CardNotFound,
};

pub(crate) const TABLES: &str = r#"
CREATE TABLE board_lanes (
    id         BLOB PRIMARY KEY CHECK(length(id) = 16),
    repository TEXT NOT NULL,
    name       TEXT NOT NULL,
    position   TEXT NOT NULL,
    done       INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE INDEX board_lanes_by_repository ON board_lanes(repository, position);
CREATE TABLE board_cards (
    id          BLOB PRIMARY KEY CHECK(length(id) = 16),
    repository  TEXT NOT NULL,
    lane_id     BLOB NOT NULL REFERENCES board_lanes(id),
    position    TEXT NOT NULL,
    title       TEXT NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    labels      TEXT NOT NULL DEFAULT '[]',
    revision    INTEGER NOT NULL,
    created_at  INTEGER NOT NULL,
    updated_at  INTEGER NOT NULL,
    archived_at INTEGER
) STRICT;
CREATE INDEX board_cards_by_lane ON board_cards(lane_id, position);
CREATE INDEX board_cards_by_repository ON board_cards(repository);
CREATE TABLE board_card_sessions (
    card_id    BLOB NOT NULL REFERENCES board_cards(id) ON DELETE CASCADE,
    session_id BLOB NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    how        TEXT NOT NULL,
    linked_at  INTEGER NOT NULL,
    PRIMARY KEY (card_id, session_id)
) STRICT, WITHOUT ROWID;
CREATE INDEX board_card_sessions_by_session ON board_card_sessions(session_id);
CREATE TABLE board_card_refs (
    card_id BLOB NOT NULL REFERENCES board_cards(id) ON DELETE CASCADE,
    kind    TEXT NOT NULL,
    value   TEXT NOT NULL,
    PRIMARY KEY (card_id, kind, value)
) STRICT, WITHOUT ROWID;
CREATE TABLE board_clocks (
    repository TEXT PRIMARY KEY,
    clock      INTEGER NOT NULL
) STRICT;
"#;

text_enum! {
    LinkKind as "board link kind" {
        Launched = "launched",
        Manual = "manual",
        Agent = "agent",
    }
}

text_enum! {
    RefKind as "board reference kind" {
        Commit = "commit",
        Branch = "branch",
        ChangeRequest = "change_request",
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Board {
    /// In position order.
    pub lanes: Vec<BoardLane>,
    /// By lane, then position, archived cards included.
    pub cards: Vec<BoardCard>,
    pub clock: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoardLane {
    pub id: LaneId,
    pub name: String,
    pub position: String,
    /// Cards in this lane count as finished.
    pub done: bool,
}

/// Timestamps are Unix milliseconds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoardCard {
    pub id: CardId,
    pub lane: LaneId,
    pub position: String,
    pub title: String,
    pub description: String,
    pub labels: Vec<String>,
    /// Bumped by every edit and move, so an edit made against an older
    /// revision is refused as [`BoardError::Stale`].
    pub revision: u64,
    pub created_at: u64,
    pub updated_at: u64,
    pub archived_at: Option<u64>,
    pub sessions: Vec<CardSession>,
    pub refs: Vec<CardRef>,
}

/// A session linked to a card, with its title and directory as the session
/// list knows them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CardSession {
    pub session: SessionId,
    pub how: LinkKind,
    pub linked_at: u64,
    pub title: String,
    pub cwd: String,
}

/// A card that names a commit: one pinning it when `session` is `None`, else
/// one linked to the session that made it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitCard {
    pub card: CardId,
    pub title: String,
    pub session: Option<SessionId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CardRef {
    pub kind: RefKind,
    pub value: String,
}

/// Where a lane or card goes among its siblings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Placement<K: IdKind> {
    #[default]
    End,
    Before(Id<K>),
    After(Id<K>),
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NewCard {
    pub title: String,
    pub description: String,
    pub labels: Vec<String>,
    /// The board's first lane when `None`.
    pub lane: Option<LaneId>,
}

/// The fields an edit replaces; `None` keeps a field as it is.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CardEdit {
    pub title: Option<String>,
    pub description: Option<String>,
    pub labels: Option<Vec<String>>,
    pub archived: Option<bool>,
    /// Moves the card to the end of this lane, unless it is already there.
    pub lane: Option<LaneId>,
}

/// One change made to several cards at once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CardsChange {
    /// Moves the cards to the end of this lane in the order given. Cards
    /// already there keep their place.
    Move(LaneId),
    AddLabel(String),
    RemoveLabel(String),
    Archive(bool),
    Delete,
}

/// The fields a lane edit replaces; `None` keeps a field as it is.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LaneEdit {
    pub name: Option<String>,
    pub done: Option<bool>,
}

#[derive(Debug, thiserror::Error)]
pub enum BoardError {
    #[error(transparent)]
    Storage(#[from] SessionError),
    #[error("card {0} is not on this repository's board")]
    CardNotFound(CardId),
    #[error("lane {0} is not on this repository's board")]
    LaneNotFound(LaneId),
    #[error("session {0} is not stored")]
    SessionNotFound(SessionId),
    #[error(
        "card {} changed since revision {expected}: it is at revision {}; reload it and edit again",
        current.id, current.revision
    )]
    Stale {
        expected: u64,
        current: Box<BoardCard>,
    },
    #[error("lane {lane} still holds {cards} cards: name a lane to move them to")]
    LaneNotEmpty { lane: LaneId, cards: usize },
    #[error("the cards of lane {0} cannot move into the lane being deleted")]
    DestinationIsDeleted(LaneId),
    #[error("lane {0} is the board's last lane and cannot be deleted")]
    LastLane(LaneId),
    #[error("a lane needs a name")]
    EmptyName,
    #[error("a card needs a title")]
    EmptyTitle,
    #[error("an edit needs at least one field to change")]
    EmptyEdit,
    #[error("a label needs text")]
    EmptyLabel,
    #[error("a change to several cards needs at least one card")]
    NoCards,
    #[error("a change to several cards takes at most {MAX_BULK_CARDS} cards, not {0}")]
    TooManyCards(usize),
    #[error("{0:?} is not a full commit id: expected 40 or 64 lowercase hex digits")]
    InvalidCommit(String),
    #[error("a {0} reference needs a value")]
    EmptyRef(RefKind),
}

impl From<rusqlite::Error> for BoardError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Storage(error.into())
    }
}

/// The queries that place a lane among the repository's lanes, or a card
/// among its lane's cards. `?1` is the scope: the repository or the lane.
struct Siblings<K: IdKind> {
    position: &'static str,
    below: &'static str,
    above: &'static str,
    last: &'static str,
    missing: fn(Id<K>) -> BoardError,
}

impl SessionDatabase {
    /// The repository's board, made with the default lanes the first time.
    pub fn board(&self, repository: &Path) -> Result<Board, BoardError> {
        let key = repository.to_string_lossy();
        let connection = self.connection();
        if !connection.query_row(HAS_LANES, [&key], |row| row.get::<_, bool>(0))? {
            let transaction =
                Transaction::new_unchecked(connection, TransactionBehavior::Immediate)?;
            if ensure_lanes(&transaction, &key)? {
                transaction.execute(BUMP_CLOCK, [&key])?;
            }
            transaction.commit()?;
        }
        self.read_board(repository)
    }

    /// The repository's board as stored, without lanes if it was never
    /// opened. Unlike [`Self::board`], it writes nothing.
    pub fn read_board(&self, repository: &Path) -> Result<Board, BoardError> {
        let repository = repository.to_string_lossy();
        read(self.connection(), |connection| {
            Ok(Board {
                lanes: collect(connection, SELECT_LANES, [&repository], lane_from_row)?,
                cards: read_cards(
                    connection,
                    SELECT_BOARD_CARDS,
                    [&repository],
                    BOARD_EXTRAS,
                    &repository,
                )?
                .into_iter()
                .map(|(_, card)| card)
                .collect(),
                clock: clock(connection, &repository)?,
            })
        })
    }

    /// Whether the repository's board holds a card.
    pub fn has_cards(&self, repository: &Path) -> Result<bool, SessionError> {
        let repository = repository.to_string_lossy();
        Ok(self
            .connection()
            .query_row(HAS_CARDS, [repository], |row| row.get(0))?)
    }

    /// How many writes the repository's board has seen; 0 for none.
    pub fn board_clock(&self, repository: &Path) -> Result<u64, BoardError> {
        clock(self.connection(), &repository.to_string_lossy())
    }

    /// The clock of every board, keyed by repository.
    pub fn board_clocks(&self) -> Result<HashMap<String, u64>, BoardError> {
        Ok(collect(self.connection(), SELECT_CLOCKS, [], |row| {
            Ok((row.get(0)?, from_i64(row.get(1)?, CLOCK_FIELD)?))
        })?
        .into_iter()
        .collect())
    }

    pub fn create_lane(
        &self,
        repository: &Path,
        name: &str,
        placement: Placement<Lane>,
    ) -> Result<BoardLane, BoardError> {
        let name = required(name, BoardError::EmptyName)?;
        let repository = repository.to_string_lossy();
        write(self.connection(), &repository, |connection| {
            let id = LaneId::generate();
            let position = place(connection, &LANE_SIBLINGS, &repository, id, placement)?;
            connection.execute(
                INSERT_LANE,
                params![id.as_bytes().as_slice(), repository, name, position, false],
            )?;
            Ok(BoardLane {
                id,
                name: name.to_owned(),
                position,
                done: false,
            })
        })
    }

    pub fn update_lane(
        &self,
        repository: &Path,
        lane: LaneId,
        edit: LaneEdit,
    ) -> Result<BoardLane, BoardError> {
        if edit == LaneEdit::default() {
            return Err(BoardError::EmptyEdit);
        }
        let name = edit
            .name
            .as_deref()
            .map(|name| required(name, BoardError::EmptyName))
            .transpose()?;
        let repository = repository.to_string_lossy();
        write(self.connection(), &repository, |connection| {
            let updated = connection.execute(
                UPDATE_LANE,
                params![repository, lane.as_bytes().as_slice(), name, edit.done],
            )?;
            if updated == 0 {
                return Err(BoardError::LaneNotFound(lane));
            }
            find_lane(connection, &repository, lane)
        })
    }

    pub fn move_lane(
        &self,
        repository: &Path,
        lane: LaneId,
        placement: Placement<Lane>,
    ) -> Result<BoardLane, BoardError> {
        let repository = repository.to_string_lossy();
        write(self.connection(), &repository, |connection| {
            find_lane(connection, &repository, lane)?;
            let position = place(connection, &LANE_SIBLINGS, &repository, lane, placement)?;
            connection.execute(
                MOVE_LANE,
                params![repository, lane.as_bytes().as_slice(), position],
            )?;
            find_lane(connection, &repository, lane)
        })
    }

    /// Deletes a lane, first moving its cards, in order, to the end of
    /// `move_cards_to`. A lane holding cards needs a destination.
    pub fn delete_lane(
        &self,
        repository: &Path,
        lane: LaneId,
        move_cards_to: Option<LaneId>,
    ) -> Result<(), BoardError> {
        let repository = repository.to_string_lossy();
        write(self.connection(), &repository, |connection| {
            find_lane(connection, &repository, lane)?;
            if connection.query_row(COUNT_LANES, [&repository], |row| row.get::<_, i64>(0))? == 1 {
                return Err(BoardError::LastLane(lane));
            }
            let cards = collect(
                connection,
                LANE_CARDS,
                [lane.as_bytes().as_slice()],
                |row| id_from_row(row, 0),
            )?;
            if !cards.is_empty() {
                let destination = move_cards_to.ok_or(BoardError::LaneNotEmpty {
                    lane,
                    cards: cards.len(),
                })?;
                if destination == lane {
                    return Err(BoardError::DestinationIsDeleted(lane));
                }
                find_lane(connection, &repository, destination)?;
                let destination = destination.as_bytes().as_slice();
                let now = now(UPDATED_AT_FIELD)?;
                for card in cards {
                    let position = place(
                        connection,
                        &CARD_SIBLINGS,
                        &destination,
                        card,
                        Placement::End,
                    )?;
                    connection.execute(
                        MOVE_CARD,
                        params![
                            repository,
                            card.as_bytes().as_slice(),
                            destination,
                            position,
                            now
                        ],
                    )?;
                }
            }
            connection.execute(DELETE_LANE, params![repository, lane.as_bytes().as_slice()])?;
            Ok(())
        })
    }

    /// Adds a card at the end of its lane.
    pub fn create_card(&self, repository: &Path, card: NewCard) -> Result<BoardCard, BoardError> {
        let title = required(&card.title, BoardError::EmptyTitle)?;
        let labels = labels_json(card.labels)?;
        let repository = repository.to_string_lossy();
        write(self.connection(), &repository, |connection| {
            let lane = match card.lane {
                Some(lane) => find_lane(connection, &repository, lane)?.id,
                None => connection
                    .query_row(FIRST_LANE, [&repository], |row| Ok(id_from_row(row, 0)))??,
            };
            let id = CardId::generate();
            let position = place(
                connection,
                &CARD_SIBLINGS,
                &lane.as_bytes().as_slice(),
                id,
                Placement::End,
            )?;
            connection.execute(
                INSERT_CARD,
                params![
                    id.as_bytes().as_slice(),
                    repository,
                    lane.as_bytes().as_slice(),
                    position,
                    title,
                    card.description,
                    labels,
                    FIRST_REVISION,
                    now(CREATED_AT_FIELD)?
                ],
            )?;
            find_card(connection, &repository, id)
        })
    }

    /// Applies `edit` if the card is still at `expected_revision`, and
    /// refuses it with the current card otherwise. The edit and any move it
    /// makes raise the revision once.
    pub fn update_card(
        &self,
        repository: &Path,
        card: CardId,
        expected_revision: u64,
        edit: CardEdit,
    ) -> Result<BoardCard, BoardError> {
        if edit == CardEdit::default() {
            return Err(BoardError::EmptyEdit);
        }
        let title = edit
            .title
            .as_deref()
            .map(|title| required(title, BoardError::EmptyTitle))
            .transpose()?;
        let labels = edit.labels.map(labels_json).transpose()?;
        let repository = repository.to_string_lossy();
        write(self.connection(), &repository, |connection| {
            let current = find_card(connection, &repository, card)?;
            if current.revision != expected_revision {
                return Err(BoardError::Stale {
                    expected: expected_revision,
                    current: Box::new(current),
                });
            }
            let destination = edit.lane.filter(|&lane| lane != current.lane);
            let position = destination
                .map(|lane| {
                    find_lane(connection, &repository, lane)?;
                    place(
                        connection,
                        &CARD_SIBLINGS,
                        &lane.as_bytes().as_slice(),
                        card,
                        Placement::End,
                    )
                })
                .transpose()?;
            connection.execute(
                UPDATE_CARD,
                params![
                    repository,
                    card.as_bytes().as_slice(),
                    title,
                    edit.description,
                    labels,
                    edit.archived,
                    now(UPDATED_AT_FIELD)?,
                    destination.as_ref().map(|lane| lane.as_bytes().as_slice()),
                    position
                ],
            )?;
            find_card(connection, &repository, card)
        })
    }

    /// Moves a card within or across lanes. A move needs no revision: it
    /// never loses an edit, but it bumps the revision.
    pub fn move_card(
        &self,
        repository: &Path,
        card: CardId,
        lane: LaneId,
        placement: Placement<Card>,
    ) -> Result<BoardCard, BoardError> {
        let repository = repository.to_string_lossy();
        write(self.connection(), &repository, |connection| {
            find_lane(connection, &repository, lane)?;
            let lane = lane.as_bytes().as_slice();
            let position = place(connection, &CARD_SIBLINGS, &lane, card, placement)?;
            let moved = connection.execute(
                MOVE_CARD,
                params![
                    repository,
                    card.as_bytes().as_slice(),
                    lane,
                    position,
                    now(UPDATED_AT_FIELD)?
                ],
            )?;
            if moved == 0 {
                return Err(BoardError::CardNotFound(card));
            }
            find_card(connection, &repository, card)
        })
    }

    pub fn delete_card(&self, repository: &Path, card: CardId) -> Result<(), BoardError> {
        let repository = repository.to_string_lossy();
        write(self.connection(), &repository, |connection| {
            if connection.execute(DELETE_CARD, params![repository, card.as_bytes().as_slice()])?
                == 0
            {
                return Err(BoardError::CardNotFound(card));
            }
            Ok(())
        })
    }

    /// Makes `change` to every card in `cards`, or to none of them. A card
    /// the change leaves as it is keeps its revision.
    pub fn change_cards(
        &self,
        repository: &Path,
        cards: &[CardId],
        change: CardsChange,
    ) -> Result<(), BoardError> {
        let mut seen = HashSet::with_capacity(cards.len());
        let unique: Vec<CardId> = cards
            .iter()
            .copied()
            .filter(|&card| seen.insert(card))
            .collect();
        match unique.len() {
            0 => return Err(BoardError::NoCards),
            count if count > MAX_BULK_CARDS => return Err(BoardError::TooManyCards(count)),
            _ => {}
        }
        let label = |label: &str| required(label, BoardError::EmptyLabel).map(str::to_owned);
        let change = match change {
            CardsChange::AddLabel(added) => CardsChange::AddLabel(label(&added)?),
            CardsChange::RemoveLabel(removed) => CardsChange::RemoveLabel(label(&removed)?),
            other => other,
        };
        let repository = repository.to_string_lossy();
        write(self.connection(), &repository, |connection| {
            if let CardsChange::Move(lane) = change {
                find_lane(connection, &repository, lane)?;
            }
            for card in unique {
                let current = find_card(connection, &repository, card)?;
                change_card(connection, &repository, current, &change)?;
            }
            Ok(())
        })
    }

    /// Links a session to a card. A link already there keeps how it was
    /// first made.
    pub fn link_card_session(
        &self,
        repository: &Path,
        card: CardId,
        session: SessionId,
        how: LinkKind,
    ) -> Result<(), BoardError> {
        let repository = repository.to_string_lossy();
        write(self.connection(), &repository, |connection| {
            require_card(connection, &repository, card)?;
            let session_bytes = session.as_bytes().as_slice();
            if !connection.query_row(HAS_SESSION, [session_bytes], |row| row.get::<_, bool>(0))? {
                return Err(BoardError::SessionNotFound(session));
            }
            connection.execute(
                LINK_SESSION,
                params![
                    card.as_bytes().as_slice(),
                    session_bytes,
                    how.as_str(),
                    now(LINKED_AT_FIELD)?
                ],
            )?;
            Ok(())
        })
    }

    pub fn unlink_card_session(
        &self,
        repository: &Path,
        card: CardId,
        session: SessionId,
    ) -> Result<(), BoardError> {
        let repository = repository.to_string_lossy();
        write(self.connection(), &repository, |connection| {
            require_card(connection, &repository, card)?;
            connection.execute(
                UNLINK_SESSION,
                params![card.as_bytes().as_slice(), session.as_bytes().as_slice()],
            )?;
            Ok(())
        })
    }

    pub fn add_card_ref(
        &self,
        repository: &Path,
        card: CardId,
        reference: CardRef,
    ) -> Result<(), BoardError> {
        let reference = reference.validated()?;
        let repository = repository.to_string_lossy();
        write(self.connection(), &repository, |connection| {
            require_card(connection, &repository, card)?;
            connection.execute(
                ADD_REF,
                params![
                    card.as_bytes().as_slice(),
                    reference.kind.as_str(),
                    reference.value
                ],
            )?;
            Ok(())
        })
    }

    pub fn remove_card_ref(
        &self,
        repository: &Path,
        card: CardId,
        reference: &CardRef,
    ) -> Result<(), BoardError> {
        let repository = repository.to_string_lossy();
        write(self.connection(), &repository, |connection| {
            require_card(connection, &repository, card)?;
            connection.execute(
                REMOVE_REF,
                params![
                    card.as_bytes().as_slice(),
                    reference.kind.as_str(),
                    reference.value
                ],
            )?;
            Ok(())
        })
    }

    /// The repository's cards linked to `session`, oldest link first, with
    /// the clock its board had when they were read.
    pub fn session_cards(
        &self,
        repository: &Path,
        session: SessionId,
    ) -> Result<(Vec<BoardCard>, u64), BoardError> {
        let repository = repository.to_string_lossy();
        let session = session.as_bytes().as_slice();
        read(self.connection(), |connection| {
            let cards = read_cards(
                connection,
                SELECT_SESSION_CARDS,
                params![session, repository],
                SESSION_EXTRAS,
                &session,
            )?;
            Ok((
                cards.into_iter().map(|(_, card)| card).collect(),
                clock(connection, &repository)?,
            ))
        })
    }

    /// The commits the card's linked sessions made in the repository, each
    /// with the session that made it, newest recorded first.
    pub fn card_commits(
        &self,
        repository: &Path,
        card: CardId,
    ) -> Result<Vec<(String, CommitOrigin)>, BoardError> {
        let repository = repository.to_string_lossy();
        let connection = self.connection();
        require_card(connection, &repository, card)?;
        Ok(collect(
            connection,
            CARD_COMMITS,
            params![card.as_bytes().as_slice(), repository],
            |row| {
                Ok((
                    row.get(0)?,
                    CommitOrigin {
                        session: id_from_row(row, 1)?,
                        title: row.get(2)?,
                        cwd: row.get(3)?,
                    },
                ))
            },
        )?)
    }

    /// The repository's cards that pin `commit` or are linked to the session
    /// that made it, a card once for each way, with the clock its board had
    /// when they were read.
    pub fn commit_cards(
        &self,
        repository: &Path,
        commit: &str,
    ) -> Result<(Vec<CommitCard>, u64), BoardError> {
        let repository = repository.to_string_lossy();
        read(self.connection(), |connection| {
            let cards = collect(
                connection,
                COMMIT_CARDS,
                params![repository, commit, RefKind::Commit.as_str()],
                |row| {
                    Ok(CommitCard {
                        card: id_from_row(row, 0)?,
                        title: row.get(1)?,
                        session: row
                            .get::<_, Option<Vec<u8>>>(2)?
                            .is_some()
                            .then(|| id_from_row(row, 2))
                            .transpose()?,
                    })
                },
            )?;
            Ok((cards, clock(connection, &repository)?))
        })
    }
}

impl CardRef {
    fn validated(self) -> Result<Self, BoardError> {
        let value = self.value.trim();
        if value.is_empty() {
            return Err(BoardError::EmptyRef(self.kind));
        }
        if self.kind == RefKind::Commit
            && !(COMMIT_ID_LENGTHS.contains(&value.len())
                && value
                    .bytes()
                    .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')))
        {
            return Err(BoardError::InvalidCommit(value.to_owned()));
        }
        Ok(Self {
            kind: self.kind,
            value: value.to_owned(),
        })
    }
}

/// Runs `change` and bumps the repository's clock in one immediate
/// transaction, giving a repository its default lanes first.
fn write<T>(
    connection: &Connection,
    repository: &str,
    change: impl FnOnce(&Connection) -> Result<T, BoardError>,
) -> Result<T, BoardError> {
    let transaction = Transaction::new_unchecked(connection, TransactionBehavior::Immediate)?;
    ensure_lanes(&transaction, repository)?;
    let value = change(&transaction)?;
    transaction.execute(BUMP_CLOCK, [repository])?;
    transaction.commit()?;
    Ok(value)
}

/// Runs `query` in one deferred transaction, so what it reads is consistent.
fn read<T>(
    connection: &Connection,
    query: impl FnOnce(&Connection) -> Result<T, BoardError>,
) -> Result<T, BoardError> {
    let transaction = Transaction::new_unchecked(connection, TransactionBehavior::Deferred)?;
    let value = query(&transaction)?;
    transaction.commit()?;
    Ok(value)
}

/// Adds the default lanes to a repository that has none, and says whether
/// it did.
fn ensure_lanes(connection: &Connection, repository: &str) -> Result<bool, BoardError> {
    if connection.query_row(HAS_LANES, [repository], |row| row.get::<_, bool>(0))? {
        return Ok(false);
    }
    let mut position = None;
    for (name, done) in DEFAULT_LANES {
        let next = key_between(position.as_deref(), None);
        connection.execute(
            INSERT_LANE,
            params![
                LaneId::generate().as_bytes().as_slice(),
                repository,
                name,
                next,
                done
            ],
        )?;
        position = Some(next);
    }
    Ok(true)
}

/// A position key for `moving` at `placement` within `scope`, ignoring
/// `moving`'s own position.
fn place<K: IdKind>(
    connection: &Connection,
    siblings: &Siblings<K>,
    scope: &dyn ToSql,
    moving: Id<K>,
    placement: Placement<K>,
) -> Result<String, BoardError> {
    let moving = moving.as_bytes().as_slice();
    let neighbour = |sql: &str, position: &str| -> Result<Option<String>, BoardError> {
        Ok(connection.query_row(sql, params![scope, position, moving], |row| row.get(0))?)
    };
    let sibling_position = |sibling: Id<K>| -> Result<String, BoardError> {
        connection
            .query_row(
                siblings.position,
                params![scope, sibling.as_bytes().as_slice()],
                |row| row.get(0),
            )
            .optional()?
            .ok_or_else(|| (siblings.missing)(sibling))
    };
    let (lower, upper) = match placement {
        Placement::End => (
            connection.query_row(siblings.last, params![scope, moving], |row| row.get(0))?,
            None,
        ),
        Placement::Before(sibling) => {
            let upper = sibling_position(sibling)?;
            (neighbour(siblings.below, &upper)?, Some(upper))
        }
        Placement::After(sibling) => {
            let lower = sibling_position(sibling)?;
            let upper = neighbour(siblings.above, &lower)?;
            (Some(lower), upper)
        }
    };
    Ok(key_between(lower.as_deref(), upper.as_deref()))
}

fn required(text: &str, empty: BoardError) -> Result<&str, BoardError> {
    match text.trim() {
        "" => Err(empty),
        trimmed => Ok(trimmed),
    }
}

/// Labels trimmed, without empty ones or repeats, as stored JSON.
fn labels_json(labels: Vec<String>) -> Result<String, SessionError> {
    let mut kept: Vec<&str> = Vec::with_capacity(labels.len());
    for label in &labels {
        let label = label.trim();
        if !label.is_empty() && !kept.contains(&label) {
            kept.push(label);
        }
    }
    Ok(serde_json::to_string(&kept).map_err(crate::StorageError::from)?)
}

/// Makes one card's part of a change to several cards, unless the card
/// already is as the change would leave it.
fn change_card(
    connection: &Connection,
    repository: &str,
    card: BoardCard,
    change: &CardsChange,
) -> Result<(), BoardError> {
    let id = card.id.as_bytes().as_slice();
    let edit = |labels: Option<String>, archived: Option<bool>| -> Result<(), BoardError> {
        connection.execute(
            UPDATE_CARD,
            params![
                repository,
                id,
                None::<String>,
                None::<String>,
                labels,
                archived,
                now(UPDATED_AT_FIELD)?,
                None::<&[u8]>,
                None::<String>
            ],
        )?;
        Ok(())
    };
    match change {
        CardsChange::Move(lane) if *lane != card.lane => {
            let lane = lane.as_bytes().as_slice();
            let position = place(connection, &CARD_SIBLINGS, &lane, card.id, Placement::End)?;
            connection.execute(
                MOVE_CARD,
                params![repository, id, lane, position, now(UPDATED_AT_FIELD)?],
            )?;
        }
        CardsChange::AddLabel(label) if !card.labels.contains(label) => {
            let mut labels = card.labels;
            labels.push(label.clone());
            edit(Some(labels_json(labels)?), None)?;
        }
        CardsChange::RemoveLabel(label) if card.labels.contains(label) => {
            let labels = card
                .labels
                .into_iter()
                .filter(|kept| kept != label)
                .collect();
            edit(Some(labels_json(labels)?), None)?;
        }
        &CardsChange::Archive(archived) if archived != card.archived_at.is_some() => {
            edit(None, Some(archived))?;
        }
        CardsChange::Delete => {
            connection.execute(DELETE_CARD, params![repository, id])?;
        }
        _ => {}
    }
    Ok(())
}

fn now(field: &'static str) -> Result<i64, SessionError> {
    to_i64(now_millis(), field)
}

/// Moves the clock of every board with a card linked to `session`, before
/// deleting the session takes its links with it.
pub(crate) fn bump_linked_board_clocks(
    connection: &Connection,
    session: SessionId,
) -> rusqlite::Result<usize> {
    connection.execute(BUMP_LINKED_CLOCKS, [session.as_bytes().as_slice()])
}

fn clock(connection: &Connection, repository: &str) -> Result<u64, BoardError> {
    let clock: Option<i64> = connection
        .query_row(SELECT_CLOCK, [repository], |row| row.get(0))
        .optional()?;
    Ok(clock.map_or(Ok(0), |clock| from_i64(clock, CLOCK_FIELD))?)
}

fn find_lane(
    connection: &Connection,
    repository: &str,
    lane: LaneId,
) -> Result<BoardLane, BoardError> {
    collect(
        connection,
        SELECT_LANE,
        params![repository, lane.as_bytes().as_slice()],
        lane_from_row,
    )?
    .pop()
    .ok_or(BoardError::LaneNotFound(lane))
}

fn require_card(connection: &Connection, repository: &str, card: CardId) -> Result<(), BoardError> {
    if connection.query_row(
        HAS_CARD,
        params![repository, card.as_bytes().as_slice()],
        |row| row.get::<_, bool>(0),
    )? {
        Ok(())
    } else {
        Err(BoardError::CardNotFound(card))
    }
}

fn find_card(
    connection: &Connection,
    repository: &str,
    card: CardId,
) -> Result<BoardCard, BoardError> {
    let card_bytes = card.as_bytes().as_slice();
    read_cards(
        connection,
        SELECT_CARD,
        params![repository, card_bytes],
        CARD_EXTRAS,
        &card_bytes,
    )?
    .pop()
    .map(|(_, card)| card)
    .ok_or(BoardError::CardNotFound(card))
}

/// The cards one query selects, each with its repository, filled in with
/// the sessions and references two more queries select for them.
fn read_cards(
    connection: &Connection,
    cards_sql: &str,
    cards_params: impl Params,
    [links_sql, refs_sql]: [&str; 2],
    key: &dyn ToSql,
) -> Result<Vec<(String, BoardCard)>, SessionError> {
    let mut cards = collect(connection, cards_sql, cards_params, card_from_row)?;
    let index: HashMap<CardId, usize> = cards
        .iter()
        .enumerate()
        .map(|(index, (_, card))| (card.id, index))
        .collect();
    for (card, link) in collect(connection, links_sql, [key], link_from_row)? {
        if let Some(&index) = index.get(&card) {
            cards[index].1.sessions.push(link);
        }
    }
    for (card, reference) in collect(connection, refs_sql, [key], ref_from_row)? {
        if let Some(&index) = index.get(&card) {
            cards[index].1.refs.push(reference);
        }
    }
    Ok(cards)
}

fn collect<T>(
    connection: &Connection,
    sql: &str,
    params: impl Params,
    mut from_row: impl FnMut(&Row<'_>) -> Result<T, SessionError>,
) -> Result<Vec<T>, SessionError> {
    let mut statement = connection.prepare_cached(sql)?;
    let mut rows = statement.query(params)?;
    let mut values = Vec::new();
    while let Some(row) = rows.next()? {
        values.push(from_row(row)?);
    }
    Ok(values)
}

fn lane_from_row(row: &Row<'_>) -> Result<BoardLane, SessionError> {
    Ok(BoardLane {
        id: id_from_row(row, 0)?,
        name: row.get(1)?,
        position: row.get(2)?,
        done: row.get(3)?,
    })
}

fn card_from_row(row: &Row<'_>) -> Result<(String, BoardCard), SessionError> {
    let labels: String = row.get(6)?;
    Ok((
        row.get(0)?,
        BoardCard {
            id: id_from_row(row, 1)?,
            lane: id_from_row(row, 2)?,
            position: row.get(3)?,
            title: row.get(4)?,
            description: row.get(5)?,
            labels: deserialize_json(&labels, LABELS_FIELD)?,
            revision: from_i64(row.get(7)?, REVISION_FIELD)?,
            created_at: from_i64(row.get(8)?, CREATED_AT_FIELD)?,
            updated_at: from_i64(row.get(9)?, UPDATED_AT_FIELD)?,
            archived_at: row
                .get::<_, Option<i64>>(10)?
                .map(|archived_at| from_i64(archived_at, ARCHIVED_AT_FIELD))
                .transpose()?,
            sessions: Vec::new(),
            refs: Vec::new(),
        },
    ))
}

fn link_from_row(row: &Row<'_>) -> Result<(CardId, CardSession), SessionError> {
    Ok((
        id_from_row(row, 0)?,
        CardSession {
            session: id_from_row(row, 1)?,
            how: parse_column(row, 2, HOW_FIELD)?,
            linked_at: from_i64(row.get(3)?, LINKED_AT_FIELD)?,
            title: row.get(4)?,
            cwd: row.get(5)?,
        },
    ))
}

fn ref_from_row(row: &Row<'_>) -> Result<(CardId, CardRef), SessionError> {
    Ok((
        id_from_row(row, 0)?,
        CardRef {
            kind: parse_column(row, 1, REF_KIND_FIELD)?,
            value: row.get(2)?,
        },
    ))
}

/// A position key strictly between `lower` and `upper`, either of which may
/// be open. Keys never end in the lowest digit, so another key always fits
/// below any of them. Appending or prepending changes the first digit that
/// can move, so a lane grows by one digit per few dozen cards added at an end.
fn key_between(lower: Option<&str>, upper: Option<&str>) -> String {
    let lower = lower.map(digits);
    let upper = upper.map(digits);
    let key = match (lower.as_deref(), upper.as_deref()) {
        (Some(lower), None) => successor(lower),
        (None, Some(upper)) => predecessor(upper),
        (lower, upper) => midpoint(lower.unwrap_or_default(), upper),
    };
    key.into_iter()
        .map(|digit| char::from(DIGITS[usize::from(digit)]))
        .collect()
}

/// The digit values of a key. A byte outside [`DIGITS`] takes the value of
/// the next digit above it, keeping the key's order.
fn digits(key: &str) -> Vec<u8> {
    key.bytes()
        .map(|byte| {
            let digit = DIGITS
                .binary_search(&byte)
                .unwrap_or_else(|above| above.min(DIGITS.len() - 1));
            digit as u8
        })
        .collect()
}

fn successor(lower: &[u8]) -> Vec<u8> {
    match lower.iter().position(|&digit| digit + 1 < BASE) {
        Some(index) => {
            let mut key = lower[..=index].to_vec();
            key[index] += 1;
            key
        }
        None => midpoint(lower, None),
    }
}

fn predecessor(upper: &[u8]) -> Vec<u8> {
    match upper.iter().position(|&digit| digit > 1) {
        Some(index) => {
            let mut key = upper[..=index].to_vec();
            key[index] -= 1;
            key
        }
        None => midpoint(&[], Some(upper)),
    }
}

/// The midpoint of two digit strings, `lower` read as padded with the
/// lowest digit and an open `upper` as one past the highest.
fn midpoint(lower: &[u8], upper: Option<&[u8]>) -> Vec<u8> {
    if let Some(upper) = upper {
        let shared = upper
            .iter()
            .enumerate()
            .take_while(|&(index, &digit)| lower.get(index).copied().unwrap_or(0) == digit)
            .count();
        if shared > 0 {
            let mut key = upper[..shared].to_vec();
            key.extend(midpoint(
                lower.get(shared..).unwrap_or_default(),
                Some(&upper[shared..]),
            ));
            return key;
        }
    }
    let low = lower.first().copied().unwrap_or(0);
    let high = upper
        .and_then(|upper| upper.first().copied())
        .unwrap_or(BASE);
    if high > low + 1 {
        return vec![(low + high) / 2];
    }
    if let Some(upper) = upper
        && upper.len() > 1
    {
        return vec![upper[0]];
    }
    let mut key = vec![low];
    key.extend(midpoint(lower.get(1..).unwrap_or_default(), None));
    key
}

#[cfg(test)]
mod tests {
    use rusqlite::params;
    use serde_json::Value;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::StateDir;
    use crate::sessions::Session;

    const MODEL: &str = "test/model";
    const CWD: &str = "/project";
    const REPOSITORY: &str = "/project/.git";
    const OTHER_REPOSITORY: &str = "/other/.git";
    const FIRST: &str = "first";
    const SECOND: &str = "second";
    const THIRD: &str = "third";
    const BLANK: &str = "  ";
    const LANE_NAME: &str = "Blocked";
    const RENAMED: &str = "Waiting";
    const DESCRIPTION: &str = "what to do";
    const LABEL: &str = "bug";
    const OTHER_LABEL: &str = "ui";
    const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
    const OTHER_COMMIT: &str = "89abcdef0123456789abcdef0123456789abcdef";
    const THIRD_COMMIT: &str = "456789abcdef0123456789abcdef0123456789ab";
    const SHA256_COMMIT: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    const UPPERCASE_COMMIT: &str = "0123456789ABCDEF0123456789ABCDEF01234567";
    const SHORT_COMMIT: &str = "0123456";
    const BRANCH: &str = "feature/board";
    const ANY_REVISION: u64 = 0;
    const OLDER_RECORDED_AT: i64 = 1_000;
    const NEWER_RECORDED_AT: i64 = 2_000;
    const RECORD_ORIGIN: &str = "INSERT INTO commit_origins (repository, commit_id, session_id, recorded_at) \
         VALUES (?1, ?2, ?3, ?4)";
    const EDGE_INSERTS: usize = 1_000;
    const EDGE_KEY_LENGTH: usize = EDGE_INSERTS / 30 + 2;
    const SAME_SPOT_INSERTS: usize = 200;
    const SAME_SPOT_KEY_LENGTH: usize = SAME_SPOT_INSERTS / 5 + 2;
    const RANDOM_INSERTS: usize = 2_000;
    const RANDOM_SEED: u64 = 0x9e37_79b9_7f4a_7c15;
    const LCG_MULTIPLIER: u64 = 6_364_136_223_846_793_005;
    const LCG_INCREMENT: u64 = 1_442_695_040_888_963_407;
    const LCG_SHIFT: u32 = 33;
    const KEY_BETWEEN: &str = "a key must fall strictly between its bounds";
    const KEY_TAIL: &str = "a key must never end in the lowest digit";
    const KEYS_ORDERED: &str = "keys must stay strictly ordered";
    const KEYS_SHORT: &str = "keys must stay short";
    const LANES_ONCE: &str = "the default lanes must be made once";
    const CARD_ORDER: &str = "cards must sit where they were placed";
    const MOVE_BUMPS_REVISION: &str = "a move must bump the card's revision";
    const EDIT_BUMPS_REVISION_ONCE: &str = "an edit that moves a card must bump its revision once";
    const READ_WRITES_NOTHING: &str = "reading a board must not make its default lanes";
    const STALE_RETURNS_CURRENT: &str = "a stale edit must return the card as it is";
    const CASCADE: &str = "deleting a session must remove its links and keep the card";
    const FIRST_LINK_WINS: &str = "a link must keep how it was first made";
    const DELETE_TICKS_LINKED: &str =
        "deleting a session must bump the clock of each board its cards are on, once";
    const UNLINKED_DELETE_KEEPS_CLOCKS: &str =
        "deleting an unlinked session must leave every clock alone";
    const CLOCK_TICKS: &str = "every write must bump its repository's clock once";
    const CLOCK_PER_REPOSITORY: &str = "a write must leave other repositories' clocks alone";
    const FAILED_WRITE_KEEPS_CLOCK: &str = "a refused write must leave the clock alone";
    const OTHER_REPOSITORY_UNCHANGED: &str =
        "a refused write from another repository must change nothing";

    const BULK_ORDER: &str = "cards moved together must keep the order given";
    const UNCHANGED_KEEPS_REVISION: &str = "a card a change leaves as it is must keep its revision";
    const ALL_OR_NOTHING: &str = "a refused change to several cards must change none of them";

    type TestSession = Session<Value, Value, Value>;
    type Attempt = fn(&SessionDatabase, &Path, CardId, LaneId) -> Result<(), BoardError>;
    type BulkAttempt = fn(CardId, LaneId) -> (Vec<CardId>, CardsChange);

    fn open() -> (TempDir, SessionDatabase) {
        let temp = TempDir::new().unwrap();
        let database =
            SessionDatabase::open(&StateDir::from_path(temp.path().to_path_buf())).unwrap();
        (temp, database)
    }

    fn session(database: &mut SessionDatabase) -> TestSession {
        let session = TestSession::new(MODEL, CWD);
        database.save(&session, None).unwrap();
        session
    }

    fn repository() -> &'static Path {
        Path::new(REPOSITORY)
    }

    fn card_in(database: &SessionDatabase, title: &str, lane: Option<LaneId>) -> BoardCard {
        database
            .create_card(
                repository(),
                NewCard {
                    title: title.to_owned(),
                    lane,
                    ..NewCard::default()
                },
            )
            .unwrap()
    }

    fn card(database: &SessionDatabase, title: &str) -> BoardCard {
        card_in(database, title, None)
    }

    fn retitled() -> CardEdit {
        CardEdit {
            title: Some(SECOND.to_owned()),
            ..CardEdit::default()
        }
    }

    fn lane(database: &SessionDatabase, index: usize) -> LaneId {
        database.board(repository()).unwrap().lanes[index].id
    }

    fn titles(database: &SessionDatabase, lane: LaneId) -> Vec<String> {
        database
            .board(repository())
            .unwrap()
            .cards
            .into_iter()
            .filter(|card| card.lane == lane)
            .map(|card| card.title)
            .collect()
    }

    fn assert_ticked(database: &SessionDatabase, expected: &mut u64) {
        *expected += 1;
        assert_eq!(
            database.board_clock(repository()).unwrap(),
            *expected,
            "{CLOCK_TICKS}"
        );
    }

    fn assert_strictly_ordered(keys: &[String]) {
        assert!(
            keys.is_sorted_by(|lower, upper| lower < upper),
            "{KEYS_ORDERED}"
        );
        assert!(keys.iter().all(|key| !key.ends_with('0')), "{KEY_TAIL}");
    }

    #[test_case(None, None ; "an_empty_lane")]
    #[test_case(Some("V"), None ; "after_the_last")]
    #[test_case(None, Some("V") ; "before_the_first")]
    #[test_case(Some("V"), Some("W") ; "adjacent_digits")]
    #[test_case(Some("V"), Some("V1") ; "a_key_and_its_extension")]
    #[test_case(Some("V"), Some("V01") ; "into_low_digits")]
    #[test_case(Some("Vz"), Some("W") ; "below_a_shorter_key")]
    #[test_case(Some("zz"), None ; "after_the_highest_digits")]
    #[test_case(None, Some("01") ; "before_the_lowest_digits")]
    #[test_case(Some("0V"), Some("1") ; "across_a_digit")]
    fn a_key_falls_strictly_between(lower: Option<&str>, upper: Option<&str>) {
        let key = key_between(lower, upper);

        assert!(
            lower.is_none_or(|lower| lower < key.as_str())
                && upper.is_none_or(|upper| key.as_str() < upper),
            "{KEY_BETWEEN}: {lower:?} < {key:?} < {upper:?}"
        );
        assert!(!key.ends_with('0'), "{KEY_TAIL}: {key:?}");
    }

    #[test_case(true ; "appending")]
    #[test_case(false ; "prepending")]
    fn keys_added_at_an_end_stay_ordered_and_short(append: bool) {
        let mut keys = vec![key_between(None, None)];
        for _ in 0..EDGE_INSERTS {
            if append {
                keys.push(key_between(keys.last().map(String::as_str), None));
            } else {
                keys.insert(0, key_between(None, keys.first().map(String::as_str)));
            }
        }

        assert_strictly_ordered(&keys);
        assert!(
            keys.iter().all(|key| key.len() <= EDGE_KEY_LENGTH),
            "{KEYS_SHORT}"
        );
    }

    #[test]
    fn keys_added_at_one_spot_stay_ordered_and_short() {
        let first = key_between(None, None);
        let mut keys = vec![first.clone(), key_between(Some(&first), None)];
        for _ in 0..SAME_SPOT_INSERTS {
            keys.insert(1, key_between(Some(&keys[0]), Some(&keys[1])));
        }

        assert_strictly_ordered(&keys);
        assert!(
            keys.iter().all(|key| key.len() <= SAME_SPOT_KEY_LENGTH),
            "{KEYS_SHORT}"
        );
    }

    #[test]
    fn keys_added_anywhere_stay_ordered() {
        let mut keys: Vec<String> = Vec::new();
        let mut state = RANDOM_SEED;
        for _ in 0..RANDOM_INSERTS {
            state = state
                .wrapping_mul(LCG_MULTIPLIER)
                .wrapping_add(LCG_INCREMENT);
            let index = usize::try_from(state >> LCG_SHIFT).unwrap() % (keys.len() + 1);
            let lower = index.checked_sub(1).map(|below| keys[below].as_str());
            let key = key_between(lower, keys.get(index).map(String::as_str));
            keys.insert(index, key);
        }

        assert_strictly_ordered(&keys);
    }

    #[test]
    fn the_default_lanes_are_made_once() {
        let (_temp, database) = open();

        let first = database.board(repository()).unwrap();
        let second = database.board(repository()).unwrap();

        assert_eq!(first, second, "{LANES_ONCE}");
        assert_eq!(
            first
                .lanes
                .iter()
                .map(|lane| (lane.name.as_str(), lane.done))
                .collect::<Vec<_>>(),
            DEFAULT_LANES
        );
        assert_eq!(database.board_clock(repository()).unwrap(), first.clock);
    }

    #[test]
    fn cards_sit_where_they_are_placed() {
        let (_temp, database) = open();
        let first = card(&database, FIRST);
        card(&database, SECOND);
        let third = card(&database, THIRD);
        let backlog = first.lane;
        let todo = lane(&database, 1);
        assert_eq!(
            titles(&database, backlog),
            [FIRST, SECOND, THIRD],
            "{CARD_ORDER}"
        );

        database
            .move_card(repository(), third.id, backlog, Placement::Before(first.id))
            .unwrap();
        assert_eq!(
            titles(&database, backlog),
            [THIRD, FIRST, SECOND],
            "{CARD_ORDER}"
        );

        database
            .move_card(repository(), third.id, backlog, Placement::After(first.id))
            .unwrap();
        assert_eq!(
            titles(&database, backlog),
            [FIRST, THIRD, SECOND],
            "{CARD_ORDER}"
        );

        let moved = database
            .move_card(repository(), first.id, todo, Placement::End)
            .unwrap();
        assert_eq!(titles(&database, backlog), [THIRD, SECOND], "{CARD_ORDER}");
        assert_eq!(titles(&database, todo), [FIRST], "{CARD_ORDER}");
        assert_eq!(moved.revision, first.revision + 1, "{MOVE_BUMPS_REVISION}");
    }

    #[test]
    fn a_card_cannot_be_placed_beside_a_card_of_another_lane() {
        let (_temp, database) = open();
        let first = card(&database, FIRST);
        let second = card(&database, SECOND);
        let todo = lane(&database, 1);

        let error = database
            .move_card(repository(), first.id, todo, Placement::Before(second.id))
            .unwrap_err();

        assert!(
            matches!(error, BoardError::CardNotFound(id) if id == second.id),
            "{error}"
        );
    }

    #[test]
    fn a_stale_edit_returns_the_current_card() {
        let (_temp, database) = open();
        let created = card(&database, FIRST);
        let edited = database
            .update_card(
                repository(),
                created.id,
                created.revision,
                CardEdit {
                    title: Some(SECOND.to_owned()),
                    ..CardEdit::default()
                },
            )
            .unwrap();

        let error = database
            .update_card(
                repository(),
                created.id,
                created.revision,
                CardEdit {
                    title: Some(THIRD.to_owned()),
                    ..CardEdit::default()
                },
            )
            .unwrap_err();

        assert!(
            matches!(&error, BoardError::Stale { current, .. } if **current == edited),
            "{STALE_RETURNS_CURRENT}: {error}"
        );
    }

    #[test]
    fn an_edit_with_a_lane_moves_the_card_to_its_end_in_one_revision() {
        let (_temp, database) = open();
        let todo = lane(&database, 1);
        card_in(&database, FIRST, Some(todo));
        let created = card(&database, THIRD);
        let clock = database.board_clock(repository()).unwrap();

        let edited = database
            .update_card(
                repository(),
                created.id,
                created.revision,
                CardEdit {
                    lane: Some(todo),
                    ..retitled()
                },
            )
            .unwrap();

        assert_eq!(titles(&database, todo), [FIRST, SECOND], "{CARD_ORDER}");
        assert_eq!(
            edited.revision,
            created.revision + 1,
            "{EDIT_BUMPS_REVISION_ONCE}"
        );
        assert_eq!(
            database.board_clock(repository()).unwrap(),
            clock + 1,
            "{CLOCK_TICKS}"
        );
    }

    #[test_case(true ; "card")]
    #[test_case(false ; "lane")]
    fn an_empty_edit_is_refused_and_changes_nothing(card_edit: bool) {
        let (_temp, database) = open();
        let created = card(&database, FIRST);
        let before = database.board(repository()).unwrap();

        let error = if card_edit {
            database
                .update_card(
                    repository(),
                    created.id,
                    created.revision,
                    CardEdit::default(),
                )
                .unwrap_err()
        } else {
            database
                .update_lane(repository(), created.lane, LaneEdit::default())
                .unwrap_err()
        };

        assert!(matches!(error, BoardError::EmptyEdit), "{error}");
        assert_eq!(
            database.board(repository()).unwrap(),
            before,
            "{FAILED_WRITE_KEEPS_CLOCK}"
        );
    }

    #[test]
    fn reading_a_board_never_opened_writes_nothing() {
        let (_temp, database) = open();

        let board = database.read_board(repository()).unwrap();

        assert_eq!(
            board,
            Board {
                lanes: Vec::new(),
                cards: Vec::new(),
                clock: 0,
            }
        );
        assert!(
            database.board_clocks().unwrap().is_empty(),
            "{READ_WRITES_NOTHING}"
        );
    }

    #[test]
    fn an_edit_trims_its_fields_and_archives_until_restored() {
        let (_temp, database) = open();
        let created = card(&database, FIRST);

        let archived = database
            .update_card(
                repository(),
                created.id,
                created.revision,
                CardEdit {
                    title: Some(format!("{BLANK}{SECOND}{BLANK}")),
                    description: Some(DESCRIPTION.to_owned()),
                    labels: Some(vec![
                        format!("{BLANK}{LABEL}"),
                        BLANK.to_owned(),
                        LABEL.to_owned(),
                        OTHER_LABEL.to_owned(),
                    ]),
                    archived: Some(true),
                    lane: None,
                },
            )
            .unwrap();
        let restored = database
            .update_card(
                repository(),
                created.id,
                archived.revision,
                CardEdit {
                    archived: Some(false),
                    ..CardEdit::default()
                },
            )
            .unwrap();

        assert_eq!(archived.title, SECOND);
        assert_eq!(archived.description, DESCRIPTION);
        assert_eq!(archived.labels, [LABEL, OTHER_LABEL]);
        assert!(archived.archived_at.is_some());
        assert_eq!(
            restored,
            BoardCard {
                archived_at: None,
                revision: archived.revision + 1,
                updated_at: restored.updated_at,
                ..archived
            }
        );
    }

    #[test]
    fn a_card_needs_a_title_and_a_lane_a_name() {
        let (_temp, database) = open();

        let card = database.create_card(
            repository(),
            NewCard {
                title: BLANK.to_owned(),
                ..NewCard::default()
            },
        );
        let lane = database.create_lane(repository(), BLANK, Placement::End);

        assert!(matches!(card, Err(BoardError::EmptyTitle)));
        assert!(matches!(lane, Err(BoardError::EmptyName)));
    }

    #[test]
    fn lanes_are_placed_renamed_and_marked_done() {
        let (_temp, database) = open();
        let todo = lane(&database, 1);

        let created = database
            .create_lane(repository(), LANE_NAME, Placement::Before(todo))
            .unwrap();
        assert_eq!(lane(&database, 1), created.id);

        let moved = database
            .move_lane(repository(), created.id, Placement::End)
            .unwrap();
        let renamed = database
            .update_lane(
                repository(),
                created.id,
                LaneEdit {
                    name: Some(format!("{BLANK}{RENAMED}")),
                    done: None,
                },
            )
            .unwrap();
        let done = database
            .update_lane(
                repository(),
                created.id,
                LaneEdit {
                    name: None,
                    done: Some(true),
                },
            )
            .unwrap();

        assert_eq!(
            database.board(repository()).unwrap().lanes.last(),
            Some(&done)
        );
        assert_eq!(
            renamed,
            BoardLane {
                done: false,
                ..done.clone()
            }
        );
        assert_eq!(
            done,
            BoardLane {
                name: RENAMED.to_owned(),
                done: true,
                ..moved
            }
        );
    }

    #[test]
    fn deleting_a_lane_with_cards_needs_a_destination_and_moves_them_in_order() {
        let (_temp, database) = open();
        let backlog = lane(&database, 0);
        let todo = lane(&database, 1);
        card(&database, FIRST);
        card(&database, SECOND);
        card_in(&database, THIRD, Some(todo));

        let without = database.delete_lane(repository(), backlog, None);
        let into_itself = database.delete_lane(repository(), backlog, Some(backlog));
        database
            .delete_lane(repository(), backlog, Some(todo))
            .unwrap();

        assert!(matches!(
            without,
            Err(BoardError::LaneNotEmpty { lane, cards: 2 }) if lane == backlog
        ));
        assert!(
            matches!(into_itself, Err(BoardError::DestinationIsDeleted(lane)) if lane == backlog)
        );
        assert_eq!(lane(&database, 0), todo);
        assert_eq!(
            titles(&database, todo),
            [THIRD, FIRST, SECOND],
            "{CARD_ORDER}"
        );
    }

    #[test]
    fn the_last_lane_cannot_be_deleted() {
        let (_temp, database) = open();
        let lanes = database.board(repository()).unwrap().lanes;
        let (last, others) = lanes.split_last().unwrap();
        for lane in others {
            database.delete_lane(repository(), lane.id, None).unwrap();
        }

        let error = database
            .delete_lane(repository(), last.id, None)
            .unwrap_err();

        assert!(
            matches!(error, BoardError::LastLane(lane) if lane == last.id),
            "{error}"
        );
    }

    #[test]
    fn deleting_a_session_removes_its_links_and_keeps_the_card() {
        let (_temp, mut database) = open();
        let linked = session(&mut database);
        let created = card(&database, FIRST);
        database
            .link_card_session(repository(), created.id, linked.id, LinkKind::Launched)
            .unwrap();
        let mut expected = database.board_clock(repository()).unwrap();

        database.delete(linked.id, None).unwrap();

        assert_ticked(&database, &mut expected);
        let cards = database.board(repository()).unwrap().cards;
        assert_eq!(cards.len(), 1, "{CASCADE}");
        assert!(cards[0].sessions.is_empty(), "{CASCADE}");
    }

    #[test]
    fn deleting_a_session_ticks_each_board_its_cards_are_on_once() {
        let (_temp, mut database) = open();
        let linked = session(&mut database);
        let other = Path::new(OTHER_REPOSITORY);
        let elsewhere = database
            .create_card(
                other,
                NewCard {
                    title: THIRD.to_owned(),
                    ..NewCard::default()
                },
            )
            .unwrap();
        for created in [card(&database, FIRST), card(&database, SECOND)] {
            database
                .link_card_session(repository(), created.id, linked.id, LinkKind::Manual)
                .unwrap();
        }
        database
            .link_card_session(other, elsewhere.id, linked.id, LinkKind::Manual)
            .unwrap();
        let before = database.board_clocks().unwrap();

        database.delete(linked.id, None).unwrap();

        let ticked = before
            .into_iter()
            .map(|(repository, clock)| (repository, clock + 1))
            .collect::<HashMap<_, _>>();
        assert_eq!(
            database.board_clocks().unwrap(),
            ticked,
            "{DELETE_TICKS_LINKED}"
        );
    }

    #[test]
    fn deleting_an_unlinked_session_leaves_every_clock_alone() {
        let (_temp, mut database) = open();
        let unlinked = session(&mut database);
        card(&database, FIRST);
        let before = database.board_clocks().unwrap();

        database.delete(unlinked.id, None).unwrap();

        assert_eq!(
            database.board_clocks().unwrap(),
            before,
            "{UNLINKED_DELETE_KEEPS_CLOCKS}"
        );
    }

    #[test]
    fn a_link_keeps_how_it_was_first_made() {
        let (_temp, mut database) = open();
        let linked = session(&mut database);
        let created = card(&database, FIRST);

        database
            .link_card_session(repository(), created.id, linked.id, LinkKind::Launched)
            .unwrap();
        database
            .link_card_session(repository(), created.id, linked.id, LinkKind::Manual)
            .unwrap();

        let card = &database.board(repository()).unwrap().cards[0];
        assert_eq!(
            card.sessions
                .iter()
                .map(|link| (link.session, link.how))
                .collect::<Vec<_>>(),
            [(linked.id, LinkKind::Launched)],
            "{FIRST_LINK_WINS}"
        );
        database
            .unlink_card_session(repository(), created.id, linked.id)
            .unwrap();
        assert!(
            database.board(repository()).unwrap().cards[0]
                .sessions
                .is_empty()
        );
    }

    #[test]
    fn linking_an_unstored_session_is_refused() {
        let (_temp, database) = open();
        let created = card(&database, FIRST);
        let missing = SessionId::generate();

        let error = database
            .link_card_session(repository(), created.id, missing, LinkKind::Agent)
            .unwrap_err();

        assert!(
            matches!(error, BoardError::SessionNotFound(id) if id == missing),
            "{error}"
        );
    }

    #[test]
    fn session_cards_lists_the_linked_cards_of_one_repository_with_its_clock() {
        let (_temp, mut database) = open();
        let linked = session(&mut database);
        let here = card(&database, FIRST);
        card(&database, SECOND);
        let there = database
            .create_card(
                Path::new(OTHER_REPOSITORY),
                NewCard {
                    title: THIRD.to_owned(),
                    ..NewCard::default()
                },
            )
            .unwrap();
        database
            .link_card_session(repository(), here.id, linked.id, LinkKind::Launched)
            .unwrap();
        database
            .link_card_session(
                Path::new(OTHER_REPOSITORY),
                there.id,
                linked.id,
                LinkKind::Agent,
            )
            .unwrap();

        let (cards, clock) = database.session_cards(repository(), linked.id).unwrap();

        assert_eq!(
            cards
                .iter()
                .map(|card| (card.title.as_str(), card.sessions.len()))
                .collect::<Vec<_>>(),
            [(FIRST, 1)]
        );
        assert_eq!(clock, database.board_clock(repository()).unwrap());
    }

    #[test]
    fn card_commits_are_those_its_sessions_made_in_its_repository_newest_first() {
        let (_temp, mut database) = open();
        let maker = session(&mut database);
        let stranger = session(&mut database);
        let created = card(&database, FIRST);
        database
            .link_card_session(repository(), created.id, maker.id, LinkKind::Launched)
            .unwrap();
        for (repository, commit, session, recorded_at) in [
            (REPOSITORY, COMMIT, maker.id, OLDER_RECORDED_AT),
            (REPOSITORY, OTHER_COMMIT, maker.id, NEWER_RECORDED_AT),
            (REPOSITORY, THIRD_COMMIT, stranger.id, NEWER_RECORDED_AT),
            (OTHER_REPOSITORY, THIRD_COMMIT, maker.id, NEWER_RECORDED_AT),
        ] {
            database
                .connection()
                .execute(
                    RECORD_ORIGIN,
                    params![
                        repository,
                        commit,
                        session.as_bytes().as_slice(),
                        recorded_at
                    ],
                )
                .unwrap();
        }

        let commits = database.card_commits(repository(), created.id).unwrap();

        assert_eq!(
            commits
                .iter()
                .map(|(commit, origin)| (commit.as_str(), origin.session, origin.cwd.as_str()))
                .collect::<Vec<_>>(),
            [(OTHER_COMMIT, maker.id, CWD), (COMMIT, maker.id, CWD)]
        );
    }

    #[test]
    fn commit_cards_are_those_pinning_it_or_linked_to_its_maker() {
        let (_temp, mut database) = open();
        let maker = session(&mut database);
        let pinning = card(&database, FIRST);
        let linked = card(&database, SECOND);
        card(&database, THIRD);
        database
            .add_card_ref(
                repository(),
                pinning.id,
                CardRef {
                    kind: RefKind::Commit,
                    value: COMMIT.to_owned(),
                },
            )
            .unwrap();
        database
            .add_card_ref(
                repository(),
                linked.id,
                CardRef {
                    kind: RefKind::Branch,
                    value: COMMIT.to_owned(),
                },
            )
            .unwrap();
        database
            .link_card_session(repository(), linked.id, maker.id, LinkKind::Manual)
            .unwrap();
        for repository in [REPOSITORY, OTHER_REPOSITORY] {
            database
                .connection()
                .execute(
                    RECORD_ORIGIN,
                    params![
                        repository,
                        COMMIT,
                        maker.id.as_bytes().as_slice(),
                        OLDER_RECORDED_AT
                    ],
                )
                .unwrap();
        }

        let (mut cards, clock) = database.commit_cards(repository(), COMMIT).unwrap();
        cards.sort_by(|left, right| left.title.cmp(&right.title));

        assert_eq!(
            cards
                .iter()
                .map(|found| (found.title.as_str(), found.session))
                .collect::<Vec<_>>(),
            [(FIRST, None), (SECOND, Some(maker.id))]
        );
        assert_eq!(clock, database.board_clock(repository()).unwrap());
        assert!(
            database
                .commit_cards(repository(), OTHER_COMMIT)
                .unwrap()
                .0
                .is_empty()
        );
    }

    #[test]
    fn card_refs_are_trimmed_kept_once_and_removable() {
        let (_temp, database) = open();
        let created = card(&database, FIRST);
        let branch = CardRef {
            kind: RefKind::Branch,
            value: BRANCH.to_owned(),
        };
        for reference in [
            CardRef {
                kind: RefKind::Commit,
                value: COMMIT.to_owned(),
            },
            CardRef {
                kind: RefKind::Commit,
                value: SHA256_COMMIT.to_owned(),
            },
            CardRef {
                kind: RefKind::Branch,
                value: format!("{BLANK}{BRANCH}{BLANK}"),
            },
            branch.clone(),
        ] {
            database
                .add_card_ref(repository(), created.id, reference)
                .unwrap();
        }
        database
            .remove_card_ref(repository(), created.id, &branch)
            .unwrap();

        assert_eq!(
            database.board(repository()).unwrap().cards[0].refs,
            [
                CardRef {
                    kind: RefKind::Commit,
                    value: COMMIT.to_owned(),
                },
                CardRef {
                    kind: RefKind::Commit,
                    value: SHA256_COMMIT.to_owned(),
                },
            ]
        );
    }

    #[test_case(RefKind::Commit, UPPERCASE_COMMIT ; "uppercase_commit")]
    #[test_case(RefKind::Commit, SHORT_COMMIT ; "abbreviated_commit")]
    #[test_case(RefKind::Branch, BLANK ; "blank_branch")]
    #[test_case(RefKind::ChangeRequest, BLANK ; "blank_change_request")]
    fn an_invalid_card_ref_is_refused(kind: RefKind, value: &str) {
        let (_temp, database) = open();
        let created = card(&database, FIRST);

        let error = database
            .add_card_ref(
                repository(),
                created.id,
                CardRef {
                    kind,
                    value: value.to_owned(),
                },
            )
            .unwrap_err();

        assert!(
            matches!(
                error,
                BoardError::InvalidCommit(_) | BoardError::EmptyRef(_)
            ),
            "{error}"
        );
        assert!(
            database.board(repository()).unwrap().cards[0]
                .refs
                .is_empty()
        );
    }

    #[test]
    fn every_write_bumps_its_repository_clock_once() {
        let (_temp, mut database) = open();
        let linked = session(&mut database);
        let commit = CardRef {
            kind: RefKind::Commit,
            value: COMMIT.to_owned(),
        };
        let mut expected = 0;
        assert_eq!(database.board_clock(repository()).unwrap(), expected);

        let backlog = lane(&database, 0);
        assert_ticked(&database, &mut expected);
        let created = database
            .create_lane(repository(), LANE_NAME, Placement::End)
            .unwrap();
        assert_ticked(&database, &mut expected);
        database
            .update_lane(
                repository(),
                created.id,
                LaneEdit {
                    name: Some(RENAMED.to_owned()),
                    done: Some(true),
                },
            )
            .unwrap();
        assert_ticked(&database, &mut expected);
        database
            .move_lane(repository(), created.id, Placement::Before(backlog))
            .unwrap();
        assert_ticked(&database, &mut expected);
        let card = card(&database, FIRST);
        assert_ticked(&database, &mut expected);
        let edited = database
            .update_card(repository(), card.id, card.revision, retitled())
            .unwrap();
        assert_ticked(&database, &mut expected);
        database
            .move_card(repository(), card.id, created.id, Placement::End)
            .unwrap();
        assert_ticked(&database, &mut expected);
        database
            .link_card_session(repository(), card.id, linked.id, LinkKind::Manual)
            .unwrap();
        assert_ticked(&database, &mut expected);
        database
            .unlink_card_session(repository(), card.id, linked.id)
            .unwrap();
        assert_ticked(&database, &mut expected);
        database
            .add_card_ref(repository(), card.id, commit.clone())
            .unwrap();
        assert_ticked(&database, &mut expected);
        database
            .remove_card_ref(repository(), card.id, &commit)
            .unwrap();
        assert_ticked(&database, &mut expected);
        database
            .update_card(repository(), card.id, edited.revision, retitled())
            .unwrap_err();
        assert_eq!(
            database.board_clock(repository()).unwrap(),
            expected,
            "{FAILED_WRITE_KEEPS_CLOCK}"
        );
        database.delete_card(repository(), card.id).unwrap();
        assert_ticked(&database, &mut expected);
        database
            .delete_lane(repository(), created.id, None)
            .unwrap();
        assert_ticked(&database, &mut expected);

        assert_eq!(
            database.board_clocks().unwrap(),
            HashMap::from([(REPOSITORY.to_owned(), expected)]),
            "{CLOCK_PER_REPOSITORY}"
        );
    }

    #[test_case(|database, repository, card, _| database.update_card(repository, card, ANY_REVISION, retitled()).map(drop) ; "update_card")]
    #[test_case(|database, repository, card, lane| database.move_card(repository, card, lane, Placement::End).map(drop) ; "move_card")]
    #[test_case(|database, repository, card, _| database.delete_card(repository, card) ; "delete_card")]
    #[test_case(|database, repository, card, _| database.link_card_session(repository, card, SessionId::generate(), LinkKind::Manual) ; "link_card_session")]
    #[test_case(|database, repository, card, _| database.unlink_card_session(repository, card, SessionId::generate()) ; "unlink_card_session")]
    #[test_case(|database, repository, card, _| database.add_card_ref(repository, card, CardRef { kind: RefKind::Branch, value: BRANCH.to_owned() }) ; "add_card_ref")]
    #[test_case(|database, repository, card, _| database.card_commits(repository, card).map(drop) ; "card_commits")]
    #[test_case(|database, repository, _, lane| database.update_lane(repository, lane, LaneEdit { name: Some(RENAMED.to_owned()), done: Some(true) }).map(drop) ; "update_lane")]
    #[test_case(|database, repository, _, lane| database.move_lane(repository, lane, Placement::End).map(drop) ; "move_lane")]
    #[test_case(|database, repository, _, lane| database.delete_lane(repository, lane, None) ; "delete_lane")]
    #[test_case(|database, repository, _, lane| database.create_card(repository, NewCard { title: FIRST.to_owned(), lane: Some(lane), ..NewCard::default() }).map(drop) ; "create_card_in_its_lane")]
    #[test_case(|database, repository, _, lane| database.create_lane(repository, LANE_NAME, Placement::Before(lane)).map(drop) ; "create_lane_beside_its_lane")]
    #[test_case(|database, repository, card, _| database.change_cards(repository, &[card], CardsChange::Delete) ; "change_cards")]
    fn another_repository_cannot_reach_a_board(attempt: Attempt) {
        let (_temp, database) = open();
        let created = card(&database, FIRST);
        let other = Path::new(OTHER_REPOSITORY);
        database.board(other).unwrap();
        let before = [
            database.board(repository()).unwrap(),
            database.board(other).unwrap(),
        ];

        let error = attempt(&database, other, created.id, created.lane).unwrap_err();

        assert!(
            matches!(
                error,
                BoardError::CardNotFound(_) | BoardError::LaneNotFound(_)
            ),
            "{error}"
        );
        assert_eq!(
            [
                database.board(repository()).unwrap(),
                database.board(other).unwrap()
            ],
            before,
            "{OTHER_REPOSITORY_UNCHANGED}"
        );
    }

    fn found(database: &SessionDatabase, card: CardId) -> Option<BoardCard> {
        database
            .board(repository())
            .unwrap()
            .cards
            .into_iter()
            .find(|found| found.id == card)
    }

    fn labelled(database: &SessionDatabase, title: &str, labels: &[&str]) -> BoardCard {
        database
            .create_card(
                repository(),
                NewCard {
                    title: title.to_owned(),
                    labels: labels.iter().map(|&label| label.to_owned()).collect(),
                    ..NewCard::default()
                },
            )
            .unwrap()
    }

    #[test]
    fn cards_moved_together_keep_their_order_and_those_already_there_stay() {
        let (_temp, database) = open();
        let first = card(&database, FIRST);
        card(&database, SECOND);
        let third = card(&database, THIRD);
        let todo = lane(&database, 1);
        let waiting = card_in(&database, LANE_NAME, Some(todo));
        let mut expected = database.board_clock(repository()).unwrap();

        database
            .change_cards(
                repository(),
                &[third.id, waiting.id, first.id, third.id],
                CardsChange::Move(todo),
            )
            .unwrap();

        assert_ticked(&database, &mut expected);
        assert_eq!(
            titles(&database, todo),
            [LANE_NAME, THIRD, FIRST],
            "{BULK_ORDER}"
        );
        assert_eq!(titles(&database, first.lane), [SECOND], "{BULK_ORDER}");
        assert_eq!(
            found(&database, waiting.id).unwrap().revision,
            waiting.revision,
            "{UNCHANGED_KEEPS_REVISION}"
        );
    }

    #[test]
    fn labels_are_added_to_and_removed_from_several_cards() {
        let (_temp, database) = open();
        let tagged = labelled(&database, FIRST, &[LABEL]);
        let plain = labelled(&database, SECOND, &[OTHER_LABEL]);

        database
            .change_cards(
                repository(),
                &[tagged.id, plain.id],
                CardsChange::AddLabel(format!(" {LABEL} ")),
            )
            .unwrap();

        let added = found(&database, tagged.id).unwrap();
        assert_eq!(added.labels, [LABEL]);
        assert_eq!(
            added.revision, tagged.revision,
            "{UNCHANGED_KEEPS_REVISION}"
        );
        assert_eq!(
            found(&database, plain.id).unwrap().labels,
            [OTHER_LABEL, LABEL]
        );

        database
            .change_cards(
                repository(),
                &[tagged.id, plain.id],
                CardsChange::RemoveLabel(LABEL.to_owned()),
            )
            .unwrap();

        assert!(found(&database, tagged.id).unwrap().labels.is_empty());
        assert_eq!(found(&database, plain.id).unwrap().labels, [OTHER_LABEL]);
    }

    #[test]
    fn several_cards_are_archived_and_restored() {
        let (_temp, database) = open();
        let first = card(&database, FIRST);
        let second = card(&database, SECOND);
        database
            .change_cards(repository(), &[first.id], CardsChange::Archive(true))
            .unwrap();
        let archived = found(&database, first.id).unwrap();

        database
            .change_cards(
                repository(),
                &[first.id, second.id],
                CardsChange::Archive(true),
            )
            .unwrap();

        assert_eq!(
            found(&database, first.id).unwrap(),
            archived,
            "{UNCHANGED_KEEPS_REVISION}"
        );
        assert!(found(&database, second.id).unwrap().archived_at.is_some());

        database
            .change_cards(
                repository(),
                &[first.id, second.id],
                CardsChange::Archive(false),
            )
            .unwrap();

        let board = database.board(repository()).unwrap();
        assert!(board.cards.iter().all(|card| card.archived_at.is_none()));
    }

    #[test]
    fn several_cards_are_deleted() {
        let (_temp, database) = open();
        let first = card(&database, FIRST);
        let second = card(&database, SECOND);
        card(&database, THIRD);

        database
            .change_cards(repository(), &[first.id, second.id], CardsChange::Delete)
            .unwrap();

        assert_eq!(titles(&database, first.lane), [THIRD]);
    }

    #[test_case(|card, _| (vec![card, CardId::generate()], CardsChange::Delete), |error| matches!(error, BoardError::CardNotFound(_)) ; "an_unknown_card")]
    #[test_case(|card, lane| (vec![card, CardId::generate()], CardsChange::Move(lane)), |error| matches!(error, BoardError::CardNotFound(_)) ; "a_move_with_an_unknown_card")]
    #[test_case(|card, _| (vec![card], CardsChange::Move(LaneId::generate())), |error| matches!(error, BoardError::LaneNotFound(_)) ; "an_unknown_lane")]
    #[test_case(|_, _| (Vec::new(), CardsChange::Delete), |error| matches!(error, BoardError::NoCards) ; "no_cards")]
    #[test_case(|_, _| ((0..=MAX_BULK_CARDS).map(|_| CardId::generate()).collect(), CardsChange::Delete), |error| matches!(error, BoardError::TooManyCards(_)) ; "too_many_cards")]
    #[test_case(|card, _| (vec![card], CardsChange::AddLabel(BLANK.to_owned())), |error| matches!(error, BoardError::EmptyLabel) ; "a_blank_label")]
    fn a_refused_change_to_several_cards_changes_none(
        attempt: BulkAttempt,
        refused: fn(&BoardError) -> bool,
    ) {
        let (_temp, database) = open();
        let created = card(&database, FIRST);
        let todo = lane(&database, 1);
        let before = database.board(repository()).unwrap();

        let (cards, change) = attempt(created.id, todo);
        let error = database
            .change_cards(repository(), &cards, change)
            .unwrap_err();

        assert!(refused(&error), "{error}");
        assert_eq!(
            database.board(repository()).unwrap(),
            before,
            "{ALL_OR_NOTHING}"
        );
        assert_eq!(
            database.board_clock(repository()).unwrap(),
            before.clock,
            "{FAILED_WRITE_KEEPS_CLOCK}"
        );
    }
}
