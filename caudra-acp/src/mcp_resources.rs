//! `_caudra/mcp/resources` and `_caudra/mcp/resource/read`: what the
//! session's running MCP servers offer, and one read of it. A read is the
//! user's own, as a TUI `@server:uri` mention is, so it asks no approval.

use agent_client_protocol_schema::v1::SessionId;
use caudra_agent::mcp::McpServerResources;
use caudra_agent::mcp::call::CallScope;
use caudra_agent::mcp::resources::{Resource, ResourceContents, ResourceTemplate};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::dispatch::ext_response;
use crate::errors::{internal, invalid_params, invalid_request, parse_params};
use crate::outbound::Caller;
use crate::server::Server;

pub(crate) const MCP_RESOURCES: &str = "_caudra/mcp/resources";
pub(crate) const MCP_RESOURCE_READ: &str = "_caudra/mcp/resource/read";
pub(crate) const NO_MCP: &str = "this session runs no MCP servers";
pub(crate) const NOT_OFFERED: &str = "that server does not offer this resource";
/// Resources, and templates, listed per server.
pub(crate) const MAX_LISTED: usize = 500;
/// Text a read returns, across its contents.
pub(crate) const MAX_TEXT_BYTES: usize = 256 * 1024;
/// Base64 a read returns, across its blobs.
pub(crate) const MAX_BLOB_BASE64: usize = 1024 * 1024;

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Target {
    session_id: SessionId,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct ReadRequest {
    session_id: SessionId,
    server: String,
    uri: String,
}

#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Listing {
    servers: Vec<ServerListing>,
    /// Servers still connecting may offer more once they have.
    connecting: bool,
}

#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct ServerListing {
    server: String,
    resources: Vec<ListedResource>,
    templates: Vec<ListedTemplate>,
    truncated: bool,
}

#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct ListedResource {
    uri: String,
    name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    mime_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    size: Option<u64>,
}

#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct ListedTemplate {
    uri_template: String,
    name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    mime_type: Option<String>,
}

#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Read {
    contents: Vec<ReadContent>,
    /// Some text was cut, or some blob left out, at the bounds.
    truncated: bool,
}

#[derive(Debug, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
enum ReadContent {
    #[serde(rename_all = "camelCase")]
    Text {
        uri: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        mime_type: Option<String>,
        text: String,
    },
    /// `data` is the base64 the server sent, absent once it would pass the
    /// bound.
    #[serde(rename_all = "camelCase")]
    Blob {
        uri: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        mime_type: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        data: Option<String>,
    },
}

impl From<&Resource> for ListedResource {
    fn from(resource: &Resource) -> Self {
        Self {
            uri: resource.uri.clone(),
            name: resource.name.clone(),
            title: resource.title.clone(),
            description: resource.description.clone(),
            mime_type: resource.mime_type.clone(),
            size: resource.size,
        }
    }
}

impl From<&ResourceTemplate> for ListedTemplate {
    fn from(template: &ResourceTemplate) -> Self {
        Self {
            uri_template: template.uri_template.clone(),
            name: template.name.clone(),
            title: template.title.clone(),
            description: template.description.clone(),
            mime_type: template.mime_type.clone(),
        }
    }
}

/// Each server's offer, [`MAX_LISTED`] of each kind at most.
pub(crate) fn listing(offers: &[McpServerResources], connecting: bool) -> Listing {
    let servers = offers
        .iter()
        .map(|offer| {
            let lists = &offer.lists;
            ServerListing {
                server: offer.server.clone(),
                resources: lists
                    .resources
                    .iter()
                    .take(MAX_LISTED)
                    .map(Into::into)
                    .collect(),
                templates: lists
                    .templates
                    .iter()
                    .take(MAX_LISTED)
                    .map(Into::into)
                    .collect(),
                truncated: lists.resources.len() > MAX_LISTED || lists.templates.len() > MAX_LISTED,
            }
        })
        .collect();
    Listing {
        servers,
        connecting,
    }
}

/// `contents` within the bounds: text cut where the text budget ends, and a
/// blob's data kept only while the blob budget holds it.
pub(crate) fn bounded(contents: Vec<ResourceContents>) -> Read {
    let (mut text_left, mut blob_left) = (MAX_TEXT_BYTES, MAX_BLOB_BASE64);
    let mut truncated = false;
    let contents = contents
        .into_iter()
        .filter_map(|content| match (content.text, content.blob) {
            (Some(mut text), _) => {
                let kept = text.floor_char_boundary(text_left);
                truncated |= kept < text.len();
                text.truncate(kept);
                text_left -= kept;
                Some(ReadContent::Text {
                    uri: content.uri,
                    mime_type: content.mime_type,
                    text,
                })
            }
            (None, Some(blob)) => {
                let fits = blob.len() <= blob_left;
                truncated |= !fits;
                blob_left -= if fits { blob.len() } else { 0 };
                Some(ReadContent::Blob {
                    uri: content.uri,
                    mime_type: content.mime_type,
                    data: fits.then_some(blob),
                })
            }
            (None, None) => None,
        })
        .collect();
    Read {
        contents,
        truncated,
    }
}

impl Server {
    pub(crate) fn list_mcp_resources(&self, caller: Caller, raw: &Value) {
        let result = parse_params::<Target>(raw).and_then(|target| {
            let state = self.attached(&target.session_id, caller.connection)?;
            let Some(mcp) = state.mcp.current() else {
                return ext_response(&listing(&[], false));
            };
            ext_response(&listing(&mcp.reader().load().resources, mcp.connecting()))
        });
        self.respond(caller, result);
    }

