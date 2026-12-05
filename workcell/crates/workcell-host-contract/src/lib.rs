#![forbid(unsafe_code)]

use std::{fmt, marker::PhantomData, ops::Deref};

use serde::{Deserialize, Deserializer, Serialize, de::SeqAccess};
use serde_json::Value;

pub const MAX_ID_BYTES: usize = 128;
pub const MAX_WORKSPACE_PATH_BYTES: usize = 4_096;
pub const MAX_PAGE_SIZE: u32 = 500;
pub const MAX_SNAPSHOT_FILES: usize = 50_000;
pub const MAX_SNAPSHOT_FILE_BYTES: u64 = 100 * 1_024 * 1_024;
pub const MAX_SNAPSHOT_TOTAL_BYTES: u64 = 512 * 1_024 * 1_024;
pub const MAX_SNAPSHOT_CAPTURE_ENTRIES: usize = 250_000;
pub const MAX_SNAPSHOT_CAPTURE_PATH_BYTES: u64 = 64 * 1_024 * 1_024;
pub const MAX_SNAPSHOT_STORAGE_BYTES: u64 = 2 * 1_024 * 1_024 * 1_024;
pub const MAX_SNAPSHOT_DEPTH: usize = 128;
pub const MAX_RECORD_SCOPE_PATHS: usize = 512;
pub const MAX_RECORD_CLIENT_BYTES: usize = 4_096;
pub const MAX_RECORD_HOLDER_BYTES: usize = MAX_ID_BYTES;
pub const MAX_RECORD_PAGE_SIZE: u32 = MAX_PAGE_SIZE;
pub const MAX_OPEN_RECORDS: usize = 1_024;
pub const MAX_REVERT_RECORDS: usize = 10_000;
pub const MAX_REVERT_JOURNALS: usize = 256;
pub const MAX_REVERT_PREVIEW_PATHS: usize = MAX_PAGE_SIZE as usize;

macro_rules! bounded_opaque_string {
    ($name:ident, $limit:expr) => {
        #[derive(Clone, Debug, Eq, Hash, PartialEq, Serialize)]
        #[serde(transparent)]
        pub struct $name(String);

        impl $name {
            pub fn new(value: impl Into<String>) -> Result<Self, ValidationError> {
                let value = value.into();
                validate_opaque_string(stringify!($name), &value, $limit)?;
                Ok(Self(value))
            }

            #[must_use]
            pub fn as_str(&self) -> &str {
                &self.0
            }

            #[must_use]
            pub fn retained_bytes(&self) -> usize {
                std::mem::size_of::<Self>().saturating_add(self.0.capacity())
            }
        }

        impl Deref for $name {
            type Target = str;

            fn deref(&self) -> &Self::Target {
                self.as_str()
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
            where
                D: Deserializer<'de>,
            {
                let value = String::deserialize(deserializer)?;
                Self::new(value).map_err(serde::de::Error::custom)
            }
        }
    };
}

bounded_opaque_string!(Identifier, MAX_ID_BYTES);
bounded_opaque_string!(RecordHolder, MAX_RECORD_HOLDER_BYTES);

#[derive(Clone, Debug, Eq, Hash, PartialEq, Serialize)]
#[serde(transparent)]
pub struct WorkspacePath(String);

impl WorkspacePath {
    pub fn new(value: impl Into<String>) -> Result<Self, ValidationError> {
        let value = value.into();
        validate_text(
            "WorkspacePath",
            &value,
            MAX_WORKSPACE_PATH_BYTES,
            false,
            false,
        )?;
        if value.starts_with('/') || value.contains('\\') {
            return Err(ValidationError::new(
                "WorkspacePath",
                "must use relative POSIX syntax",
            ));
        }
        Ok(Self(value))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    #[must_use]
    pub fn retained_bytes(&self) -> usize {
        std::mem::size_of::<Self>().saturating_add(self.0.capacity())
    }
}

impl Deref for WorkspacePath {
    type Target = str;

    fn deref(&self) -> &Self::Target {
        self.as_str()
    }
}

impl<'de> Deserialize<'de> for WorkspacePath {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        Self::new(value).map_err(serde::de::Error::custom)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ValidationError {
    field: &'static str,
    reason: &'static str,
}

impl ValidationError {
    const fn new(field: &'static str, reason: &'static str) -> Self {
        Self { field, reason }
    }
}

impl fmt::Display for ValidationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{} {}", self.field, self.reason)
    }
}

impl std::error::Error for ValidationError {}

/// The bounds of per-call change records: what each tool call changed, and reverts that undo
/// exactly that.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct WorkspaceChangesLimits {
    /// Files one capture of a record may hold, and [`Self::max_total_bytes`] their bytes.
    pub max_files: u32,
    /// A larger file is recorded as unrecorded rather than stored.
    pub max_file_bytes: u64,
    pub max_total_bytes: u64,
    pub max_capture_entries: u32,
    pub max_capture_path_bytes: u64,
    /// Compressed objects on disk, plus records, journals and the stat cache.
    pub max_storage_bytes: u64,
    pub max_scope_paths: u32,
    pub max_client_bytes: u32,
    pub max_holder_bytes: u32,
    pub max_page_size: u32,
    pub max_open_records: u32,
    pub max_revert_records: u32,
}

