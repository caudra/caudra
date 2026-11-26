use std::collections::HashSet;
use std::io::{ErrorKind, Read};
use std::path::Path as FilePath;
use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, State};
use caudra_files::fs::confined::{self, Root};
use caudra_files::fs::read::SaveError;
use caudra_files::search::engine::{MAX_FILE_SIZE, Query};
use caudra_files::search::replace::{Edit, EditError, Replacement};
use serde::{Deserialize, Serialize};

use super::files::hash;
use super::{Access, ApiError, run};
use crate::node::NodeState;

pub(super) const MAX_PREVIEW_MATCHES: usize = 1_000;
pub(super) const MAX_PREVIEW_BYTES: usize = 1024 * 1024;
const MAX_QUERY_BYTES: usize = 4096;
const MAX_APPLY_FILES: usize = 1_000;
const INVALID_QUERY: &str = "Provide a nonempty query and filters and replacement of at most 4096 bytes each, without NUL bytes";
const INVALID_FILES: &str = "Provide 1 to 1000 distinct files with SHA-256 expected_hash values";
/// Why a replacement left a file that another save or program held locked.
#[cfg(unix)]
pub(super) const BUSY: &str = "The file is busy. Another save or program holds a lock on it, and nothing was replaced. Try again in a moment.";

#[derive(Deserialize)]
pub(super) struct ReplaceRequest {
    query: String,
    replacement: String,
    #[serde(default)]
    regex: bool,
    #[serde(default)]
    case_sensitive: bool,
    #[serde(default)]
    whole_word: bool,
    #[serde(default)]
    include: String,
    #[serde(default)]
    exclude: String,
    #[serde(default)]
    include_ignored: bool,
}

impl ReplaceRequest {
    fn compile(&self) -> Result<Replacement, ApiError> {
        if self.query.is_empty()
            || [&self.query, &self.replacement, &self.include, &self.exclude]
                .into_iter()
                .any(|value| value.len() > MAX_QUERY_BYTES || value.contains('\0'))
        {
            return Err(ApiError::bad(INVALID_QUERY));
        }
        Replacement::new(
            &Query {
                text: self.query.clone(),
                regex: self.regex,
                case_sensitive: self.case_sensitive,
                whole_word: self.whole_word,
                include: self.include.clone(),
                hidden: self.include_ignored,
            },
            &self.exclude,
            self.replacement.clone(),
        )
        .map_err(ApiError::bad)
    }
}

#[derive(Deserialize)]
pub(super) struct ApplyRequest {
    #[serde(flatten)]
    query: ReplaceRequest,
    files: Vec<Target>,
}

#[derive(Deserialize)]
struct Target {
    path: String,
    expected_hash: String,
}

#[derive(Serialize)]
pub(super) struct PreviewReply {
    files: Vec<PreviewFile>,
    limit: usize,
    byte_limit: usize,
    truncated: bool,
}

#[derive(Serialize)]
struct PreviewFile {
    path: String,
    hash: String,
    matches: Vec<Edit>,
}

#[derive(Serialize)]
pub(super) struct ApplyReply {
    files: Vec<FileResult>,
}

#[derive(Serialize)]
struct FileResult {
    path: String,
    #[serde(flatten)]
    outcome: Outcome,
}

#[derive(Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum Outcome {
    Replaced { hash: String, count: usize },
    Stale,
    Skipped { reason: SkipReason },
    Failed { error: String },
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum SkipReason {
    Binary,
    TooLarge,
    Vanished,
    Ignored,
    Excluded,
    NoMatches,
    Unavailable,
}

fn read(root: &Root, path: &str, include_ignored: bool) -> Result<String, SkipReason> {
    let resolved = root.resolve(path, true).map_err(skip)?;
    if root.resolve(path, include_ignored).is_err() && resolved.exists() {
        return Err(SkipReason::Ignored);
    }
    let file = root.open(path).map_err(skip)?;
    if file.metadata().map_err(|_| SkipReason::Unavailable)?.len() > MAX_FILE_SIZE {
        return Err(SkipReason::TooLarge);
    }
    let mut bytes = Vec::new();
    file.take(MAX_FILE_SIZE + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| SkipReason::Unavailable)?;
    if bytes.len() as u64 > MAX_FILE_SIZE {
        return Err(SkipReason::TooLarge);
    }
    if bytes.contains(&0) {
        return Err(SkipReason::Binary);
    }
    String::from_utf8(bytes).map_err(|_| SkipReason::Binary)
}

