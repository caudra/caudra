//! The media a session shows its readers, read from the typed places a stored file can stand in:
//! the images and PDFs of its messages, the media its tools' results produced, and the images of
//! its unsent prompts. A hash a call's input or a tool's free-form answer names is no reference,
//! so no session gets another session's file by naming its hash.

use std::collections::{HashMap, HashSet};
use std::iter;
use std::sync::{Arc, Mutex, MutexGuard};

use caudra_providers::{
    DocumentSource, HistoryItem, HistoryItemKind, ImageSource, TokenUsage, resolve_history_head,
    unambiguous_transcript_history_items,
};
use caudra_storage::StateDir;
use caudra_storage::id::SessionId;
use caudra_storage::media::{MediaHash, StoredImage, StoredMedia};
use caudra_storage::sessions::{SessionDatabase, SessionError};
use tracing::warn;

use crate::session::live_media::{self, Served};
use crate::tools::native::batch::child_parent;
use crate::types::ToolOutput;
use crate::{StoredSession, history_tool_call_ids};

/// Saved sessions whose media this process keeps, each until its record changes.
const REMEMBERED_SESSIONS: usize = 32;

static REMEMBERED: Mutex<Vec<Remembered>> = Mutex::new(Vec::new());

struct Remembered {
    dir: StateDir,
    session: SessionId,
    write_version: i64,
    media: Arc<ShownMedia>,
}

fn remembered() -> MutexGuard<'static, Vec<Remembered>> {
    REMEMBERED.lock().unwrap_or_else(|error| error.into_inner())
}

/// What a session or a call shows, in the forms the media routes serve: every file as its bytes,
/// and a rendered page as a page too.
#[derive(Debug, Default)]
pub struct ShownMedia {
    pages: HashSet<MediaHash>,
    files: HashSet<MediaHash>,
}

impl ShownMedia {
    pub fn of_output(output: &ToolOutput) -> Self {
        let mut shown = Self::default();
        shown.output(output);
        shown
    }

