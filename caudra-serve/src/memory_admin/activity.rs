use std::collections::BTreeMap;

use axum::response::Response;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use caudra_storage::memory_journal::activity::{Action, DEFAULT_LIMIT, Filters};
use serde::{Deserialize, Serialize};

use super::{Address, AdminError, MemoryAdmin, NoteOrigin, answered, blocking, catalog_rows};

const BEFORE_FIELD: &str = "before";
const ACTIONS: &[&str] = &["created", "edited", "deleted", "moved"];
const AUTHORS: &[&str] = &[
    "learner",
    "dream",
    "placement",
    "session",
    "operator",
    "synced",
];
const INVALID_CURSOR: &str = "Use the cursor returned by the previous activity page";

#[derive(Deserialize)]
pub(crate) struct ActivityQuery {
    collection: Option<String>,
    before: Option<String>,
    action: Option<String>,
    by: Option<String>,
    limit: Option<i64>,
}

#[derive(Serialize)]
struct Page {
    entries: Vec<Entry>,
    next: Option<String>,
}

#[derive(Serialize)]
struct Entry {
    at_ms: i64,
    collection: String,
    name: String,
    present: bool,
    action: Action,
    #[serde(skip_serializing_if = "Option::is_none")]
    from: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    to: Option<String>,
    origin: NoteOrigin,
    #[serde(skip_serializing_if = "Option::is_none")]
    model: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    placement: bool,
}

fn cursor(encoded: &str) -> Result<i64, AdminError> {
    URL_SAFE_NO_PAD
        .decode(encoded)
        .ok()
        .and_then(|bytes| bytes.try_into().ok())
        .map(i64::from_be_bytes)
        .filter(|n| *n > 0)
        .ok_or_else(|| AdminError::Invalid {
            field: BEFORE_FIELD,
            message: INVALID_CURSOR.to_owned(),
        })
}

fn page(admin: MemoryAdmin, query: ActivityQuery) -> Result<Page, AdminError> {
    for (field, value, allowed) in [
        ("action", query.action.as_deref(), ACTIONS),
        ("by", query.by.as_deref(), AUTHORS),
    ] {
        if value.is_some_and(|v| !allowed.contains(&v)) {
            return Err(AdminError::InvalidQuery {
                field,
                message: format!("Choose one of: {}", allowed.join(", ")),
            });
        }
    }
    admin.journal()?.read_snapshot(|journal| {
        // Include what opening the catalog would settle, without creating any rows.
        let ids: BTreeMap<_, _> = catalog_rows(journal)?
            .map(|(address, _)| address)
            .chain(admin.implicit_collections()?)
            .map(|address| (address.scope(), address.to_string()))
            .collect();
        let filter = query
            .collection
            .as_ref()
            .map(|id| {
                ids.iter()
                    .find(|(_, value)| *value == id)
                    .map(|(scope, _)| scope.as_str())
                    .ok_or(AdminError::NoCollection)
            })
            .transpose()?;
        let before = query.before.as_deref().map(cursor).transpose()?;
        let page = journal.activity(
            &ids.keys().cloned().collect::<Vec<_>>(),
            Filters {
                scope: filter,
                action: query.action.as_deref(),
                by: query.by.as_deref(),
            },
            before,
            query.limit.unwrap_or(DEFAULT_LIMIT),
        )?;
        let mut entries = Vec::with_capacity(page.entries.len());
        for row in page.entries {
            let id = |scope: &str| {
                Address::of_scope(scope)
                    .map(|a| a.to_string())
                    .ok_or_else(|| {
                        AdminError::Storage(format!("Unrecognized journal scope: {scope}"))
                    })
            };
            let collection = id(&row.scope)?;
            let from = row.from.as_deref().map(id).transpose()?;
            entries.push(Entry {
                at_ms: row.at_ms,
                to: from.as_ref().map(|_| collection.clone()),
                from,
                collection,
                name: row.name,
                present: row.present,
                action: row.action,
                origin: NoteOrigin::from(&row.origin),
                model: row.model,
                placement: row.placement,
            });
        }
        Ok(Page {
            entries,
            next: page.next.map(|n| URL_SAFE_NO_PAD.encode(n.to_be_bytes())),
        })
    })
}

pub(crate) async fn get(admin: MemoryAdmin, query: ActivityQuery) -> Response {
    answered(blocking(None, move || page(admin, query)).await)
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::{AdminError, BEFORE_FIELD, INVALID_CURSOR, cursor};

    #[test_case("!" ; "malformed_base64url")]
    #[test_case("AQ" ; "wrong_length")]
    #[test_case("AAAAAAAAAAA" ; "zero")]
    #[test_case("__________8" ; "negative")]
    fn activity_refuses_invalid_cursors(encoded: &str) {
        assert!(
            matches!(cursor(encoded), Err(AdminError::Invalid { field: BEFORE_FIELD, message }) if message == INVALID_CURSOR)
        );
    }
}