fn skip(error: confined::Error) -> SkipReason {
    match error {
        confined::Error::TooLarge => SkipReason::TooLarge,
        confined::Error::Dangling => SkipReason::Vanished,
        confined::Error::Io(error) if error.kind() == ErrorKind::NotFound => SkipReason::Vanished,
        _ => SkipReason::Unavailable,
    }
}

pub(super) async fn preview(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Json(request): Json<ReplaceRequest>,
) -> Result<Json<PreviewReply>, ApiError> {
    let replacement = request.compile()?;
    run(state, id, Access::Read, move |root, _| {
        let mut reply = PreviewReply {
            files: Vec::new(),
            limit: MAX_PREVIEW_MATCHES,
            byte_limit: MAX_PREVIEW_BYTES,
            truncated: false,
        };
        let mut count = 0;
        let mut bytes = 0;
        for path in replacement.paths(root.path(), request.include_ignored) {
            let Ok(text) = read(root, &path, request.include_ignored) else {
                continue;
            };
            let mut matches = Vec::new();
            let complete = replacement
                .edits(&text, |edit| {
                    let size = edit.before.len() + edit.after.len();
                    if count == MAX_PREVIEW_MATCHES || bytes + size > MAX_PREVIEW_BYTES {
                        return false;
                    }
                    count += 1;
                    bytes += size;
                    matches.push(edit);
                    true
                })
                .map_err(ApiError::bad)?;
            if !matches.is_empty() {
                reply.files.push(PreviewFile {
                    path,
                    hash: hash(text.as_bytes()),
                    matches,
                });
            }
            if !complete {
                reply.truncated = true;
                break;
            }
        }
        Ok(Json(reply))
    })
    .await
}

pub(super) async fn apply(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<String>,
    Json(request): Json<ApplyRequest>,
) -> Result<Json<ApplyReply>, ApiError> {
    let replacement = request.query.compile()?;
    if request.files.is_empty() || request.files.len() > MAX_APPLY_FILES {
        return Err(ApiError::bad(INVALID_FILES));
    }
    run(state, id, Access::Write, move |root, _| {
        let mut targets = HashSet::new();
        for target in &request.files {
            if target.path.is_empty()
                || target.expected_hash.len() != 64
                || !target
                    .expected_hash
                    .bytes()
                    .all(|byte| byte.is_ascii_hexdigit())
            {
                return Err(ApiError::bad(INVALID_FILES));
            }
            let resolved = match root.resolve(&target.path, true) {
                Ok(path) => path,
                Err(confined::Error::Dangling) => root.entry_path(&target.path, true)?,
                Err(error) => return Err(error.into()),
            };
            if !targets.insert(resolved) {
                return Err(ApiError::bad(INVALID_FILES));
            }
        }
        let files = request
            .files
            .into_iter()
            .map(|target| {
                let outcome =
                    apply_file(root, &replacement, &target, request.query.include_ignored);
                FileResult {
                    path: target.path,
                    outcome,
                }
            })
            .collect();
        Ok(Json(ApplyReply { files }))
    })
    .await
}

fn apply_file(
    root: &Root,
    replacement: &Replacement,
    target: &Target,
    include_ignored: bool,
) -> Outcome {
    if !replacement.wanted(FilePath::new(&target.path)) {
        return Outcome::Skipped {
            reason: SkipReason::Excluded,
        };
    }
    let original = match read(root, &target.path, include_ignored) {
        Ok(text) => text,
        Err(reason) => return Outcome::Skipped { reason },
    };
    if hash(original.as_bytes()) != target.expected_hash {
        return Outcome::Stale;
    }
    let (contents, count) = match replacement.apply(&original) {
        Ok(changed) => changed,
        Err(error) => {
            return Outcome::Skipped {
                reason: match error {
                    EditError::TooLarge => SkipReason::TooLarge,
                    EditError::Utf8 => SkipReason::Binary,
                    EditError::Matcher(_) => SkipReason::Unavailable,
                },
            };
        }
    };
    if count == 0 {
        return Outcome::Skipped {
            reason: SkipReason::NoMatches,
        };
    }
    match root.write(&target.path, &contents, &original) {
        Ok(()) => Outcome::Replaced {
            hash: hash(contents.as_bytes()),
            count,
        },
        Err(confined::Error::Save(SaveError::Stale(_))) => Outcome::Stale,
        #[cfg(unix)]
        Err(confined::Error::Save(SaveError::Busy(_))) => Outcome::Failed {
            error: BUSY.to_owned(),
        },
        Err(error) => Outcome::Failed {
            error: error.to_string(),
        },
    }
}
