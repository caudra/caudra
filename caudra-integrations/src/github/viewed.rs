//! Which files of a pull request the viewer marked viewed, kept by GitHub.

use serde::de::IgnoredAny;
use serde_json::{Map, Value};

use super::GitHub;
use super::api::Api;
use super::pulls::{all_pages, not_found, pull, pull_query};
use super::queries::{MARK_VIEWED, PATH_VARIABLE, PULL_VARIABLE, VIEWED_FILES, mark_viewed};
use super::wire::PullFiles;
use crate::IntegrationError;
use crate::change_requests::ViewedFiles;
use crate::connection::Connection;
use crate::model::{ChangeRequestRef, ViewedFile};

/// Five pages of 100 files.
const MAX_VIEWED_PAGES: usize = 5;
/// Paths marked by one request.
pub(super) const MARKS_PER_REQUEST: usize = 100;

impl ViewedFiles for GitHub {
    fn viewed(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
    ) -> Result<Vec<ViewedFile>, IntegrationError> {
        let api = Api::new(connection)?;
        let page = |after: Option<&str>| {
            pull_query::<PullFiles>(&api, &VIEWED_FILES, change, after)?
                .files
                .ok_or_else(|| not_found(change))
        };
        Ok(
            all_pages(page(None)?, MAX_VIEWED_PAGES, |after| page(Some(after)))?
                .into_iter()
                .map(|file| ViewedFile {
                    path: file.path,
                    state: file.viewer_viewed_state.into(),
                })
                .collect(),
        )
    }

    /// One aliased mutation per path, sent in batches.
    fn set_viewed(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
        paths: &[String],
        viewed: bool,
    ) -> Result<(), IntegrationError> {
        let api = Api::new(connection)?;
        let pull = Value::String(pull(&api, change)?.node_id);
        for batch in paths.chunks(MARKS_PER_REQUEST) {
            let mut variables = Map::new();
            variables.insert(PULL_VARIABLE.to_owned(), pull.clone());
            for (index, path) in batch.iter().enumerate() {
                variables.insert(
                    format!("{PATH_VARIABLE}{index}"),
                    Value::String(path.clone()),
                );
            }
            let _: IgnoredAny =
                api.mutate_text(MARK_VIEWED, &mark_viewed(batch.len(), viewed), &variables)?;
        }
        Ok(())
    }
}