    pub(crate) fn read_mcp_resource(&self, caller: Caller, raw: &Value) {
        let request = match parse_params::<ReadRequest>(raw) {
            Ok(request) => request,
            Err(error) => return self.respond(caller, Err(error)),
        };
        let state = match self.attached(&request.session_id, caller.connection) {
            Ok(state) => state,
            Err(error) => return self.respond(caller, Err(error)),
        };
        let Some(mcp) = state.mcp.current() else {
            return self.respond(caller, Err(invalid_request(NO_MCP)));
        };
        if !mcp
            .reader()
            .load()
            .offers_resource(&request.server, &request.uri)
        {
            return self.respond(caller, Err(invalid_params(NOT_OFFERED)));
        }
        let outbound = state.outbound.clone();
        smol::spawn(async move {
            let result = mcp
                .read_resource(&request.server, &request.uri, &CallScope::none())
                .await
                .map_err(|error| internal(&error))
                .and_then(|contents| ext_response(&bounded(contents)));
            outbound.reply(caller, result);
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use caudra_agent::mcp::resources::ResourceLists;
    use serde_json::json;
    use test_case::test_case;

    use super::*;
    use crate::test_support::{PROMPT_ID, TestServer, chat_fixture};

    const SERVER: &str = "docs";
    const URI: &str = "docs://guide/intro";
    const TEMPLATE: &str = "docs://guide/{page}";
    const IMAGE_URI: &str = "docs://logo.png";
    const PNG: &str = "image/png";
    const MARKDOWN: &str = "text/markdown";
    const INTRO: &str = "# Intro\n";

    fn offer(resources: usize) -> McpServerResources {
        McpServerResources {
            server: SERVER.into(),
            lists: ResourceLists {
                resources: (0..resources)
                    .map(|index| Resource {
                        uri: format!("{URI}/{index}"),
                        name: format!("intro-{index}"),
                        mime_type: Some(MARKDOWN.into()),
                        ..Resource::default()
                    })
                    .collect(),
                templates: vec![ResourceTemplate {
                    uri_template: TEMPLATE.into(),
                    name: "page".into(),
                    description: Some("A page of the guide".into()),
                    ..ResourceTemplate::default()
                }],
            },
            completions: false,
        }
    }

    fn text(text: String) -> ResourceContents {
        ResourceContents {
            uri: URI.into(),
            mime_type: Some(MARKDOWN.into()),
            text: Some(text),
            blob: None,
        }
    }

    fn blob(len: usize) -> ResourceContents {
        ResourceContents {
            uri: IMAGE_URI.into(),
            mime_type: Some(PNG.into()),
            text: None,
            blob: Some("A".repeat(len)),
        }
    }

    #[test_case(1, false ; "within_the_bound")]
    #[test_case(MAX_LISTED + 1, true ; "past_the_bound")]
    fn a_listing_keeps_the_first_resources_of_each_server(count: usize, truncated: bool) {
        let listed = listing(&[offer(count)], false);
        let server = &listed.servers[0];
        assert_eq!(server.resources.len(), count.min(MAX_LISTED));
        assert_eq!(server.truncated, truncated);
    }

    #[test_case(MAX_TEXT_BYTES, false ; "text_at_the_bound")]
    #[test_case(MAX_TEXT_BYTES + 1, true ; "text_past_the_bound")]
    fn a_read_cuts_text_at_the_bound(len: usize, truncated: bool) {
        let read = bounded(vec![text("x".repeat(len))]);
        let ReadContent::Text { text, .. } = &read.contents[0] else {
            panic!("a text content");
        };
        assert_eq!(text.len(), len.min(MAX_TEXT_BYTES));
        assert_eq!(read.truncated, truncated);
    }

    #[test]
    fn a_blob_past_the_bound_keeps_its_type_and_drops_its_data() {
        let read = bounded(vec![blob(MAX_BLOB_BASE64), blob(1)]);
        let data: Vec<bool> = read
            .contents
            .iter()
            .map(|content| matches!(content, ReadContent::Blob { data: Some(_), .. }))
            .collect();
        assert_eq!(data, [true, false]);
        assert!(read.truncated);
    }

    fn request(method: &str, params: Value) -> Value {
        json!({"jsonrpc": "2.0", "id": PROMPT_ID, "method": method, "params": params})
    }

    #[test]
    fn a_session_without_mcp_lists_nothing_and_refuses_a_read() {
        let mut test = TestServer::with_session();
        let sid = test.sid.clone();

        test.server
            .handle_message(request(MCP_RESOURCES, json!({"sessionId": sid})));
        let listed = test.next_message();
        test.server.handle_message(request(
            MCP_RESOURCE_READ,
            json!({"sessionId": sid, "server": SERVER, "uri": URI}),
        ));
        let read = test.next_message();

        assert_eq!(
            listed["result"],
            json!({"servers": [], "connecting": false})
        );
        assert_eq!(read["error"]["message"], json!(NO_MCP));
    }

    #[test]
    fn the_listing_and_a_read_match_the_web_fixtures() {
        chat_fixture(
            "mcp-resources",
            &serde_json::to_value(listing(&[offer(1)], false)).unwrap(),
        );
        chat_fixture(
            "mcp-resource-read",
            &serde_json::to_value(bounded(vec![text(INTRO.into()), blob(4)])).unwrap(),
        );
    }
}
