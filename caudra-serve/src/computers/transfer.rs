use std::future::pending;
use std::ops::Range;
use std::sync::Arc;

use axum::body::Body;
use axum::extract::rejection::JsonRejection;
use axum::extract::{DefaultBodyLimit, Path, Request, State};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Extension, Json, Router};
use caudra_computer::backend::Digests;
use caudra_computer::registry::TRANSFER_PROTOCOL;
use caudra_computer::registry::transfer::{
    ExportClaim, ExportManifest, ExportSource, ExportTicket, ImportTicket, Imported, Inventory,
    MirrorAction, Review,
};
use caudra_storage::id::ComputerId;
use http::header::{ACCEPT_RANGES, CACHE_CONTROL, CONTENT_RANGE, CONTENT_TYPE, RANGE};
use http::{HeaderMap, StatusCode};
use serde::Deserialize;
use serde_json::Value;

use super::{ComputerRefusal, service, versioned};
use crate::auth::Principal;
use crate::media;
use crate::node::{Caller, NodeState, SELF_NODE};
use crate::routes::NO_STORE;

pub(super) const EXPORTS: &str = "/computers/_exports";
pub(crate) const MIRRORS: &str = "/computers/_mirrors";
pub(super) const IMPORTS: &str = "/computers/_imports";
pub(super) const STOP: &str = "/computers/_exports/stop";
pub(super) const SETTLE: &str = "/computers/_exports/settle";
const EXPORT: &str = "/computers/_exports/{export}";
const IMPORT: &str = "/computers/_imports/{import}";
const DOWNLOAD: &str = "/computers/_exports/{export}/parts/{part}";
const UPLOAD: &str = "/computers/_imports/{import}/parts/{part}";
const VERIFY: &str = "/computers/_imports/{import}/verify";
const ADOPT: &str = "/computers/_imports/{import}/adopt";
const ACTIVATE: &str = "/computers/_imports/{import}/activate";
const COMMIT: &str = "/computers/_imports/{import}/commit";
const METADATA_LIMIT: usize = 2 * 1024 * 1024;
const WRONG_PROTOCOL: &str = "update Caudra on this machine to transfer computers";
const ONLY_PERSON: &str = "only a person can transfer computers";
const BAD_RANGE: &str = "send one byte range with the part's total size";
const ONE_SOURCE: &str = "name one computer, or one template and its version";

/// Flat on purpose: serde can't refuse unknown fields through a flattened or untagged enum.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExportRequest {
    job: Option<ComputerId>,
    stage: Option<ComputerId>,
    computer: Option<ComputerId>,
    template: Option<ComputerId>,
    version: Option<u32>,
    #[serde(default)]
    target_holds: Digests,
}

