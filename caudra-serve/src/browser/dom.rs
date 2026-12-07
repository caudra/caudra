//! The DOM viewer's frame and resources (experimental). The panel trades the capability its
//! socket sent for a single-use frame URL, and the frame, sandboxed with an opaque origin, loads
//! the page's resources under that capability, which is their only credential.

use std::sync::Arc;
use std::time::Instant;

use axum::extract::{Path, Query, State};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use caudra_browser::dom::{Capability, ResourceError};
use caudra_browser::wire::{DomFrameTicketReply, DomFrameTicketRequest};
use http::header::{
    ACCESS_CONTROL_ALLOW_ORIGIN, CACHE_CONTROL, CONTENT_SECURITY_POLICY, CONTENT_TYPE,
};
use http::{HeaderMap, HeaderName, HeaderValue, StatusCode, Uri};
use serde::Deserialize;

use super::{ANY_ORIGIN, ApiError, known};
use crate::auth::{Principal, random_token, request_host};
use crate::link::Selection;
use crate::media::ticketed;
use crate::node::NodeState;

pub(super) const FRAME_TICKET_PATH: &str = "/browser/{project}/dom/frame-ticket";
pub(super) const FRAME_PATH: &str = "/browser/{project}/dom/frame/{capability}";
pub(super) const RESOURCE_PATH: &str = "/browser/{project}/dom/res/{capability}/{id}";
const TEMPLATE: &str = include_str!("../../web/src/browser/dom-frame/frame.html");
const NONCE_PLACEHOLDER: &str = "__CAUDRA_DOM_NONCE__";
const REPLAYER_PLACEHOLDER: &str = "__CAUDRA_DOM_REPLAYER__";
/// The replayer bundle the web UI ships under a fixed name, which the frame loads with its nonce.
pub(super) const REPLAYER_SCRIPT: &str = "/dom-frame/replayer.js";
const HTML: &str = "text/html; charset=utf-8";
/// A resource is the page's own sub-resource and runs nothing when opened by itself.
pub(crate) const RESOURCE_CSP: &str = "sandbox; default-src 'none'";
const RESOURCE_CACHE: &str = "private, max-age=300";
pub(crate) const CROSS_ORIGIN_RESOURCE_POLICY: HeaderName =
    HeaderName::from_static("cross-origin-resource-policy");
pub(crate) const CROSS_ORIGIN: &str = "cross-origin";
const NO_SUCH_COPY: &str = "No DOM view with that capability is open in this project's browser";

#[derive(Deserialize)]
pub(super) struct FrameQuery {
    ticket: Option<String>,
}

/// Where the node whose frames sit under `prefix` serves the resources of `project`'s DOM views.
pub(super) fn resources(prefix: &str, project: &str) -> String {
    format!("{prefix}/browser/{project}/dom/res")
}

fn frame_scope(project: &str, capability: &str) -> String {
    format!("browser/{project}/dom-frame/{capability}")
}

fn capability(state: &NodeState, project: &str, id: &str) -> Option<Arc<Capability>> {
    state.projects.browsers().capability(project, id)
}

/// The frame may run only the script that carries this response's nonce, and load only what
/// the capability serves.
pub(super) fn frame_policy(host: &str, resources: &str, capability: &str, nonce: &str) -> String {
    let served = format!("{host}{resources}/{capability}/");
    [
        "sandbox allow-scripts".to_owned(),
        "default-src 'none'".to_owned(),
        format!("script-src 'nonce-{nonce}'"),
        format!("style-src 'unsafe-inline' {served}"),
        format!("img-src data: blob: {served}"),
        format!("font-src data: {served}"),
        format!("media-src {served}"),
        "connect-src 'none'".to_owned(),
        "frame-src 'none'".to_owned(),
        "worker-src 'none'".to_owned(),
        "object-src 'none'".to_owned(),
        "manifest-src 'none'".to_owned(),
        "base-uri 'none'".to_owned(),
        "form-action 'none'".to_owned(),
        "frame-ancestors 'self'".to_owned(),
    ]
    .join("; ")
}

