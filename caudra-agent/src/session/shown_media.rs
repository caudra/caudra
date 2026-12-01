//! The media a session shows its readers, read from the typed places a stored file can stand in:
//! the images and PDFs of its messages, the media its tools' results produced, and the images of
//! its unsent prompts. A hash a call's input or a tool's free-form answer names is no reference,
//! so no session gets another session's file by naming its hash.

use std::collections::HashSet;
use std::sync::{Arc, Mutex, MutexGuard};

use caudra_providers::{DocumentSource, HistoryItem, HistoryItemKind, ImageSource, TokenUsage};
use caudra_storage::StateDir;
use caudra_storage::id::SessionId;
use caudra_storage::media::{MediaHash, StoredImage, StoredMedia};
use caudra_storage::sessions::{SessionDatabase, SessionError};

use crate::StoredSession;
use crate::session::live_media::Served;
use crate::types::ToolOutput;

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

    fn of_session(session: &StoredSession) -> Self {
        let mut shown = Self::default();
        shown.items(session.messages());
        for items in session.subagent_messages().values() {
            shown.items(items);
        }
        for output in session.tool_outputs().values() {
            shown.output(output);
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
            ToolOutput::Image { source, .. } => self.image(source),
            ToolOutput::SavedImage { media, .. } => media.iter().for_each(|media| self.file(media)),
            ToolOutput::Sheet(sheet) => {
                self.file(&sheet.media);
                sheet.before_media.iter().for_each(|media| self.file(media));
            }
            ToolOutput::Drawing(drawing) => self.file(&drawing.media),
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

/// Whether any saved session `visible` lets through shows `hash` in a form `served` serves, the
/// most recently updated first.
pub fn saved_sessions_show(
    database: &SessionDatabase,
    hash: &MediaHash,
    served: Served,
    visible: impl Fn(SessionId) -> bool,
) -> Result<bool, SessionError> {
    for session in database.sessions_newest_first()? {
        if visible(session) && saved_session_shows(database, session, hash, served)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn remember(kept: Remembered) {
    let mut remembered = remembered();
    remembered.retain(|other| !(other.dir == kept.dir && other.session == kept.session));
    if remembered.len() >= REMEMBERED_SESSIONS {
        remembered.remove(0);
    }
    remembered.push(kept);
}