/// The limit or quota a change-record operation reached, carried in `limit_exceeded` and
/// `quota_exceeded` error data beside its `maximum` where the limit has one.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SnapshotLimit {
    Files,
    TotalBytes,
    CaptureEntries,
    CapturePathBytes,
    Depth,
    IgnoreRules,
    /// The recorded scope, pruned paths and exclusions of one whole-tree capture.
    MetadataBytes,
    PreparedBytes,
    StorageBytes,
    Journals,
    OpenRecords,
    Records,
}

impl SnapshotLimit {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Files => "files",
            Self::TotalBytes => "totalBytes",
            Self::CaptureEntries => "captureEntries",
            Self::CapturePathBytes => "capturePathBytes",
            Self::Depth => "depth",
            Self::IgnoreRules => "ignoreRules",
            Self::MetadataBytes => "metadataBytes",
            Self::PreparedBytes => "preparedBytes",
            Self::StorageBytes => "storageBytes",
            Self::Journals => "journals",
            Self::OpenRecords => "openRecords",
            Self::Records => "records",
        }
    }
}

impl fmt::Display for SnapshotLimit {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Why a whole-tree walk left an entry out. No record ever holds such an entry.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SnapshotSkipReason {
    NestedRepository,
    Mount,
    Special,
    Oversized,
    Unreadable,
    Unstable,
    Unrepresentable,
}

/// Ceilings for one record, which a client may lower below the host's advertised limits.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct RecordLimits {
    /// Files one capture of the record may hold, in either scope; more refuses the record.
    pub max_files: u32,
    /// A larger file is unrecorded rather than stored, in either scope.
    pub max_file_bytes: u64,
    /// Bytes one capture of the record may hold, in either scope, and what retention trims the
    /// store to after a commit.
    pub max_total_bytes: u64,
}

/// What one record compares before and after its call.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase", tag = "kind")]
pub enum RecordScope {
    /// Root-relative paths, each with everything beneath it that Git's ignore rules leave in. A
    /// named file or link is recorded even when ignored; a named directory that is ignored, or
    /// beneath a directory its own repository ignores, holds nothing. A named path a call can
    /// write through to another path, such as a link, a path behind a link or a non-directory, or
    /// a file with another hard link, widens the record to the whole tree for both captures.
    Paths {
        #[serde(deserialize_with = "deserialize_record_paths")]
        paths: Vec<WorkspacePath>,
    },
    /// The tree beneath a root-relative directory, `.` for the root, as a capture sees it.
    Workspace { directory: WorkspacePath },
}

/// Opaque client JSON, stored and returned as given and never interpreted.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(transparent)]
pub struct RecordClientMetadata(Value);

impl RecordClientMetadata {
    pub fn new(value: Value) -> Result<Self, ValidationError> {
        validate_value_bytes("RecordClientMetadata", &value, MAX_RECORD_CLIENT_BYTES)?;
        Ok(Self(value))
    }

    #[must_use]
    pub const fn as_value(&self) -> &Value {
        &self.0
    }
}

