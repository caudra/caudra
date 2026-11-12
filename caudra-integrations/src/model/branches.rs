//! A change request's branches: bringing the head up to date, deleting it,
//! merging it automatically, checking it out, and which of its files the
//! viewer has looked at.

use serde::{Deserialize, Serialize};

use super::MergeMethod;
use crate::IntegrationError;

/// The most paths one change request keeps viewed marks for, and one call
/// marks.
pub const MAX_VIEWED_PATHS: usize = 1000;
const NO_PATHS: &str = "Marking files needs at least one path";
const TOO_MANY_PATHS: &str = "At most 1000 files can be marked at a time";

/// How a head branch that fell behind its base catches up.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateMethod {
    Merge,
    Rebase,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BranchUpdate {
    pub method: UpdateMethod,
    /// The head the user saw; the update is refused when it moved.
    pub expected_head_sha: String,
}

/// The head a branch action was asked about; the action is refused when it
/// moved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExpectedHead {
    pub expected_head_sha: String,
}

/// Arms auto-merge with `method`, or disarms it when `method` is `None`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoMergeChange {
    pub method: Option<MergeMethod>,
    pub expected_head_sha: String,
}

/// Where a change request's head can be fetched from the base repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckoutSource {
    /// Such as `refs/pull/12/head`.
    pub fetch_ref: String,
    pub head_ref: String,
    pub head_sha: String,
    /// Whether the head branch lives in the base repository rather than a
    /// fork.
    pub same_repository: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ViewedState {
    Viewed,
    Unviewed,
    /// Viewed once, then changed since.
    Dismissed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewedFile {
    pub path: String,
    pub state: ViewedState,
}

/// Marks `paths` viewed, or not viewed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewedChange {
    pub paths: Vec<String>,
    pub viewed: bool,
}

impl ViewedChange {
    pub fn check(&self) -> Result<(), IntegrationError> {
        match self.paths.len() {
            0 => Err(IntegrationError::Invalid(NO_PATHS.to_owned())),
            count if count > MAX_VIEWED_PATHS => {
                Err(IntegrationError::Invalid(TOO_MANY_PATHS.to_owned()))
            }
            _ => Ok(()),
        }
    }
}
