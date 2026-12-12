//! `POST /api/library/unpack`: reads an upload, a zip archive or the files
//! of a folder, into the skills, system prompt profiles and commands it
//! holds, each with the kind it was taken for and why, and what would keep
//! it from saving. It saves nothing.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io::{Cursor, Read};
use std::str;
use std::sync::{Arc, LazyLock};

use axum::Json;
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use caudra_agent::prompt::profile::{PROFILE_DIR, PROFILE_EXTENSION};
use caudra_agent::tools::native::skill::{SKILL_FILE, parse_frontmatter};
use http::header::CONTENT_TYPE;
use http::{HeaderMap, StatusCode};
use serde::de::{IgnoredAny, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use thiserror::Error;
use tokio::sync::Semaphore;
use zip::ZipArchive;

use super::blocking;
use super::hub_env::{INVALID_BODY_KIND, TOO_LARGE_KIND};
use super::hub_provider_accounts::unreadable;
use crate::manage::library::store::{self, EntryFile, Kind, LibraryError, MAX_SKILL_BYTES};
use crate::manage::library::{FileReply, file_reply, library_error_kind};
use crate::precondition::refused;
use crate::routes::AppState;

pub(crate) const LIBRARY_UNPACK_PATH: &str = "/api/library/unpack";
const MIB: usize = 1024 * 1024;
/// The largest upload read: a zip, or files in base64 with room for the
/// JSON around them.
const UNPACK_BODY_LIMIT: usize = 72 * MIB;
/// The most bytes the files of an upload hold together, unpacked.
const MAX_UNPACKED_BYTES: u64 = 64 * MIB as u64;
/// The most files an upload holds, beside those it skips unread.
const MAX_UNPACKED_FILES: usize = 1024;
/// The most entries an upload lists, folders and skipped files among them.
const MAX_LISTED: usize = 4 * MAX_UNPACKED_FILES;
/// The longest path of an upload, in bytes, and the most folders deep it
/// sits.
const MAX_PATH_BYTES: usize = 4096;
const MAX_PATH_DEPTH: usize = 64;
/// How many uploads the server unpacks at once.
const MAX_UNPACKS: usize = 2;
const BUSY_KIND: &str = "busy";
/// What ends a zip: its end of central directory record, at most a comment
/// before the end, and, for zip64, the locator before it that says where
/// the zip64 record is.
const EOCD_SIGNATURE: &[u8] = b"PK\x05\x06";
const EOCD_BYTES: usize = 22;
const EOCD_ENTRIES_AT: usize = 10;
const MAX_ZIP_COMMENT: usize = u16::MAX as usize;
const ZIP64_LOCATOR_SIGNATURE: &[u8] = b"PK\x06\x07";
const ZIP64_LOCATOR_BYTES: usize = 20;
const ZIP64_RECORD_AT: usize = 8;
const ZIP64_RECORD_SIGNATURE: &[u8] = b"PK\x06\x06";
const ZIP64_ENTRIES_AT: usize = 32;
/// How many base64 characters carry each group of bytes.
const BASE64_GROUP_BYTES: u64 = 3;
const BASE64_GROUP_CHARS: u64 = 4;
const FILES_EXPECTED: &str = "a list of files";
const INVALID_ARCHIVE_KIND: &str = "invalid_archive";
const DUPLICATE_KIND: &str = "duplicate";
const ZIP_TYPES: [&str; 2] = ["application/zip", "application/x-zip-compressed"];
const MEDIA_TYPE_END: char = ';';
const SEPARATORS: [char; 2] = ['/', '\\'];
const PATH_SEPARATOR: &str = "/";
const CURRENT_DIRECTORY: &str = ".";
const PARENT_DIRECTORY: &str = "..";
const DRIVE_SUFFIX: char = ':';
const NUL: char = '\0';
const HIDDEN_PREFIX: char = '.';
const EXTENSION_SEPARATOR: char = '.';
/// What macOS and Windows add to a folder or archive.
const OS_JUNK: [&str; 4] = ["__MACOSX", ".DS_Store", "Thumbs.db", "desktop.ini"];
/// Hidden folders tools keep skills, profiles and commands under.
const TOOL_DIRS: [&str; 5] = [".agents", ".caudra", ".claude", ".config", ".opencode"];
const SKILLS_DIR: &str = "skills";
const COMMANDS_DIR: &str = "commands";
#[cfg(unix)]
const EXECUTABLE_BITS: u32 = 0o111;
const FRONTMATTER_OPEN: &str = "---\n";
const FRONTMATTER_CLOSE: &str = "\n---";
const KEY_SEPARATOR: char = ':';
const NAME_FIELD: &str = "name";
/// Frontmatter only a system prompt profile takes.
const PROFILE_KEYS: [&str; 4] = ["layout", "tools", "subagent_model", "subagent_thinking"];
const ARGUMENT_HINT_KEY: &str = "argument-hint";
const ARGUMENTS_PLACEHOLDER: &str = "$ARGUMENTS";
const HOLDS_SKILL_FILE: &str = "Its folder holds a SKILL.md";
const UNDER_SYSTEM_PROMPTS: &str = "It is in a system-prompts folder";
const UNDER_COMMANDS: &str = "It is in a commands folder";
const PROFILE_FRONTMATTER: &str =
    "Its frontmatter sets layout, tools or subagent settings, which only a profile takes";
const COMMAND_SIGNS: &str = "It takes $ARGUMENTS or an argument-hint, as a command does";
const NO_SIGN: &str = "Nothing in it says which kind it is, so it was taken for a command";
const SKILL_WITHOUT_FILE: &str = "It is in a skill folder without a SKILL.md";
const NOT_AN_ENTRY: &str = "It is not a Markdown file or part of a skill";
const NO_SKILL_NAME: &str =
    "The upload's top folder holds a SKILL.md without a name, so the skill has none";
const DUPLICATE: &str = "Another entry of the upload has this kind and name";
const UNSAFE_PATH: &str = "A path in the upload is absolute or climbs out with '..'";
const SYMLINK: &str = "The upload holds a symbolic link, which is never unpacked";
const ENCRYPTED: &str = "The upload holds an encrypted file";
const NOT_ZIP: &str = "The upload does not read as a zip archive";
const INVALID_BODY: &str = "Send a zip as application/zip, or {\"files\": [{\"path\": ..., \"content\": ...}]} with each file's content in base64";
static UNPACKING: Semaphore = Semaphore::const_new(MAX_UNPACKS);
static TOO_MANY_FILES: LazyLock<String> = LazyLock::new(|| {
    format!("An upload holds at most {MAX_UNPACKED_FILES} files, and lists at most {MAX_LISTED}")
});
static TOO_LARGE: LazyLock<String> = LazyLock::new(|| {
    format!(
        "An upload holds at most {} MiB once unpacked",
        MAX_UNPACKED_BYTES / MIB as u64
    )
});
static FILE_TOO_LARGE: LazyLock<String> = LazyLock::new(|| {
    format!(
        "A file of an upload holds at most {} MiB",
        MAX_SKILL_BYTES / MIB as u64
    )
});
static UPLOAD_TOO_LARGE: LazyLock<String> =
    LazyLock::new(|| format!("An upload is at most {} MiB", UNPACK_BODY_LIMIT / MIB));
static PATH_TOO_LONG: LazyLock<String> = LazyLock::new(|| {
    format!(
        "A path in the upload is longer than {MAX_PATH_BYTES} bytes or more than {MAX_PATH_DEPTH} folders deep"
    )
});
static BUSY: LazyLock<String> = LazyLock::new(|| {
    format!(
        "The server is unpacking {MAX_UNPACKS} uploads already. Send this one again once they are done"
    )
});

#[derive(Debug, Error, PartialEq, Eq)]
enum UnpackError {
    #[error("{}", *TOO_MANY_FILES)]
    TooManyFiles,
    #[error("{}", *TOO_LARGE)]
    TooLarge,
    #[error("{}", *FILE_TOO_LARGE)]
    FileTooLarge,
    #[error("{}", *PATH_TOO_LONG)]
    PathTooLong,
    #[error("{UNSAFE_PATH}")]
    UnsafePath,
    #[error("{SYMLINK}")]
    Symlink,
    #[error("{ENCRYPTED}")]
    Encrypted,
    #[error("{NOT_ZIP}")]
    NotZip,
    #[error("{INVALID_BODY}")]
    InvalidBody,
}

impl IntoResponse for UnpackError {
    fn into_response(self) -> Response {
        let (status, kind) = match self {
            Self::TooManyFiles | Self::TooLarge | Self::FileTooLarge => {
                (StatusCode::PAYLOAD_TOO_LARGE, TOO_LARGE_KIND)
            }
            Self::UnsafePath
            | Self::PathTooLong
            | Self::Symlink
            | Self::Encrypted
            | Self::NotZip => (StatusCode::UNPROCESSABLE_ENTITY, INVALID_ARCHIVE_KIND),
            Self::InvalidBody => (StatusCode::BAD_REQUEST, INVALID_BODY_KIND),
        };
        refused(status, &self.to_string(), kind)
    }
}

/// How sure the kind of a proposed entry is: `certain` from where it was,
/// `guessed` from what it says.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Guess {
    Certain,
    Guessed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct ProposedProblem {
    kind: &'static str,
    message: String,
}

/// One entry the upload holds, as it would save.
#[derive(Debug)]
struct Proposal {
    kind: Kind,
    name: String,
    /// Where it was in the upload: a skill's folder, else its file.
    source: String,
    files: Vec<EntryFile>,
    guess: Guess,
    reason: &'static str,
    problems: Vec<ProposedProblem>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
struct Skipped {
    path: String,
    reason: &'static str,
}

#[derive(Debug)]
struct Unpacked {
    entries: Vec<Proposal>,
    skipped: Vec<Skipped>,
}

#[derive(Serialize)]
struct ProposalReply {
    kind: Kind,
    name: String,
    source: String,
    files: Vec<FileReply>,
    guess: Guess,
    reason: &'static str,
    problems: Vec<ProposedProblem>,
}

#[derive(Serialize)]
struct UnpackReply {
    entries: Vec<ProposalReply>,
    skipped: Vec<Skipped>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Upload {
    files: SentFiles,
}

/// The files of an upload, those past [`MAX_LISTED`] skipped unread.
struct SentFiles {
    files: Vec<UploadedFile>,
    overflowed: bool,
}

impl<'de> Deserialize<'de> for SentFiles {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_seq(SentFilesVisitor)
    }
}

struct SentFilesVisitor;

impl<'de> Visitor<'de> for SentFilesVisitor {
    type Value = SentFiles;

    fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        formatter.write_str(FILES_EXPECTED)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<SentFiles, A::Error> {
        let mut files = Vec::new();
        while files.len() < MAX_LISTED {
            match seq.next_element()? {
                Some(file) => files.push(file),
                None => {
                    return Ok(SentFiles {
                        files,
                        overflowed: false,
                    });
                }
            }
        }
        let mut overflowed = false;
        while seq.next_element::<IgnoredAny>()?.is_some() {
            overflowed = true;
        }
        Ok(SentFiles { files, overflowed })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UploadedFile {
    /// The path the browser reports, relative to what was picked.
    path: String,
    /// In base64.
    content: String,
}

/// One file of an upload, by its path's parts, with where to read it.
struct Listed<C> {
    segments: Vec<String>,
    executable: bool,
    content: C,
}

/// Where a file sits, by the nearest folder that says what it holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Placement {
    Profiles,
    Commands,
    /// In a folder of a `skills` folder that holds no `SKILL.md`.
    SkillFolder,
}

/// The bytes read so far, held under [`MAX_UNPACKED_BYTES`].
#[derive(Default)]
struct Budget {
    read: u64,
}

impl Budget {
    /// `content` as `read` gives it, at most one byte past what fits,
    /// refused past a file's or the upload's limit.
    fn take<C>(
        &mut self,
        read: &mut impl FnMut(C, u64) -> Result<Vec<u8>, UnpackError>,
        content: C,
    ) -> Result<Vec<u8>, UnpackError> {
        let left = MAX_UNPACKED_BYTES - self.read;
        let bytes = read(content, left.min(MAX_SKILL_BYTES))?;
        let size = bytes.len() as u64;
        if size > MAX_SKILL_BYTES {
            return Err(UnpackError::FileTooLarge);
        }
        if size > left {
            return Err(UnpackError::TooLarge);
        }
        self.read += size;
        Ok(bytes)
    }
}

impl Proposal {
    fn new(
        kind: Kind,
        name: String,
        source: String,
        mut files: Vec<EntryFile>,
        guess: Guess,
        reason: &'static str,
    ) -> Self {
        files.sort_by(|left, right| left.path.cmp(&right.path));
        let problems = problems_of(kind, &name, &files);
        Self {
            kind,
            name,
            source,
            files,
            guess,
            reason,
            problems,
        }
    }

    /// A profile or command `name`, its one file `bytes`.
    fn single(
        kind: Kind,
        name: String,
        source: String,
        bytes: Vec<u8>,
        (guess, reason): (Guess, &'static str),
    ) -> Self {
        let file = EntryFile {
            path: store::single_file_name(&name),
            executable: false,
            bytes,
        };
        Self::new(kind, name, source, vec![file], guess, reason)
    }

    fn reply(self) -> ProposalReply {
        ProposalReply {
            kind: self.kind,
            name: self.name,
            source: self.source,
            files: self
                .files
                .iter()
                .map(|file| file_reply(file, true))
                .collect(),
            guess: self.guess,
            reason: self.reason,
            problems: self.problems,
        }
    }
}

pub(crate) fn routes() -> Router<Arc<AppState>> {
    Router::new().route(LIBRARY_UNPACK_PATH, post(unpack))
}

/// `POST /api/library/unpack`: a zip as `application/zip`, or the files of
/// a folder as JSON, refused while [`MAX_UNPACKS`] others are read.
async fn unpack(headers: HeaderMap, body: Body) -> Response {
    let Ok(_unpacking) = UNPACKING.try_acquire() else {
        return refused(StatusCode::TOO_MANY_REQUESTS, &BUSY, BUSY_KIND);
    };
    let Ok(body) = to_bytes(body, UNPACK_BODY_LIMIT).await else {
        return refused(
            StatusCode::PAYLOAD_TOO_LARGE,
            &UPLOAD_TOO_LARGE,
            TOO_LARGE_KIND,
        );
    };
    let zipped = headers
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(MEDIA_TYPE_END).next())
        .is_some_and(|media| {
            ZIP_TYPES
                .iter()
                .any(|zip| media.trim().eq_ignore_ascii_case(zip))
        });
    let unpacked = blocking(move || match zipped {
        true => unpack_zip(&body),
        false => serde_json::from_slice::<Upload>(&body)
            .map_err(|_| UnpackError::InvalidBody)
            .and_then(|upload| unpack_sent(upload.files)),
    })
    .await;
    match unpacked {
        Ok(Ok(Unpacked { entries, skipped })) => {
            tracing::info!(
                entries = entries.len(),
                skipped = skipped.len(),
                zipped,
                "unpacked an upload"
            );
            Json(UnpackReply {
                entries: entries.into_iter().map(Proposal::reply).collect(),
                skipped,
            })
            .into_response()
        }
        Ok(Err(error)) => {
            tracing::info!(%error, zipped, "refused an upload to unpack");
            error.into_response()
        }
        Err(error) => unreadable(&error),
    }
}

/// The entries the zip `bytes` holds, never decompressing more of a file
/// than fits, whatever size the archive declares, nor listing an archive
/// that declares more entries than an upload lists.
fn unpack_zip(bytes: &[u8]) -> Result<Unpacked, UnpackError> {
    let declared = declared_entries(bytes).ok_or(UnpackError::NotZip)?;
    if declared > MAX_LISTED as u64 {
        return Err(UnpackError::TooManyFiles);
    }
    let mut archive = ZipArchive::new(Cursor::new(bytes)).map_err(|_| UnpackError::NotZip)?;
    if archive.len() > MAX_LISTED {
        return Err(UnpackError::TooManyFiles);
    }
    let mut listed = Vec::new();
    for index in 0..archive.len() {
        let entry = archive
            .by_index_data(index)
            .map_err(|_| UnpackError::NotZip)?;
        let name = entry.name().map_err(|_| UnpackError::NotZip)?;
        let segments = segments_of(&name)?;
        if entry.is_symlink() {
            return Err(UnpackError::Symlink);
        }
        if entry.encrypted() {
            return Err(UnpackError::Encrypted);
        }
        let Some(segments) = segments.filter(|_| !entry.is_dir()) else {
            continue;
        };
        listed.push(Listed {
            segments,
            executable: is_executable(entry.unix_mode()),
            content: index,
        });
    }
    classify(listed, |index, limit| {
        let file = archive.by_index(index).map_err(|_| UnpackError::NotZip)?;
        let mut bytes = Vec::new();
        file.take(limit + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| UnpackError::NotZip)?;
        Ok(bytes)
    })
}

/// How many entries the zip `bytes` declares in the record that ends it,
/// or in its zip64 record, `None` when it has no such record.
fn declared_entries(bytes: &[u8]) -> Option<u64> {
    let last = bytes.len().checked_sub(EOCD_BYTES)?;
    let first = last.saturating_sub(MAX_ZIP_COMMENT);
    let end = (first..=last)
        .rev()
        .find(|at| bytes[*at..].starts_with(EOCD_SIGNATURE))?;
    let entries = u16::from_le_bytes(
        bytes
            .get(end + EOCD_ENTRIES_AT..)?
            .first_chunk::<2>()?
            .to_owned(),
    );
    let locator = end.checked_sub(ZIP64_LOCATOR_BYTES);
    let Some(locator) = locator
        .filter(|at| entries == u16::MAX && bytes[*at..].starts_with(ZIP64_LOCATOR_SIGNATURE))
    else {
        return Some(entries.into());
    };
    let record = usize::try_from(u64_at(bytes, locator + ZIP64_RECORD_AT)?).ok()?;
    if !bytes.get(record..)?.starts_with(ZIP64_RECORD_SIGNATURE) {
        return None;
    }
    u64_at(bytes, record + ZIP64_ENTRIES_AT)
}

/// The little-endian number at `at` of `bytes`.
fn u64_at(bytes: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(
        bytes.get(at..)?.first_chunk::<8>()?.to_owned(),
    ))
}

#[cfg(unix)]
fn is_executable(mode: Option<u32>) -> bool {
    mode.is_some_and(|mode| mode & EXECUTABLE_BITS != 0)
}

/// Off Unix no file is executable, as a write keeps it.
#[cfg(not(unix))]
fn is_executable(_: Option<u32>) -> bool {
    false
}

/// The entries the files of a folder hold, none executable, never decoding
/// more of a file than fits.
fn unpack_sent(sent: SentFiles) -> Result<Unpacked, UnpackError> {
    if sent.overflowed {
        return Err(UnpackError::TooManyFiles);
    }
    let mut listed = Vec::new();
    for file in sent.files {
        let Some(segments) = segments_of(&file.path)? else {
            continue;
        };
        listed.push(Listed {
            segments,
            executable: false,
            content: file.content,
        });
    }
    classify(listed, |content: String, limit| {
        let encoded = content.as_bytes();
        let wanted = (limit + 1).div_ceil(BASE64_GROUP_BYTES) * BASE64_GROUP_CHARS;
        let read =
            usize::try_from(wanted).map_or(encoded.len(), |wanted| wanted.min(encoded.len()));
        let mut bytes = STANDARD
            .decode(&encoded[..read])
            .map_err(|_| UnpackError::InvalidBody)?;
        bytes.truncate(usize::try_from(limit + 1).unwrap_or(usize::MAX));
        Ok(bytes)
    })
}

/// The parts of `path`, `None` for a file the upload skips unread: hidden,
/// but for the folders tools keep entries under, or junk an OS adds.
fn segments_of(path: &str) -> Result<Option<Vec<String>>, UnpackError> {
    if path.starts_with(SEPARATORS) || path.contains(NUL) {
        return Err(UnpackError::UnsafePath);
    }
    if path.len() > MAX_PATH_BYTES {
        return Err(UnpackError::PathTooLong);
    }
    let segments: Vec<&str> = path
        .split(SEPARATORS)
        .filter(|segment| !segment.is_empty() && *segment != CURRENT_DIRECTORY)
        .collect();
    if segments.len() > MAX_PATH_DEPTH {
        return Err(UnpackError::PathTooLong);
    }
    if segments.contains(&PARENT_DIRECTORY)
        || segments
            .first()
            .is_some_and(|first| first.ends_with(DRIVE_SUFFIX))
    {
        return Err(UnpackError::UnsafePath);
    }
    let last = segments.len().saturating_sub(1);
    let skipped = segments.iter().enumerate().any(|(index, segment)| {
        OS_JUNK.contains(segment)
            || (segment.starts_with(HIDDEN_PREFIX)
                && (index == last || !TOOL_DIRS.contains(segment)))
    });
    Ok((!skipped && !segments.is_empty())
        .then(|| segments.into_iter().map(str::to_owned).collect()))
}

/// Sorts `listed` into skills, profiles and commands, reading through
/// `read`, which gives a file's bytes and at most one past the limit it is
/// given.
fn classify<C>(
    listed: Vec<Listed<C>>,
    mut read: impl FnMut(C, u64) -> Result<Vec<u8>, UnpackError>,
) -> Result<Unpacked, UnpackError> {
    if listed.len() > MAX_UNPACKED_FILES {
        return Err(UnpackError::TooManyFiles);
    }
    let roots: BTreeSet<&[String]> = listed
        .iter()
        .filter(|item| item.segments.last().is_some_and(|name| name == SKILL_FILE))
        .map(|item| &item.segments[..item.segments.len() - 1])
        .collect();
    let roots: Vec<Vec<String>> = roots
        .iter()
        .filter(|root| {
            !roots
                .iter()
                .any(|other| other.len() < root.len() && root.starts_with(other))
        })
        .map(|root| root.to_vec())
        .collect();
    let mut budget = Budget::default();
    let mut skills: BTreeMap<&[String], Vec<EntryFile>> = BTreeMap::new();
    let mut entries = Vec::new();
    let mut skipped = Vec::new();
    for item in listed {
        let path = item.segments.join(PATH_SEPARATOR);
        if let Some(root) = roots.iter().find(|root| item.segments.starts_with(root)) {
            let bytes = budget.take(&mut read, item.content)?;
            skills.entry(root.as_slice()).or_default().push(EntryFile {
                path: item.segments[root.len()..].join(PATH_SEPARATOR),
                executable: item.executable,
                bytes,
            });
            continue;
        }
        let (file_name, dirs) = item.segments.split_last().ok_or(UnpackError::UnsafePath)?;
        let placement = placement(dirs);
        let reason = match (placement, markdown_stem(file_name)) {
            (Some(Placement::SkillFolder), _) => SKILL_WITHOUT_FILE,
            (_, None) => NOT_AN_ENTRY,
            (_, Some(name)) => {
                let bytes = budget.take(&mut read, item.content)?;
                let (kind, guess) = match placement {
                    Some(Placement::Profiles) => {
                        (Kind::Profile, (Guess::Certain, UNDER_SYSTEM_PROMPTS))
                    }
                    Some(Placement::Commands) => (Kind::Command, (Guess::Certain, UNDER_COMMANDS)),
                    _ => guessed(&bytes),
                };
                entries.push(Proposal::single(kind, name, path, bytes, guess));
                continue;
            }
        };
        skipped.push(Skipped { path, reason });
    }
    for (root, files) in skills {
        let name = match root.last() {
            Some(name) => Some(name.clone()),
            None => named_in_skill_file(&files),
        };
        match name {
            Some(name) => entries.push(Proposal::new(
                Kind::Skill,
                name,
                root.join(PATH_SEPARATOR),
                files,
                Guess::Certain,
                HOLDS_SKILL_FILE,
            )),
            None => skipped.extend(files.into_iter().map(|file| Skipped {
                path: file.path,
                reason: NO_SKILL_NAME,
            })),
        }
    }
    entries.sort_by(|left, right| {
        (left.kind, &left.name, &left.source).cmp(&(right.kind, &right.name, &right.source))
    });
    let mut named: BTreeMap<(Kind, String), usize> = BTreeMap::new();
    for entry in &entries {
        *named.entry((entry.kind, entry.name.clone())).or_default() += 1;
    }
    for entry in &mut entries {
        if named[&(entry.kind, entry.name.clone())] > 1 {
            entry.problems.push(ProposedProblem {
                kind: DUPLICATE_KIND,
                message: DUPLICATE.to_owned(),
            });
        }
    }
    skipped.sort_by(|left, right| left.path.cmp(&right.path));
    Ok(Unpacked { entries, skipped })
}

/// Where the nearest folder of `dirs` that says what it holds places a
/// file in them.
fn placement(dirs: &[String]) -> Option<Placement> {
    dirs.iter()
        .enumerate()
        .rev()
        .find_map(|(index, dir)| match dir.as_str() {
            PROFILE_DIR => Some(Placement::Profiles),
            COMMANDS_DIR => Some(Placement::Commands),
            SKILLS_DIR if index + 1 < dirs.len() => Some(Placement::SkillFolder),
            _ => None,
        })
}

/// The name a Markdown file `file_name` gives a profile or command.
fn markdown_stem(file_name: &str) -> Option<String> {
    file_name
        .strip_suffix(PROFILE_EXTENSION)?
        .strip_suffix(EXTENSION_SEPARATOR)
        .filter(|stem| !stem.is_empty())
        .map(str::to_owned)
}

/// The kind a Markdown file outside a folder that says is taken for, by
/// what it says.
fn guessed(bytes: &[u8]) -> (Kind, (Guess, &'static str)) {
    let text = str::from_utf8(bytes).unwrap_or_default();
    let keys = frontmatter_keys(text);
    if PROFILE_KEYS.iter().any(|key| keys.contains(key)) {
        return (Kind::Profile, (Guess::Guessed, PROFILE_FRONTMATTER));
    }
    if keys.contains(ARGUMENT_HINT_KEY) || text.contains(ARGUMENTS_PLACEHOLDER) {
        return (Kind::Command, (Guess::Guessed, COMMAND_SIGNS));
    }
    (Kind::Command, (Guess::Guessed, NO_SIGN))
}

/// The keys at the top of `text`'s frontmatter, values or not.
fn frontmatter_keys(text: &str) -> BTreeSet<&str> {
    let Some(rest) = text.trim_start().strip_prefix(FRONTMATTER_OPEN) else {
        return BTreeSet::new();
    };
    let Some(end) = rest.find(FRONTMATTER_CLOSE) else {
        return BTreeSet::new();
    };
    rest[..end]
        .lines()
        .filter(|line| !line.starts_with(char::is_whitespace))
        .filter_map(|line| line.split_once(KEY_SEPARATOR))
        .map(|(key, _)| key.trim())
        .collect()
}

/// The name the frontmatter of the `SKILL.md` among `files` gives.
fn named_in_skill_file(files: &[EntryFile]) -> Option<String> {
    let skill_file = files.iter().find(|file| file.path == SKILL_FILE)?;
    let (frontmatter, _) = parse_frontmatter(str::from_utf8(&skill_file.bytes).ok()?);
    frontmatter.get(NAME_FIELD).cloned()
}

/// What keeps the entry `name` of `kind` that `files` make from saving, as
/// a write checks it.
fn problems_of(kind: Kind, name: &str, files: &[EntryFile]) -> Vec<ProposedProblem> {
    let layout: Vec<(&str, u64)> = files
        .iter()
        .map(|file| (file.path.as_str(), file.bytes.len() as u64))
        .collect();
    let checked = store::checked_layout(kind, &layout)
        .and_then(|()| store::describe(kind, name, files).map(drop));
    let mut problems: Vec<ProposedProblem> = [store::checked_name(kind, name), checked]
        .into_iter()
        .filter_map(Result::err)
        .map(|error: LibraryError| ProposedProblem {
            kind: library_error_kind(&error).1,
            message: error.to_string(),
        })
        .collect();
    problems.dedup_by(|later, earlier| later.kind == earlier.kind);
    problems
}

#[cfg(test)]
mod tests {
    use std::io::{Cursor, Write};

    use caudra_agent::tools::native::skill::SKILL_FILE;
    use test_case::test_case;
    use zip::ZipWriter;
    use zip::write::SimpleFileOptions;

    use axum::body::Body;
    use base64::Engine;
    use base64::engine::general_purpose::STANDARD;
    use http::{HeaderMap, StatusCode};
    use serde_json::json;

    use super::{
        COMMAND_SIGNS, DUPLICATE_KIND, EOCD_ENTRIES_AT, EOCD_SIGNATURE, Guess, HOLDS_SKILL_FILE,
        Kind, MAX_LISTED, MAX_PATH_BYTES, MAX_PATH_DEPTH, MAX_SKILL_BYTES, MAX_UNPACKED_BYTES,
        MAX_UNPACKS, MIB, NO_SIGN, NOT_AN_ENTRY, PROFILE_FRONTMATTER, Proposal, SKILL_WITHOUT_FILE,
        SentFiles, Skipped, UNDER_COMMANDS, UNDER_SYSTEM_PROMPTS, UNPACKING, UnpackError, Unpacked,
        Upload, UploadedFile, unpack, unpack_sent, unpack_zip,
    };

    const SKILL_TEXT: &str = "---\ndescription: Review the diff\n---\nRead the diff.\n";
    const MISNAMED_SKILL: &str = "---\nname: other\ndescription: Review\n---\nRead the diff.\n";
    const NAMED_SKILL: &str = "---\nname: review\ndescription: Review\n---\nRead the diff.\n";
    const PROFILE_TEXT: &str = "---\ndescription: Terse\n---\nAnswer in one line.\n";
    const BROKEN_PROFILE: &str = "---\nlayout: sideways\n---\nAnswer in one line.\n";
    const GUESSED_PROFILE: &str = "---\ndescription: Terse\ntools:\n  - read\n---\nBe brief.\n";
    const COMMAND_TEXT: &str = "---\ndescription: Deploy\n---\nDeploy now.\n";
    const ARGUMENTS_COMMAND: &str = "Deploy $ARGUMENTS\n";
    const HINTED_COMMAND: &str = "---\nargument-hint: <target>\n---\nDeploy it.\n";
    const SCRIPT_TEXT: &str = "#!/bin/sh\necho run\n";
    const NOTES_TEXT: &str = "Check the tests.\n";
    const SCRIPT_PATH: &str = "scripts/run.sh";
    const SKILL_NAME: &str = "review";
    const PROFILE_NAME: &str = "terse";
    const COMMAND_NAME: &str = "deploy";
    const EXECUTABLE_MODE: u32 = 0o755;
    const FILE_MODE: u32 = 0o644;
    const NESTED_SKILL_FILE: &str = "nested/SKILL.md";
    const NOTES_PATH: &str = "notes/tips.md";
    const SYMLINK_TARGET: &str = "../../etc/passwd";
    const CHUNK: usize = MIB;
    /// The bit of a zip header's flags that marks a file encrypted, and
    /// where the flags sit in a local and a central header.
    const ENCRYPTED_FLAG: u8 = 1;
    const LOCAL_HEADER: &[u8] = b"PK\x03\x04";
    const LOCAL_FLAGS_AT: usize = 6;
    const CENTRAL_HEADER: &[u8] = b"PK\x01\x02";
    const CENTRAL_FLAGS_AT: usize = 8;
    /// Where the record that ends a zip counts the entries on its disk.
    const EOCD_DISK_ENTRIES_AT: usize = 8;
    const NOT_BASE64: &str = "!not base64!";
    const INVALID_ENTRY_KIND: &str = "invalid_entry";
    const INVALID_PROFILE_KIND: &str = "invalid_profile";
    const INVALID_NAME_KIND: &str = "invalid_name";

    fn zipped(files: &[(&str, &[u8], u32)]) -> Vec<u8> {
        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        for (path, bytes, mode) in files {
            writer
                .start_file(*path, SimpleFileOptions::default().unix_permissions(*mode))
                .unwrap();
            writer.write_all(bytes).unwrap();
        }
        writer.finish().unwrap().into_inner()
    }

    fn text(files: &[(&'static str, &'static str)]) -> Vec<(&'static str, &'static [u8], u32)> {
        files
            .iter()
            .map(|(path, text)| (*path, text.as_bytes(), FILE_MODE))
            .collect()
    }

    /// A zip of one file `path` that holds `size` zero bytes, written a
    /// chunk at a time.
    fn zeros(paths: &[String], size: usize) -> Vec<u8> {
        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        let chunk = vec![0; CHUNK];
        for path in paths {
            writer
                .start_file(path.as_str(), SimpleFileOptions::default())
                .unwrap();
            for _ in 0..size / CHUNK {
                writer.write_all(&chunk).unwrap();
            }
        }
        writer.finish().unwrap().into_inner()
    }

    fn summary(unpacked: &Unpacked) -> Vec<(Kind, String, Guess, &'static str)> {
        unpacked
            .entries
            .iter()
            .map(|entry| (entry.kind, entry.name.clone(), entry.guess, entry.reason))
            .collect()
    }

    fn entry<'a>(unpacked: &'a Unpacked, kind: Kind, name: &str) -> &'a Proposal {
        unpacked
            .entries
            .iter()
            .find(|entry| entry.kind == kind && entry.name == name)
            .unwrap()
    }

    fn problem_kinds(proposal: &Proposal) -> Vec<&'static str> {
        proposal
            .problems
            .iter()
            .map(|problem| problem.kind)
            .collect()
    }

    #[test]
    fn a_zip_is_sorted_into_skills_profiles_and_commands() {
        let mut files = text(&[
            ("pack/skills/review/SKILL.md", SKILL_TEXT),
            ("pack/skills/review/nested/SKILL.md", SKILL_TEXT),
            ("pack/skills/review/notes/tips.md", NOTES_TEXT),
            ("pack/system-prompts/terse.md", PROFILE_TEXT),
            ("pack/.claude/commands/deploy.md", COMMAND_TEXT),
            ("pack/loose/argued.md", ARGUMENTS_COMMAND),
            ("pack/loose/hinted.md", HINTED_COMMAND),
            ("pack/loose/brief.md", GUESSED_PROFILE),
            ("pack/loose/plain.md", NOTES_TEXT),
            ("pack/skills/orphan/helper.md", NOTES_TEXT),
            ("pack/README.txt", NOTES_TEXT),
            ("__MACOSX/pack/._SKILL.md", NOTES_TEXT),
            ("pack/.DS_Store", NOTES_TEXT),
            ("pack/.git/config", NOTES_TEXT),
        ]);
        files.push((
            "pack/skills/review/scripts/run.sh",
            SCRIPT_TEXT.as_bytes(),
            EXECUTABLE_MODE,
        ));

        let unpacked = unpack_zip(&zipped(&files)).unwrap();

        assert_eq!(
            summary(&unpacked),
            [
                (
                    Kind::Skill,
                    SKILL_NAME.to_owned(),
                    Guess::Certain,
                    HOLDS_SKILL_FILE
                ),
                (
                    Kind::Profile,
                    "brief".to_owned(),
                    Guess::Guessed,
                    PROFILE_FRONTMATTER
                ),
                (
                    Kind::Profile,
                    PROFILE_NAME.to_owned(),
                    Guess::Certain,
                    UNDER_SYSTEM_PROMPTS
                ),
                (
                    Kind::Command,
                    "argued".to_owned(),
                    Guess::Guessed,
                    COMMAND_SIGNS
                ),
                (
                    Kind::Command,
                    COMMAND_NAME.to_owned(),
                    Guess::Certain,
                    UNDER_COMMANDS
                ),
                (
                    Kind::Command,
                    "hinted".to_owned(),
                    Guess::Guessed,
                    COMMAND_SIGNS
                ),
                (Kind::Command, "plain".to_owned(), Guess::Guessed, NO_SIGN),
            ]
        );
        let skill = entry(&unpacked, Kind::Skill, SKILL_NAME);
        assert_eq!(skill.source, "pack/skills/review");
        assert_eq!(
            skill
                .files
                .iter()
                .map(|file| (file.path.as_str(), file.executable))
                .collect::<Vec<_>>(),
            [
                (SKILL_FILE, false),
                (NESTED_SKILL_FILE, false),
                (NOTES_PATH, false),
                (SCRIPT_PATH, cfg!(unix)),
            ]
        );
        assert!(skill.problems.is_empty(), "{:?}", skill.problems);
        assert_eq!(
            unpacked.skipped,
            [
                Skipped {
                    path: "pack/README.txt".to_owned(),
                    reason: NOT_AN_ENTRY
                },
                Skipped {
                    path: "pack/skills/orphan/helper.md".to_owned(),
                    reason: SKILL_WITHOUT_FILE
                },
            ]
        );
    }

    #[test]
    fn an_upload_of_a_folder_is_sorted_and_never_executable() {
        let sent = |path: &str, text: &str| UploadedFile {
            path: path.to_owned(),
            content: STANDARD.encode(text),
        };

        let unpacked = unpack_sent(SentFiles {
            files: vec![
                sent("review/SKILL.md", SKILL_TEXT),
                sent("review/scripts/run.sh", SCRIPT_TEXT),
                sent("prompts/system-prompts/terse.md", PROFILE_TEXT),
            ],
            overflowed: false,
        })
        .unwrap();

        let skill = entry(&unpacked, Kind::Skill, SKILL_NAME);
        assert!(skill.files.iter().all(|file| !file.executable));
        assert_eq!(skill.files.len(), 2);
        assert_eq!(
            entry(&unpacked, Kind::Profile, PROFILE_NAME).files[0].bytes,
            PROFILE_TEXT.as_bytes()
        );
    }

    #[test]
    fn a_skill_file_at_the_top_takes_the_name_it_gives() {
        let unpacked = unpack_zip(&zipped(&text(&[(SKILL_FILE, NAMED_SKILL)]))).unwrap();

        assert_eq!(entry(&unpacked, Kind::Skill, SKILL_NAME).source, "");
    }

    #[test]
    fn what_keeps_an_entry_from_saving_is_reported_with_it() {
        let unpacked = unpack_zip(&zipped(&text(&[
            ("review/SKILL.md", MISNAMED_SKILL),
            ("system-prompts/terse.md", BROKEN_PROFILE),
            ("system-prompts/has.dot.md", PROFILE_TEXT),
            ("commands/deploy.md", COMMAND_TEXT),
            (".claude/commands/deploy.md", COMMAND_TEXT),
        ])))
        .unwrap();

        assert_eq!(
            problem_kinds(entry(&unpacked, Kind::Skill, SKILL_NAME)),
            [INVALID_ENTRY_KIND]
        );
        assert_eq!(
            problem_kinds(entry(&unpacked, Kind::Profile, PROFILE_NAME)),
            [INVALID_PROFILE_KIND]
        );
        assert_eq!(
            problem_kinds(entry(&unpacked, Kind::Profile, "has.dot")),
            [INVALID_NAME_KIND]
        );
        let duplicates: Vec<Vec<&str>> = unpacked
            .entries
            .iter()
            .filter(|entry| entry.kind == Kind::Command)
            .map(problem_kinds)
            .collect();
        assert_eq!(duplicates, [[DUPLICATE_KIND], [DUPLICATE_KIND]]);
    }

    #[test_case("../escape.md" ; "parent")]
    #[test_case("/etc/escape.md" ; "absolute")]
    #[test_case("pack/../../escape.md" ; "climbs_out")]
    #[test_case("C:/escape.md" ; "drive")]
    #[test_case("pack\\..\\escape.md" ; "backslashes")]
    fn an_unsafe_path_refuses_the_upload(path: &'static str) {
        let refused = unpack_zip(&zipped(&text(&[(path, COMMAND_TEXT)])));

        assert_eq!(refused.unwrap_err(), UnpackError::UnsafePath);
    }

    #[test]
    fn a_symbolic_link_refuses_the_upload() {
        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        writer
            .add_symlink(
                "review/secret",
                SYMLINK_TARGET,
                SimpleFileOptions::default(),
            )
            .unwrap();
        let archive = writer.finish().unwrap().into_inner();

        assert_eq!(unpack_zip(&archive).unwrap_err(), UnpackError::Symlink);
    }

    #[test]
    fn an_encrypted_file_refuses_the_upload() {
        let mut archive = zipped(&text(&[("commands/deploy.md", COMMAND_TEXT)]));
        for (header, flags_at) in [
            (LOCAL_HEADER, LOCAL_FLAGS_AT),
            (CENTRAL_HEADER, CENTRAL_FLAGS_AT),
        ] {
            let at = archive
                .windows(header.len())
                .position(|window| window == header)
                .unwrap();
            archive[at + flags_at] |= ENCRYPTED_FLAG;
        }

        assert_eq!(unpack_zip(&archive).unwrap_err(), UnpackError::Encrypted);
    }

    #[test]
    fn a_file_past_its_limit_is_refused_unread() {
        let size = 8 * MAX_SKILL_BYTES as usize;
        let archive = zeros(&[format!("review/{SKILL_FILE}")], size);
        assert!(archive.len() < size / 100, "{}", archive.len());

        assert_eq!(unpack_zip(&archive).unwrap_err(), UnpackError::FileTooLarge);
    }

    #[test]
    fn an_upload_past_its_limit_is_refused() {
        let size = MAX_SKILL_BYTES as usize - CHUNK;
        let count = MAX_UNPACKED_BYTES as usize / size + 1;
        let paths: Vec<String> = (0..count).map(|index| format!("review/{index}")).collect();
        let mut archive_paths = paths;
        archive_paths.push(format!("review/{SKILL_FILE}"));

        let archive = zeros(&archive_paths, size);

        assert_eq!(unpack_zip(&archive).unwrap_err(), UnpackError::TooLarge);
    }

    #[test]
    fn what_is_not_a_zip_is_refused() {
        assert_eq!(
            unpack_zip(NOTES_TEXT.as_bytes()).unwrap_err(),
            UnpackError::NotZip
        );
    }

    #[test]
    fn an_archive_that_declares_too_many_entries_is_refused_unlisted() {
        let mut archive = zipped(&text(&[("commands/deploy.md", COMMAND_TEXT)]));
        let end = archive
            .windows(EOCD_SIGNATURE.len())
            .rposition(|window| window == EOCD_SIGNATURE)
            .unwrap();
        let declared = u16::try_from(MAX_LISTED + 1).unwrap().to_le_bytes();
        for at in [EOCD_DISK_ENTRIES_AT, EOCD_ENTRIES_AT] {
            archive[end + at..end + at + declared.len()].copy_from_slice(&declared);
        }

        assert_eq!(unpack_zip(&archive).unwrap_err(), UnpackError::TooManyFiles);
    }

    #[test]
    fn a_folder_of_more_files_than_an_upload_lists_is_refused() {
        let file = json!({ "path": NOTES_PATH, "content": STANDARD.encode(NOTES_TEXT) });
        let body = json!({ "files": vec![file; MAX_LISTED + 1] }).to_string();

        let upload: Upload = serde_json::from_str(&body).unwrap();

        assert_eq!(upload.files.files.len(), MAX_LISTED);
        assert_eq!(
            unpack_sent(upload.files).unwrap_err(),
            UnpackError::TooManyFiles
        );
    }

    #[test]
    fn a_sent_file_past_its_limit_is_refused_undecoded() {
        let mut content = STANDARD.encode(vec![0; MAX_SKILL_BYTES as usize + CHUNK]);
        content.push_str(NOT_BASE64);
        let sent = SentFiles {
            files: vec![UploadedFile {
                path: format!("review/{SKILL_FILE}"),
                content,
            }],
            overflowed: false,
        };

        assert_eq!(unpack_sent(sent).unwrap_err(), UnpackError::FileTooLarge);
    }

    #[test_case(&"a".repeat(MAX_PATH_BYTES + 1) ; "long")]
    #[test_case(&"a/".repeat(MAX_PATH_DEPTH + 1) ; "deep")]
    fn a_path_past_its_bounds_refuses_the_upload(path: &str) {
        let refused = unpack_zip(&zipped(&[(path, COMMAND_TEXT.as_bytes(), FILE_MODE)]));

        assert_eq!(refused.unwrap_err(), UnpackError::PathTooLong);
    }

    #[tokio::test]
    async fn an_upload_past_the_uploads_unpacking_is_refused_busy() {
        let _unpacking = UNPACKING
            .try_acquire_many(u32::try_from(MAX_UNPACKS).unwrap())
            .unwrap();

        let refused = unpack(HeaderMap::new(), Body::empty()).await;

        assert_eq!(refused.status(), StatusCode::TOO_MANY_REQUESTS);
    }
}