pub(super) async fn frame_ticket(
    State(state): State<Arc<NodeState>>,
    Path(project): Path<String>,
    Extension(holder): Extension<Principal>,
    Query(selection): Query<Selection>,
    Json(request): Json<DomFrameTicketRequest>,
) -> Result<Json<DomFrameTicketReply>, ApiError> {
    known(&state, &project).await?;
    capability(&state, &project, &request.capability)
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, NO_SUCH_COPY))?;
    let ticket = state
        .auth
        .mint_workbench_ticket(
            frame_scope(&project, &request.capability),
            holder,
            Instant::now(),
        )
        .map_err(|error| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    let frame = format!(
        "{}/browser/{project}/dom/frame/{}",
        state.frame_prefix, request.capability
    );
    Ok(Json(DomFrameTicketReply {
        url: ticketed(&frame, ticket.expose(), selection.instance.as_deref()),
    }))
}

/// The frame document, once per ticket, with a fresh nonce.
pub(super) async fn frame(
    State(state): State<Arc<NodeState>>,
    Path((project, id)): Path<(String, String)>,
    Query(query): Query<FrameQuery>,
    uri: Uri,
    headers: HeaderMap,
) -> Result<Response, StatusCode> {
    state
        .auth
        .redeem_workbench_ticket(
            query.ticket.as_deref().unwrap_or_default(),
            &frame_scope(&project, &id),
            Instant::now(),
        )
        .ok_or(StatusCode::UNAUTHORIZED)?;
    capability(&state, &project, &id).ok_or(StatusCode::NOT_FOUND)?;
    let host = request_host(&uri, &headers).ok_or(StatusCode::BAD_REQUEST)?;
    let nonce = random_token().map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let policy = HeaderValue::from_str(&frame_policy(
        host,
        &resources(&state.frame_prefix, &project),
        &id,
        &nonce,
    ))
    .map_err(|_| StatusCode::BAD_REQUEST)?;
    let page = TEMPLATE
        .replace(NONCE_PLACEHOLDER, &nonce)
        .replace(REPLAYER_PLACEHOLDER, REPLAYER_SCRIPT);
    Ok((
        [
            (CONTENT_TYPE, HeaderValue::from_static(HTML)),
            (CONTENT_SECURITY_POLICY, policy),
        ],
        page,
    )
        .into_response())
}

/// One resource the copy references, fetched as the tab loads it. The frame's opaque origin
/// loads fonts in CORS mode, and the capability in the path is the credential, so any origin may
/// read it.
pub(super) async fn resource(
    State(state): State<Arc<NodeState>>,
    Path((project, id, number)): Path<(String, String, String)>,
) -> Result<Response, StatusCode> {
    let number: u32 = number.parse().map_err(|_| StatusCode::NOT_FOUND)?;
    let capability = capability(&state, &project, &id).ok_or(StatusCode::NOT_FOUND)?;
    let resource = capability
        .fetch(number)
        .await
        .map_err(|error| match error {
            ResourceError::Unknown => StatusCode::NOT_FOUND,
            ResourceError::TooLarge => StatusCode::PAYLOAD_TOO_LARGE,
            ResourceError::Failed(why) => {
                tracing::debug!(%why, project, "a DOM view resource did not load");
                StatusCode::BAD_GATEWAY
            }
        })?;
    let content_type = HeaderValue::from_str(&resource.content_type)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok((
        [
            (CONTENT_TYPE, content_type),
            (
                CONTENT_SECURITY_POLICY,
                HeaderValue::from_static(RESOURCE_CSP),
            ),
            (CACHE_CONTROL, HeaderValue::from_static(RESOURCE_CACHE)),
            (
                CROSS_ORIGIN_RESOURCE_POLICY,
                HeaderValue::from_static(CROSS_ORIGIN),
            ),
            (
                ACCESS_CONTROL_ALLOW_ORIGIN,
                HeaderValue::from_static(ANY_ORIGIN),
            ),
        ],
        resource.body,
    )
        .into_response())
}