    pub fn holds(&self, hash: &MediaHash, served: Served) -> bool {
        match served {
            Served::Page => self.pages.contains(hash),
            Served::File => self.files.contains(hash),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    pub fn extend(&mut self, other: Self) {
        self.pages.extend(other.pages);
        self.files.extend(other.files);
    }

    /// What the conversation the session stands at shows: its transcript across the seams
    /// compaction recorded, or guessed from store order over a single branch, the subagent
    /// streams a call it reaches launched, and the results of the calls those reach. The turns a
    /// rewind, revert or fork stepped away from stay stored for an undo and show nothing until it
    /// comes, and no seam is guessed across them, since the guess may lead to them. A result no
    /// reached call owns shows nothing: a run's results are its own until it stores its
    /// transcript, and [`live_media`] grants them while it runs.
    fn of_session(session: &StoredSession) -> Self {
        let messages = session.messages();
        let head = resolve_history_head(
            messages,
            session.meta.history_head,
            session.meta.pending_revert.is_some(),
        );
        let transcript = unambiguous_transcript_history_items(messages, head).unwrap_or_else(|error| {
            warn!(session_id = %session.id, %error, "showing no media of a conversation that cannot be read");
            Vec::new()
        });
        let mut shown = Self::default();
        shown.items(&transcript);
        let mut reached = history_tool_call_ids(&transcript);
        let launched_by: HashMap<&str, &str> = session
            .subagents()
            .iter()
            .filter_map(|task| {
                Some((
                    task.tool_use_id.as_str(),
                    task.parent_tool_use_id.as_deref()?,
                ))
            })
            .collect();
        let mut unreached: Vec<_> = session.subagent_messages().iter().collect();
        loop {
            let (launched, rest): (Vec<_>, Vec<_>) =
                unreached.into_iter().partition(|(stream, _)| {
                    ran_within(stream, &reached)
                        || launched_by
                            .get(stream.as_str())
                            .is_some_and(|call| ran_within(call, &reached))
                });
            if launched.is_empty() {
                break;
            }
            for (_, items) in launched {
                reached.extend(history_tool_call_ids(items));
                shown.items(items);
            }
            unreached = rest;
        }
        for (call, output) in session.tool_outputs() {
            if ran_within(call, &reached) {
                shown.output(output);
            }
        }
        let meta = &session.meta;
        meta.input_draft_images
            .iter()
            .chain(
                meta.queued_messages
                    .iter()
                    .chain(&meta.held_queued_messages)
                    .flat_map(|prompt| &prompt.images),
            )
            .for_each(|image| shown.stored_image(image));
        shown
    }

    fn output(&mut self, output: &ToolOutput) {
        match output {
            ToolOutput::HtmlRender { media, .. } => {
                self.pages.insert(media.sha256.clone());
                self.file(media);
            }
            ToolOutput::SvgRender { media, .. } => self.file(media),
            ToolOutput::Image { source, .. } => self.image(source),
            ToolOutput::SavedImage { media, .. } => media.iter().for_each(|media| self.file(media)),
            ToolOutput::Sheet(sheet) => {
                self.file(&sheet.media);
                sheet.before_media.iter().for_each(|media| self.file(media));
            }
            ToolOutput::Drawing(drawing) => {
                self.file(&drawing.media);
                drawing
                    .before_media
                    .iter()
                    .for_each(|media| self.file(media));
            }
            ToolOutput::Graph(graph) => graph
                .media
                .iter()
                .chain(&graph.before_media)
                .for_each(|media| self.file(media)),
            ToolOutput::Batch { entries, .. } => entries
                .iter()
                .filter_map(|entry| entry.output.as_ref())
                .for_each(|output| self.output(output)),
            ToolOutput::Code(code) => code
                .calls
                .iter()
                .filter_map(|call| call.hosted.as_ref()?.output.as_ref())
                .for_each(|output| self.output(output)),
            _ => {}
        }
    }

    fn items(&mut self, items: &[HistoryItem]) {
        for item in items {
            match &item.kind {
                HistoryItemKind::User {
                    images, documents, ..
                }
                | HistoryItemKind::ToolResult {
                    images, documents, ..
                } => {
                    images.iter().for_each(|image| self.image(image));
                    documents
                        .iter()
                        .for_each(|document| self.document(document));
                }
                _ => {}
            }
        }
    }

    fn image(&mut self, image: &ImageSource) {
        image.stored().iter().for_each(|media| self.file(media));
    }

    fn document(&mut self, document: &DocumentSource) {
        document.stored.iter().for_each(|media| self.file(media));
    }

    fn stored_image(&mut self, image: &StoredImage) {
        if let StoredImage::Media { media, .. } = image {
            self.file(media);
        }
    }

    fn file(&mut self, media: &StoredMedia) {
        self.files.insert(media.sha256.clone());
    }
}

/// Whether the saved `session` shows `hash` in a form `served` serves. A session whose stored
/// rows never name the hash is answered without being loaded.
pub fn saved_session_shows(
    database: &SessionDatabase,
    session: SessionId,
    hash: &MediaHash,
    served: Served,
) -> Result<bool, SessionError> {
    let Some(write_version) = database.write_version(session)? else {
        return Ok(false);
    };
    let dir = database.state_dir();
    if let Some(media) = remembered().iter().find(|kept| {
        kept.dir == *dir && kept.session == session && kept.write_version == write_version
    }) {
        return Ok(media.media.holds(hash, served));
    }
    if !database.references_media_in_session(hash, session)? {
        return Ok(false);
    }
    let (stored, cursor) =
        database.load_with_cursor::<HistoryItem, TokenUsage, ToolOutput>(session)?;
    let media = Arc::new(ShownMedia::of_session(&stored));
    let shown = media.holds(hash, served);
    remember(Remembered {
        dir: dir.clone(),
        session,
        write_version: cursor.write_version(),
        media,
    });
    Ok(shown)
}

/// Whether `session` already shows `hash` as a file: in what a call it runs here published, or in
/// its saved record. A prompt from a controller may name a stored file by reference only then, so
/// a controller that knows the hash of another session's file gets no copy of it.
pub fn session_shows_file(dir: &StateDir, session: SessionId, hash: &MediaHash) -> bool {
    if live_media::publishers(dir, hash, Served::File).contains(&session) {
        return true;
    }
    SessionDatabase::open_read_only(dir)
        .and_then(|database| saved_session_shows(&database, session, hash, Served::File))
        .unwrap_or_else(|error| {
            warn!(session_id = %session, %error, "showing no media of a saved session that cannot be read");
            false
        })
}

/// Whether any saved session `visible` lets through shows `hash` in a form `served` serves, the
/// most recently updated first. A session that cannot be read shows nothing, so it refuses only
/// what it alone would show.
pub fn saved_sessions_show(
    database: &SessionDatabase,
    hash: &MediaHash,
    served: Served,
    visible: impl Fn(SessionId) -> bool,
) -> Result<bool, SessionError> {
    for session in database.sessions_newest_first()? {
        if !visible(session) {
            continue;
        }
        match saved_session_shows(database, session, hash, served) {
            Ok(true) => return Ok(true),
            Ok(false) => {}
            Err(error) => {
                warn!(session_id = %session, %error, "showing no media of a saved session that cannot be read");
            }
        }
    }
    Ok(false)
}

/// Whether a subagent's stream in `session` holds `call`, or the call that ran it.
pub(crate) fn subagents_hold(session: &StoredSession, call: &str) -> bool {
    session
        .subagent_messages()
        .values()
        .any(|items| ran_within(call, &history_tool_call_ids(items)))
}

/// Whether `call` is one of `calls` or a call one of them ran, at any depth.
fn ran_within(call: &str, calls: &HashSet<String>) -> bool {
    iter::successors(Some(call), |call| child_parent(call)).any(|call| calls.contains(call))
}

fn remember(kept: Remembered) {
    let mut remembered = remembered();
    remembered.retain(|other| !(other.dir == kept.dir && other.session == kept.session));
    if remembered.len() >= REMEMBERED_SESSIONS {
        remembered.remove(0);
    }
    remembered.push(kept);
}