impl<'de> Deserialize<'de> for RecordClientMetadata {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Self::new(Value::deserialize(deserializer)?).map_err(serde::de::Error::custom)
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct RecordRequest {
    pub scope: RecordScope,
    pub holder: RecordHolder,
    pub client: RecordClientMetadata,
    pub limits: RecordLimits,
}

/// Why a record holds a path it could not store. Reverting such a path is a conflict.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum UnrecordedReason {
    /// Larger than the record's file limit.
    Oversized,
    /// Every read overlapped a change to it.
    Unstable,
    Unreadable,
    /// Behind an ancestor that is a link or not a plain directory.
    Blocked,
    /// A special file or mount point.
    Special,
    /// Another record changed it while this call ran, in a way the two cannot be told apart.
    Interleaved,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct RecordSummary {
    pub seq: u64,
    pub paths: u32,
    pub unrecorded: u32,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum RecordState {
    Applied,
    /// Named by a revert that awaits acknowledgement, whichever holder made it.
    Reverted,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct RecordListing {
    pub seq: u64,
    pub client: RecordClientMetadata,
    pub state: RecordState,
    pub paths: u32,
    pub unrecorded: u32,
}

/// One holder's records in seq order.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct RecordPage {
    #[serde(deserialize_with = "deserialize_record_listings")]
    pub records: Vec<RecordListing>,
    /// The `afterSeq` of the next page, absent on the last one.
    pub next_after_seq: Option<u64>,
    /// The client metadata of the newest of this holder's records retention evicted.
    pub evicted_through: Option<RecordClientMetadata>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct OpenRecord {
    pub ticket: Identifier,
    pub client: RecordClientMetadata,
    pub opened_at_unix_ms: u64,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct HolderSummary {
    pub holder: RecordHolder,
    pub records: u32,
    pub open_records: u32,
    pub pending_reverts: u32,
}

/// What one store holds, read without workspace access.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangeInventory {
    /// Everything the store occupies on disk: objects, records, journals and the stat cache.
    pub bytes: u64,
    pub objects: u64,
    pub records: u32,
    pub open_records: u32,
    pub pending_reverts: u32,
    pub holders: Vec<HolderSummary>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ReleaseSelection {
    All,
    Seqs(#[serde(deserialize_with = "deserialize_revert_seqs")] Vec<u64>),
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ReleaseSummary {
    /// Records the holder held and no longer does.
    pub released: u32,
    /// Of those, the records no holder holds any more, which are deleted.
    pub deleted: u32,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum RevertDirection {
    Revert,
    Unrevert,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum RevertChangeKind {
    Create,
    Replace,
    Delete,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct RevertPath {
    pub path: WorkspacePath,
    pub kind: RevertChangeKind,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum RevertConflictKind {
    /// The live entry matches neither side: something changed it since.
    ChangedSince,
    /// The selected records do not chain on this path: something changed it between them.
    Interleaved,
    /// A selected record could not store this path.
    Unrecorded,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct RevertConflict {
    pub path: WorkspacePath,
    pub kind: RevertConflictKind,
    /// Why the path went unrecorded, for an unrecorded conflict.
    pub reason: Option<UnrecordedReason>,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct RevertCounts {
    pub create: u32,
    pub replace: u32,
    pub delete: u32,
    /// Paths the records changed that already hold what the operation would write.
    pub unchanged: u32,
    pub conflicts: u32,
    pub created_directories: u32,
}

/// Any conflict refuses the whole operation, which then writes nothing. `planned`, `conflicts`
/// and `created_directories` are bounded samples, and `counts` is complete.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct RevertPreview {
    pub revert_id: Identifier,
    pub holder: RecordHolder,
    pub direction: RevertDirection,
    pub records: u32,
    pub counts: RevertCounts,
    #[serde(deserialize_with = "deserialize_revert_paths")]
    pub planned: Vec<RevertPath>,
    #[serde(deserialize_with = "deserialize_revert_conflicts")]
    pub conflicts: Vec<RevertConflict>,
    #[serde(deserialize_with = "deserialize_revert_directories")]
    pub created_directories: Vec<WorkspacePath>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum RevertState {
    Publishing,
    Completed,
    /// Refused midway, after publishing part of its plan.
    Partial,
    /// Interrupted where an entry may or may not have changed.
    Indeterminate,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct PendingRevert {
    pub revert_id: Identifier,
    pub direction: RevertDirection,
    pub state: RevertState,
    pub records: u32,
    pub applied_files: u32,
    pub total_files: u32,
    pub reconciliation_required: bool,
    /// The path whose publication stopped a revert short: left as it was when `partial`, possibly
    /// changed when `indeterminate`. Absent when cancellation or a crash stopped it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stopped_at: Option<WorkspacePath>,
}

/// A holder's reverts awaiting acknowledgement, oldest first, with any unrevert that stopped
/// short. Acknowledging settles them all; an unrevert that completes undoes them all.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct RevertStatus {
    pub holder: RecordHolder,
    #[serde(deserialize_with = "deserialize_pending_reverts")]
    pub pending: Vec<PendingRevert>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct CleanupPreview {
    /// Open records older than any call may run, which are abandoned.
    pub stale_open_records: u32,
    /// The oldest records retention evicts to bring the store within its target.
    pub evicted_records: u32,
    pub reclaimable_bytes: u64,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct CleanupSummary {
    pub abandoned_open_records: u32,
    pub evicted_records: u32,
    pub deleted_objects: u32,
    pub reclaimed_bytes: u64,
}

fn validate_opaque_string(
    field: &'static str,
    value: &str,
    limit: usize,
) -> Result<(), ValidationError> {
    if value.is_empty() {
        return Err(ValidationError::new(field, "must not be empty"));
    }
    if value.len() > limit {
        return Err(ValidationError::new(field, "exceeds the byte limit"));
    }
    if value.trim() != value || value.chars().any(char::is_control) {
        return Err(ValidationError::new(
            field,
            "must be a trimmed printable value",
        ));
    }
    Ok(())
}

fn validate_text(
    field: &'static str,
    value: &str,
    limit: usize,
    allow_empty: bool,
    allow_nul: bool,
) -> Result<(), ValidationError> {
    if !allow_empty && value.is_empty() {
        return Err(ValidationError::new(field, "must not be empty"));
    }
    if value.len() > limit {
        return Err(ValidationError::new(field, "exceeds the byte limit"));
    }
    if !allow_nul && value.contains('\0') {
        return Err(ValidationError::new(field, "must not contain NUL"));
    }
    Ok(())
}

fn validate_value_bytes(
    field: &'static str,
    value: &Value,
    limit: usize,
) -> Result<(), ValidationError> {
    let bytes =
        serde_json::to_vec(value).map_err(|_| ValidationError::new(field, "cannot be encoded"))?;
    if bytes.len() > limit {
        return Err(ValidationError::new(field, "exceeds the byte limit"));
    }
    Ok(())
}

fn deserialize_record_paths<'de, D>(deserializer: D) -> Result<Vec<WorkspacePath>, D::Error>
where
    D: Deserializer<'de>,
{
    deserialize_bounded_vec(deserializer, MAX_RECORD_SCOPE_PATHS, "paths")
}

fn deserialize_record_listings<'de, D>(deserializer: D) -> Result<Vec<RecordListing>, D::Error>
where
    D: Deserializer<'de>,
{
    deserialize_bounded_vec(deserializer, MAX_RECORD_PAGE_SIZE as usize, "records")
}

fn deserialize_revert_seqs<'de, D>(deserializer: D) -> Result<Vec<u64>, D::Error>
where
    D: Deserializer<'de>,
{
    deserialize_bounded_vec(deserializer, MAX_REVERT_RECORDS, "seqs")
}

fn deserialize_revert_paths<'de, D>(deserializer: D) -> Result<Vec<RevertPath>, D::Error>
where
    D: Deserializer<'de>,
{
    deserialize_bounded_vec(deserializer, MAX_REVERT_PREVIEW_PATHS, "planned")
}

fn deserialize_revert_conflicts<'de, D>(deserializer: D) -> Result<Vec<RevertConflict>, D::Error>
where
    D: Deserializer<'de>,
{
    deserialize_bounded_vec(deserializer, MAX_REVERT_PREVIEW_PATHS, "conflicts")
}

fn deserialize_revert_directories<'de, D>(deserializer: D) -> Result<Vec<WorkspacePath>, D::Error>
where
    D: Deserializer<'de>,
{
    deserialize_bounded_vec(deserializer, MAX_REVERT_PREVIEW_PATHS, "createdDirectories")
}

fn deserialize_pending_reverts<'de, D>(deserializer: D) -> Result<Vec<PendingRevert>, D::Error>
where
    D: Deserializer<'de>,
{
    deserialize_bounded_vec(deserializer, MAX_REVERT_JOURNALS, "pending")
}

fn deserialize_bounded_vec<'de, D, T>(
    deserializer: D,
    limit: usize,
    field: &'static str,
) -> Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    struct BoundedVecVisitor<T> {
        limit: usize,
        field: &'static str,
        marker: PhantomData<T>,
    }

    impl<'de, T> serde::de::Visitor<'de> for BoundedVecVisitor<T>
    where
        T: Deserialize<'de>,
    {
        type Value = Vec<T>;

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(formatter, "at most {} {} entries", self.limit, self.field)
        }

        fn visit_seq<A>(self, mut sequence: A) -> Result<Self::Value, A::Error>
        where
            A: SeqAccess<'de>,
        {
            let mut values = Vec::with_capacity(sequence.size_hint().unwrap_or(0).min(self.limit));
            while values.len() < self.limit {
                let Some(value) = sequence.next_element()? else {
                    return Ok(values);
                };
                values.push(value);
            }
            if sequence.next_element::<serde::de::IgnoredAny>()?.is_some() {
                return Err(serde::de::Error::custom(format_args!(
                    "{} exceeds the count limit",
                    self.field
                )));
            }
            Ok(values)
        }
    }

    deserializer.deserialize_seq(BoundedVecVisitor {
        limit,
        field,
        marker: PhantomData,
    })
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};
    use test_case::test_case;

    use super::*;

    fn record_wire() -> Value {
        json!({
            "scope":{"kind":"paths","paths":["src/lib.rs","notes"]},
            "holder":"session",
            "client":{"callId":"call","at":"0192"},
            "limits":{"maxFiles":100,"maxFileBytes":1024,"maxTotalBytes":4096}
        })
    }

    #[test_case(json!({"kind":"workspace","directory":"."}) ; "a workspace scope")]
    #[test_case(json!({"kind":"paths","paths":["a","b/c"]}) ; "a paths scope")]
    fn record_requests_round_trip(scope: Value) {
        let mut wire = record_wire();
        wire["scope"] = scope;
        let request: RecordRequest = serde_json::from_value(wire.clone()).unwrap();
        assert_eq!(serde_json::to_value(request).unwrap(), wire);
    }

    #[test_case("/scope/paths", json!(vec!["a"; MAX_RECORD_SCOPE_PATHS + 1]) ; "too many paths")]
    #[test_case("/scope/paths", json!(["/etc/passwd"]) ; "an absolute path")]
    #[test_case("/scope/paths", json!(["windows\\path"]) ; "a backslash path")]
    #[test_case("/client", json!("x".repeat(MAX_RECORD_CLIENT_BYTES)) ; "oversized client metadata")]
    #[test_case("/holder", json!("h".repeat(MAX_RECORD_HOLDER_BYTES + 1)) ; "an oversized holder")]
    #[test_case("/holder", json!("") ; "an empty holder")]
    #[test_case("/scope/kind", json!("tree") ; "an unknown scope kind")]
    fn record_requests_reject_unbounded_inputs(pointer: &str, value: Value) {
        let mut wire = record_wire();
        *wire.pointer_mut(pointer).unwrap() = value;
        assert!(serde_json::from_value::<RecordRequest>(wire).is_err());
    }

    #[test]
    fn release_selections_and_revert_conflicts_have_fixed_wire_values() {
        assert_eq!(
            serde_json::to_value(ReleaseSelection::All).unwrap(),
            json!("all")
        );
        let seqs = json!({"seqs":[3,5]});
        let selection: ReleaseSelection = serde_json::from_value(seqs.clone()).unwrap();
        assert_eq!(selection, ReleaseSelection::Seqs(vec![3, 5]));
        assert_eq!(serde_json::to_value(selection).unwrap(), seqs);
        let conflict = json!({"path":"a","kind":"unrecorded","reason":"oversized"});
        let parsed: RevertConflict = serde_json::from_value(conflict.clone()).unwrap();
        assert_eq!(parsed.reason, Some(UnrecordedReason::Oversized));
        assert_eq!(serde_json::to_value(parsed).unwrap(), conflict);
    }
}