impl ExportRequest {
    fn source(&self) -> Result<ExportSource, ComputerRefusal> {
        match (self.computer, self.template, self.version) {
            (Some(computer), None, None) => Ok(ExportSource::Computer { computer }),
            (None, Some(template), Some(version)) => {
                Ok(ExportSource::Template { template, version })
            }
            _ => Err(ComputerRefusal::Request {
                status: StatusCode::UNPROCESSABLE_ENTITY,
                message: ONE_SOURCE.into(),
            }),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ImportRequest {
    manifest: ExportManifest,
    job: Option<ComputerId>,
    stage: Option<ComputerId>,
}

pub(super) fn routes() -> Router<Arc<NodeState>> {
    Router::new()
        .route(EXPORTS, get(review).post(export))
        .route(MIRRORS, post(mirror))
        .route(STOP, post(stop))
        .route(SETTLE, post(settle))
        .route(EXPORT, delete(delete_export))
        .route(DOWNLOAD, get(download))
        .route(IMPORTS, get(inventory).post(import))
        .route(IMPORT, get(status).delete(abort))
        .route(UPLOAD, put(upload))
        .route(VERIFY, post(verify))
        .route(ADOPT, post(adopt))
        .route(ACTIVATE, post(activate))
        .route(COMMIT, post(commit))
        .layer(DefaultBodyLimit::max(METADATA_LIMIT))
        .route_layer(middleware::from_fn(person_only))
}

async fn person_only(
    Extension(caller): Extension<Caller>,
    request: Request,
    next: Next,
) -> Result<Response, ComputerRefusal> {
    if caller.session.is_some() || caller.principal.as_ref().and_then(|p| p.acting()).is_none() {
        return Err(ComputerRefusal::Request {
            status: StatusCode::FORBIDDEN,
            message: ONLY_PERSON.into(),
        });
    }
    Ok(next.run(request).await)
}

async fn mirror(
    State(state): State<Arc<NodeState>>,
    Extension(caller): Extension<Caller>,
    Json(action): Json<MirrorAction>,
) -> Result<Json<Value>, ComputerRefusal> {
    let manager = match caller.principal {
        Some(Principal::Hub(hub)) => hub.hub,
        _ => SELF_NODE.into(),
    };
    service(&state)?
        .mutate(move |computers| async move {
            Ok(Json(computers.mirror_action(manager, action).await?))
        })
        .await
}

async fn inventory(
    State(state): State<Arc<NodeState>>,
) -> Result<Json<Inventory>, ComputerRefusal> {
    Ok(Json(
        service(&state)?
            .computers()
            .await?
            .transfer_inventory()
            .await?,
    ))
}

async fn export(
    State(state): State<Arc<NodeState>>,
    body: Result<Json<Value>, JsonRejection>,
) -> Result<Json<ExportTicket>, ComputerRefusal> {
    let Json(body) = body?;
    let request: ExportRequest = versioned(body, TRANSFER_PROTOCOL, WRONG_PROTOCOL)?;
    let source = request.source()?;
    service(&state)?
        .mutate(move |computers| async move {
            Ok(Json(
                computers
                    .export_for_job(source, request.target_holds, request.job, request.stage)
                    .await?,
            ))
        })
        .await
}

async fn download(
    State(state): State<Arc<NodeState>>,
    Path((id, part)): Path<(ComputerId, String)>,
    headers: HeaderMap,
) -> Result<Response, ComputerRefusal> {
    let (file, part) = service(&state)?.computers().await?.export_part(id, &part)?;
    if headers.get_all(RANGE).iter().count() > 1 {
        return Ok((
            StatusCode::RANGE_NOT_SATISFIABLE,
            [(CONTENT_RANGE, format!("bytes */{}", part.size))],
        )
            .into_response());
    }
    let reply = media::ranged(file, part.size, None, &headers, pending())
        .await
        .map_err(|status| ComputerRefusal::Request {
            status,
            message: "could not read the exported file".into(),
        })?;
    Ok((
        [
            (CACHE_CONTROL, NO_STORE),
            (CONTENT_TYPE, "application/octet-stream"),
            (ACCEPT_RANGES, "bytes"),
        ],
        reply,
    )
        .into_response())
}

async fn delete_export(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<ComputerId>,
) -> Result<StatusCode, ComputerRefusal> {
    service(&state)?
        .computers()
        .await?
        .delete_export(id)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn import(
    State(state): State<Arc<NodeState>>,
    body: Result<Json<ImportRequest>, JsonRejection>,
) -> Result<Json<ImportTicket>, ComputerRefusal> {
    let Json(request) = body?;
    Ok(Json(
        service(&state)?
            .computers()
            .await?
            .prepare_import(request.manifest, request.job, request.stage)
            .await?,
    ))
}

async fn status(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<ComputerId>,
) -> Result<Json<ImportTicket>, ComputerRefusal> {
    Ok(Json(service(&state)?.computers().await?.import_status(id)?))
}

fn content_range(value: &str) -> Option<(Range<u64>, u64)> {
    let (interval, size) = value.strip_prefix("bytes ")?.split_once('/')?;
    let (start, end) = interval.split_once('-')?;
    let number = |s: &str| {
        s.bytes()
            .all(|b| b.is_ascii_digit())
            .then(|| s.parse::<u64>().ok())
            .flatten()
    };
    let range = number(start)?..number(end)?.checked_add(1)?;
    let size = number(size)?;
    (!range.is_empty() && range.end <= size).then_some((range, size))
}

async fn upload(
    State(state): State<Arc<NodeState>>,
    Path((id, part)): Path<(ComputerId, String)>,
    headers: HeaderMap,
    body: Body,
) -> Result<Json<ImportTicket>, ComputerRefusal> {
    let mut values = headers.get_all(CONTENT_RANGE).iter();
    let (range, size) = values
        .next()
        .filter(|_| values.next().is_none())
        .and_then(|value| content_range(value.to_str().ok()?))
        .ok_or_else(|| ComputerRefusal::Request {
            status: StatusCode::BAD_REQUEST,
            message: BAD_RANGE.into(),
        })?;
    Ok(Json(
        service(&state)?
            .computers()
            .await?
            .receive_part(id, &part, range, size, body.into_data_stream())
            .await?,
    ))
}

async fn verify(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<ComputerId>,
) -> Result<Json<Imported>, ComputerRefusal> {
    service(&state)?
        .mutate(move |computers| async move { Ok(Json(computers.finish_import(id).await?)) })
        .await
}

async fn abort(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<ComputerId>,
) -> Result<StatusCode, ComputerRefusal> {
    service(&state)?
        .mutate(move |computers| async move {
            computers.abort_import(id).await?;
            Ok(StatusCode::NO_CONTENT)
        })
        .await
}

#[derive(Deserialize)]
struct Settle {
    claim: ExportClaim,
    remove: bool,
}

#[derive(Deserialize)]
struct Adopt {
    name: String,
    job: Option<ComputerId>,
}

#[derive(Deserialize)]
struct Activate {
    start: bool,
    job: Option<ComputerId>,
}

async fn review(State(state): State<Arc<NodeState>>) -> Result<Json<Review>, ComputerRefusal> {
    Ok(Json(
        service(&state)?
            .computers()
            .await?
            .transfer_review()
            .await?,
    ))
}

async fn stop(
    State(state): State<Arc<NodeState>>,
    Json(claim): Json<ExportClaim>,
) -> Result<StatusCode, ComputerRefusal> {
    service(&state)?
        .mutate(move |computers| async move {
            computers.stop_for_export(&claim).await?;
            Ok(StatusCode::NO_CONTENT)
        })
        .await
}

async fn settle(
    State(state): State<Arc<NodeState>>,
    Json(body): Json<Settle>,
) -> Result<StatusCode, ComputerRefusal> {
    service(&state)?
        .mutate(move |computers| async move {
            computers.settle_export(&body.claim, body.remove).await?;
            Ok(StatusCode::NO_CONTENT)
        })
        .await
}

async fn adopt(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<ComputerId>,
    Json(body): Json<Adopt>,
) -> Result<StatusCode, ComputerRefusal> {
    service(&state)?
        .mutate(move |computers| async move {
            computers.adopt_import(id, &body.name, body.job).await?;
            Ok(StatusCode::NO_CONTENT)
        })
        .await
}

async fn activate(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<ComputerId>,
    Json(body): Json<Activate>,
) -> Result<StatusCode, ComputerRefusal> {
    service(&state)?
        .mutate(move |computers| async move {
            computers.activate_import(id, body.start, body.job).await?;
            Ok(StatusCode::NO_CONTENT)
        })
        .await
}

async fn commit(
    State(state): State<Arc<NodeState>>,
    Path(id): Path<ComputerId>,
    Json(body): Json<Activate>,
) -> Result<StatusCode, ComputerRefusal> {
    service(&state)?
        .mutate(move |computers| async move {
            computers.commit_import(id, body.start, body.job).await?;
            Ok(StatusCode::NO_CONTENT)
        })
        .await
}

#[cfg(test)]
mod tests {
    use super::{ExportRequest, content_range};
    use caudra_storage::id::ComputerId;
    use serde_json::{Map, Value, json};
    use std::ops::Range;
    use test_case::test_case;

    const VERSION: &str = "version";
    const UNKNOWN: &str = "extra";

    #[test_case(&["computer"], true; "computer")]
    #[test_case(&["template", VERSION, "job", "stage"], true; "template_version")]
    #[test_case(&["computer", UNKNOWN], false; "unknown_field")]
    #[test_case(&["computer", "template", VERSION], false; "both_sources")]
    #[test_case(&["template"], false; "template_without_version")]
    #[test_case(&[], false; "no_source")]
    fn export_request_names_exactly_one_source(fields: &[&str], accepted: bool) {
        let body: Map<String, Value> = fields
            .iter()
            .map(|&field| {
                let value = match field {
                    VERSION | UNKNOWN => json!(1),
                    _ => json!(ComputerId::generate()),
                };
                (field.to_owned(), value)
            })
            .collect();
        let parsed = serde_json::from_value::<ExportRequest>(Value::Object(body))
            .ok()
            .and_then(|request| request.source().ok());
        assert_eq!(parsed.is_some(), accepted);
    }

    #[test_case("bytes 0-0/1", Some((0..1, 1)); "single_byte")]
    #[test_case("bytes 4-7/12", Some((4..8, 12)); "middle_segment")]
    #[test_case("bytes 0-2/2", None; "past_the_end")]
    #[test_case("bytes 3-2/4", None; "empty")]
    #[test_case("bytes 1-18446744073709551615/6", None; "overflow")]
    #[test_case("bytes 1-3/*", None; "unknown_size")]
    #[test_case("bytes 1-3,4-5/6", None; "multiple")]
    #[test_case("bytes +1-2/3", None; "signed_offset")]
    fn upload_range(value: &str, expected: Option<(Range<u64>, u64)>) {
        assert_eq!(content_range(value), expected);
    }
}
