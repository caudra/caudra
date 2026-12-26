//! The host's MCP servers as a front end shows them: the frame a link sends after each snapshot
//! and each time the session's servers published another snapshot, and the copy a remote tab's
//! picker, prompt commands and resource mentions read.

use std::path::PathBuf;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use smol::future;
#[cfg(test)]
use strum::VariantNames;

use super::frame::NativeError;
use super::project::Project;
use super::unproject::FromWire;
use crate::headless::Live;
use crate::mcp::config::{
    HTTP_TRANSPORT, McpConfigSource, McpReviewSummary, McpServerInfo, McpServerStatus,
    STDIO_TRANSPORT, UNKNOWN_TRANSPORT, safe_review_command, safe_review_url,
};
use crate::mcp::kind::McpServerKind;
use crate::mcp::protocol::{ListCapability, ServerCapabilities, ServerDiscovery, ServerInfo};
use crate::mcp::resources::{Resource, ResourceLists, ResourceTemplate};
use crate::mcp::{
    McpHandle, McpPromptArg, McpPromptInfo, McpServerResources, McpSnapshot, McpSnapshotReader,
    Published,
};

/// The host's MCP servers as its session last published them.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireMcp {
    pub servers: Vec<WireMcpServer>,
    pub prompts: Vec<WireMcpPrompt>,
    pub resources: Vec<WireMcpResources>,
}

impl Project for McpSnapshot {
    type Wire = WireMcp;

    /// The host's child processes and its generation count stay home: a copy counts its own.
    fn project(&self) -> WireMcp {
        let Self {
            infos,
            prompts,
            resources,
            pids: _,
            generation: _,
        } = self;
        WireMcp {
            servers: infos.project(),
            prompts: prompts.project(),
            resources: resources.project(),
        }
    }
}

impl FromWire for McpSnapshot {
    fn from_wire(wire: WireMcp) -> Result<Self, NativeError> {
        let WireMcp {
            servers,
            prompts,
            resources,
        } = wire;
        Ok(Self {
            infos: FromWire::from_wire(servers)?,
            prompts: FromWire::from_wire(prompts)?,
            resources: FromWire::from_wire(resources)?,
            pids: Vec::new(),
            generation: 0,
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireMcpServer {
    pub name: String,
    pub transport_kind: String,
    pub tool_count: usize,
    pub prompt_count: usize,
    pub status: WireMcpStatus,
    pub config_path: PathBuf,
    pub url: Option<String>,
    pub review: WireMcpReview,
    pub kind: Option<WireMcpKind>,
    pub discovery: Option<WireMcpDiscovery>,
}

impl Project for McpServerInfo {
    type Wire = WireMcpServer;

    /// The server's OAuth client, the addresses the host resolved and the credentials its URL
    /// carries stay on the host, which alone connects to the server.
    fn project(&self) -> WireMcpServer {
        let Self {
            name,
            transport_kind,
            tool_count,
            prompt_count,
            status,
            config_path,
            url,
            oauth: _,
            resolved_addresses: _,
            review,
            kind,
            discovery,
        } = self;
        WireMcpServer {
            name: name.clone(),
            transport_kind: transport_kind.project(),
            tool_count: *tool_count,
            prompt_count: *prompt_count,
            status: status.project(),
            config_path: config_path.clone(),
            url: url.as_deref().map(safe_review_url),
            review: review.project(),
            kind: kind.project(),
            discovery: discovery.project(),
        }
    }
}

impl FromWire for McpServerInfo {
    fn from_wire(wire: WireMcpServer) -> Result<Self, NativeError> {
        let WireMcpServer {
            name,
            transport_kind,
            tool_count,
            prompt_count,
            status,
            config_path,
            url,
            review,
            kind,
            discovery,
        } = wire;
        Ok(Self {
            name,
            transport_kind: known_transport(&transport_kind),
            tool_count,
            prompt_count,
            status: FromWire::from_wire(status)?,
            config_path,
            url,
            oauth: None,
            resolved_addresses: Vec::new(),
            review: FromWire::from_wire(review)?,
            kind: FromWire::from_wire(kind)?,
            discovery: FromWire::from_wire(discovery)?,
        })
    }
}

/// The transport kind a host named, as this build's own constant, [`UNKNOWN_TRANSPORT`] for one
/// it does not know.
fn known_transport(kind: &str) -> &'static str {
    [STDIO_TRANSPORT, HTTP_TRANSPORT]
        .into_iter()
        .find(|known| *known == kind)
        .unwrap_or(UNKNOWN_TRANSPORT)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(test, derive(VariantNames), strum(serialize_all = "snake_case"))]
pub enum WireMcpStatus {
    Connecting,
    Running,
    AwaitingTrust,
    Disabled,
    Failed { error: String },
    NeedsAuth { url: Option<String> },
    Refused,
}

impl Project for McpServerStatus {
    type Wire = WireMcpStatus;

    fn project(&self) -> WireMcpStatus {
        match self {
            Self::Connecting => WireMcpStatus::Connecting,
            Self::Running => WireMcpStatus::Running,
            Self::AwaitingTrust => WireMcpStatus::AwaitingTrust,
            Self::Disabled => WireMcpStatus::Disabled,
            Self::Failed(error) => WireMcpStatus::Failed {
                error: error.clone(),
            },
            Self::NeedsAuth { url } => WireMcpStatus::NeedsAuth { url: url.clone() },
            Self::Refused => WireMcpStatus::Refused,
        }
    }
}

impl FromWire for McpServerStatus {
    fn from_wire(wire: WireMcpStatus) -> Result<Self, NativeError> {
        Ok(match wire {
            WireMcpStatus::Connecting => Self::Connecting,
            WireMcpStatus::Running => Self::Running,
            WireMcpStatus::AwaitingTrust => Self::AwaitingTrust,
            WireMcpStatus::Disabled => Self::Disabled,
            WireMcpStatus::Failed { error } => Self::Failed(error),
            WireMcpStatus::NeedsAuth { url } => Self::NeedsAuth { url },
            WireMcpStatus::Refused => Self::Refused,
        })
    }
}

wire_unit_enum!(WireMcpConfigSource from McpConfigSource {
    Global,
    Project,
    Runtime,
    Hub,
});

wire_unit_enum!(WireMcpKind from McpServerKind {
    HomeAssistant,
    Executor,
});

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireMcpReview {
    pub command: Option<Vec<String>>,
    pub url: Option<String>,
    pub config_source: WireMcpConfigSource,
    pub environment_names: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub project_env_names: Vec<String>,
    pub header_names: Vec<String>,
}

impl Project for McpReviewSummary {
    type Wire = WireMcpReview;

    /// The secrets in the server's command arguments stay on the host (R-4MCPARGS), whose own
    /// views show the command whole.
    fn project(&self) -> WireMcpReview {
        let Self {
            command,
            url,
            config_source,
            environment_names,
            project_env_names,
            header_names,
        } = self;
        WireMcpReview {
            command: command.as_deref().map(safe_review_command),
            url: url.clone(),
            config_source: config_source.project(),
            environment_names: environment_names.clone(),
            project_env_names: project_env_names.clone(),
            header_names: header_names.clone(),
        }
    }
}

impl FromWire for McpReviewSummary {
    fn from_wire(wire: WireMcpReview) -> Result<Self, NativeError> {
        let WireMcpReview {
            command,
            url,
            config_source,
            environment_names,
            project_env_names,
            header_names,
        } = wire;
        Ok(Self {
            command,
            url,
            config_source: FromWire::from_wire(config_source)?,
            environment_names,
            project_env_names,
            header_names,
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireMcpDiscovery {
    pub protocol_version: String,
    pub server_info: WireMcpServerInfo,
    pub capabilities: WireMcpCapabilities,
    pub instructions: Option<String>,
}

impl Project for ServerDiscovery {
    type Wire = WireMcpDiscovery;

    /// How long the server says its results stay fresh is the host's own to follow.
    fn project(&self) -> WireMcpDiscovery {
        let Self {
            protocol_version,
            server_info,
            capabilities,
            instructions,
            cache: _,
        } = self;
        WireMcpDiscovery {
            protocol_version: protocol_version.clone(),
            server_info: server_info.project(),
            capabilities: capabilities.project(),
            instructions: instructions.clone(),
        }
    }
}

impl FromWire for ServerDiscovery {
    fn from_wire(wire: WireMcpDiscovery) -> Result<Self, NativeError> {
        let WireMcpDiscovery {
            protocol_version,
            server_info,
            capabilities,
            instructions,
        } = wire;
        Ok(Self {
            protocol_version,
            server_info: FromWire::from_wire(server_info)?,
            capabilities: FromWire::from_wire(capabilities)?,
            instructions,
            cache: Default::default(),
        })
    }
}

wire_struct!(WireMcpServerInfo from ServerInfo {
    name: String,
    title: Option<String>,
    version: String,
});

wire_struct!(WireMcpCapabilities from ServerCapabilities {
    tools: Option<WireMcpListCapability>,
    prompts: Option<WireMcpListCapability>,
    resources: Option<WireMcpListCapability>,
    completions: bool,
    logging: bool,
});

wire_struct!(WireMcpListCapability from ListCapability {
    list_changed: bool,
});

wire_struct!(WireMcpPrompt from McpPromptInfo {
    display_name: String,
    qualified_name: String,
    description: String,
    arguments: Vec<WireMcpPromptArg>,
    completions: bool,
});

wire_struct!(WireMcpPromptArg from McpPromptArg {
    name: String,
    description: String,
    required: bool,
});

wire_struct!(WireMcpResources from McpServerResources {
    server: String,
    lists: WireMcpResourceLists,
    completions: bool,
});

wire_struct!(WireMcpResourceLists from ResourceLists {
    resources: Vec<WireMcpResource>,
    templates: Vec<WireMcpTemplate>,
});

wire_struct!(WireMcpResource from Resource {
    uri: String,
    name: String,
    title: Option<String>,
    description: Option<String>,
    mime_type: Option<String>,
    size: Option<u64>,
});

wire_struct!(WireMcpTemplate from ResourceTemplate {
    uri_template: String,
    name: String,
    title: Option<String>,
    description: Option<String>,
    mime_type: Option<String>,
});

/// The host's MCP servers as one link follows them: whichever servers the session runs on now,
/// and the snapshot the link last sent of them, which its client holds until the next.
pub struct McpFeed {
    mcp: Live<McpHandle>,
    /// `None` while the client holds no servers, as a copy does until the first frame.
    sent: Option<Arc<McpSnapshot>>,
}

impl McpFeed {
    pub fn new(mcp: Live<McpHandle>) -> Self {
        Self { mcp, sent: None }
    }

    /// Resolves once the servers the session runs on now published a snapshot the link has
    /// yet to send. Never resolves while the session runs on none.
    pub async fn woken(&self) {
        let Some(reader) = self.reader() else {
            return future::pending().await;
        };
        let changed = reader.changed();
        if self.owes(serving(reader.load_full()).as_ref()) {
            return;
        }
        changed.await;
    }

    /// The frame, when the servers published another snapshot since the link last sent one.
    pub fn frame(&mut self) -> Option<WireMcp> {
        let current = self.reader().and_then(|reader| serving(reader.load_full()));
        if !self.owes(current.as_ref()) {
            return None;
        }
        let frame = current
            .as_deref()
            .map_or_else(|| McpSnapshot::default().project(), Project::project);
        self.sent = current;
        Some(frame)
    }

    fn reader(&self) -> Option<McpSnapshotReader> {
        self.mcp.current().map(|mcp| mcp.reader())
    }

    fn owes(&self, current: Option<&Arc<McpSnapshot>>) -> bool {
        match (&self.sent, current) {
            (Some(sent), Some(current)) => !Arc::ptr_eq(sent, current),
            (sent, current) => sent.is_some() || current.is_some(),
        }
    }
}

/// `snapshot`, unless it shows no server, prompt or resource, which a client holds already.
fn serving(snapshot: Arc<McpSnapshot>) -> Option<Arc<McpSnapshot>> {
    let McpSnapshot {
        infos,
        prompts,
        resources,
        ..
    } = &*snapshot;
    (!infos.is_empty() || !prompts.is_empty() || !resources.is_empty()).then_some(snapshot)
}

/// What a copy keeps of the host's MCP servers: the snapshot the link last sent, under a
/// generation of the copy's own that moves with each one, for the tab's readers.
#[derive(Clone, Default)]
pub struct CopiedMcp(Arc<Published>);

impl CopiedMcp {
    pub fn reader(&self) -> McpSnapshotReader {
        McpSnapshotReader::over(Arc::clone(&self.0))
    }

    pub fn take(&self, frame: WireMcp) -> Result<(), NativeError> {
        let mut snapshot = McpSnapshot::from_wire(frame)?;
        snapshot.generation = self.0.load().generation + 1;
        self.0.store(snapshot);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::iter;

    use caudra_config::spaces::SpaceContext;
    use test_case::test_case;

    use super::*;
    use crate::mcp::config::{McpConfig, RawServerConfig, RawStdioFields, RawTransport};
    use crate::mcp::{McpCommand, completing_stub_session, start_with_config};

    const SERVER: &str = "shared";
    const PROMPT: &str = "review";
    const ARGUMENT: &str = "branch";
    const RESOURCE: &str = "file:///notes.md";
    const NO_FRAME: &str = "the link owed the client the servers it runs on";
    const NO_CHANGE: &str = "the toggled server's snapshot never went out";
    const CREDENTIAL_URL: &str = "https://user:secret@mcp.example.com/mcp?token=abc123#session";
    const REDACTED_URL: &str = "https://REDACTED:REDACTED@mcp.example.com/mcp?token=REDACTED";
    const UNHEARD_TRANSPORT: &str = "carrier-pigeon";
    const PROGRAM: &str = "npx";
    const CREDENTIAL_PAIR: &str = "DATABASE_URL=postgres://admin:hunter2@db.example.com/app";
    const REDACTED_PAIR: &str = "DATABASE_URL=postgres://REDACTED:REDACTED@db.example.com/app";

    fn listed() -> ResourceLists {
        ResourceLists {
            resources: vec![Resource {
                uri: RESOURCE.into(),
                ..Resource::default()
            }],
            templates: Vec::new(),
        }
    }

    /// One server that stays off until a toggle starts it, and fails then: it runs nothing.
    fn idle_servers() -> McpHandle {
        let server = RawServerConfig {
            enabled: false,
            timeout: caudra_config::mcp::DEFAULT_TIMEOUT_MS,
            transport: RawTransport::Stdio(RawStdioFields {
                command: Vec::new(),
                ..RawStdioFields::default()
            }),
        };
        let config = McpConfig {
            mcp: HashMap::from([(SERVER.to_owned(), server)]),
            ..McpConfig::default()
        };
        start_with_config(config, &SpaceContext::detached()).unwrap()
    }

    fn statuses(snapshot: &McpSnapshot) -> Vec<(String, McpServerStatus)> {
        snapshot
            .infos
            .iter()
            .map(|info| (info.name.clone(), info.status.clone()))
            .collect()
    }

    #[test]
    fn a_copy_shows_the_servers_prompts_and_resources_its_host_runs() {
        let session = completing_stub_session(listed(), PROMPT, &[ARGUMENT], &[]);
        let host = session.reader().load_full();
        let mut feed = McpFeed::new(Live::from(Some(McpHandle::clone(&session))));
        let copy = CopiedMcp::default();

        copy.take(feed.frame().expect(NO_FRAME)).unwrap();

        let copied = copy.reader().load_full();
        assert_eq!(format!("{:?}", copied.infos), format!("{:?}", host.infos));
        let prompts = |snapshot: &McpSnapshot| {
            snapshot
                .prompts
                .iter()
                .map(|prompt| (prompt.qualified_name.clone(), prompt.arguments.len()))
                .collect::<Vec<_>>()
        };
        assert_eq!(prompts(&copied), prompts(&host));
        assert_eq!(copied.resources, host.resources);
        assert!(feed.frame().is_none());
    }

    #[test]
    fn a_link_sends_what_its_servers_published_since_its_last_frame() {
        smol::block_on(async {
            let mcp = idle_servers();
            let mut feed = McpFeed::new(Live::from(Some(mcp.clone())));
            let copy = CopiedMcp::default();
            copy.take(feed.frame().expect(NO_FRAME)).unwrap();
            let first = copy.reader().load_full();

            mcp.send(McpCommand::Toggle {
                server: SERVER.into(),
                enabled: true,
            });
            while !matches!(
                statuses(&copy.reader().load())[..],
                [(_, McpServerStatus::Failed(_))]
            ) {
                feed.woken().await;
                copy.take(feed.frame().expect(NO_CHANGE)).unwrap();
            }

            let copied = copy.reader().load_full();
            assert_eq!(statuses(&copied), statuses(&mcp.reader().load()));
            assert_eq!(
                statuses(&first),
                [(SERVER.to_owned(), McpServerStatus::Disabled)]
            );
            assert!(copied.generation > first.generation);
            mcp.shutdown().await;
        });
    }

    #[test]
    fn a_link_that_owes_a_frame_wakes_at_once() {
        let session = completing_stub_session(listed(), PROMPT, &[ARGUMENT], &[]);
        let feed = McpFeed::new(Live::from(Some(McpHandle::clone(&session))));

        let woke = smol::block_on(future::or(
            async {
                feed.woken().await;
                true
            },
            async {
                future::yield_now().await;
                false
            },
        ));

        assert!(woke, "{NO_FRAME}");
    }

    #[test]
    fn a_link_clears_the_servers_a_reload_removed_and_owes_a_new_client_nothing() {
        smol::block_on(async {
            let mcp = idle_servers();
            let mut sent = McpFeed::new(Live::from(Some(mcp.clone())));
            sent.frame().expect(NO_FRAME);

            mcp.reload(McpConfig::default());
            while !mcp.reader().load().infos.is_empty() {
                future::yield_now().await;
            }

            let cleared = sent.frame().expect(NO_CHANGE);
            assert!(cleared.servers.is_empty() && cleared.prompts.is_empty());
            assert!(
                McpFeed::new(Live::from(Some(mcp.clone())))
                    .frame()
                    .is_none()
            );
            mcp.shutdown().await;
        });
    }

    /// The server's URL reaches a link as its review does, with every credential it carries
    /// redacted: they stay on the host, which alone connects.
    #[test]
    fn a_link_never_sends_the_credentials_in_a_server_url() {
        let sent = http_server().project().url;

        assert_eq!(sent.as_deref(), Some(REDACTED_URL));
    }

    /// R-4MCPARGS: a link hears a server's program and plain arguments, never the secrets its
    /// command carries. The host's own review keeps the command whole.
    #[test_case(&["--token", "abc123"], &["--token", "REDACTED"] ; "flag_then_value")]
    #[test_case(&["--API-KEY=abc123"], &["--API-KEY=REDACTED"] ; "flag_equals_value")]
    #[test_case(&["--client_secret", "abc123"], &["--client_secret", "REDACTED"] ; "underscored_flag")]
    #[test_case(&["--password=abc123"], &["--password=REDACTED"] ; "password")]
    #[test_case(&["GITHUB_TOKEN=abc123"], &["GITHUB_TOKEN=REDACTED"] ; "secret_named_pair")]
    #[test_case(&[CREDENTIAL_URL], &[REDACTED_URL] ; "url")]
    #[test_case(&[CREDENTIAL_PAIR], &[REDACTED_PAIR] ; "url_in_a_pair")]
    #[test_case(&["--password=user:hunter2"], &["--password=REDACTED"] ; "secret_pair_with_a_colon")]
    #[test_case(&["mcp-remote", "https://mcp.example.com/sse", "--header", "Authorization: Bearer abc123"], &["mcp-remote", "https://mcp.example.com/sse", "--header", "Authorization: REDACTED"] ; "header_flag_then_header")]
    #[test_case(&["-H", "Authorization:Bearer abc123"], &["-H", "Authorization:REDACTED"] ; "short_header_flag")]
    #[test_case(&["--header=X-Api-Key: abc123"], &["--header=X-Api-Key: REDACTED"] ; "header_flag_equals_header")]
    #[test_case(&["--key", "abc123"], &["--key", "REDACTED"] ; "bare_key")]
    #[test_case(&["--bearer", "abc123"], &["--bearer", "REDACTED"] ; "bearer_flag")]
    #[test_case(&["serve", "--port", "8080", "--mode=fast", "-v"], &["serve", "--port", "8080", "--mode=fast", "-v"] ; "plain")]
    #[test_case(&["--keyboard", "dvorak", "--monkey", "patch", "-H", "Accept: text/plain"], &["--keyboard", "dvorak", "--monkey", "patch", "-H", "Accept: text/plain"] ; "plain_key_like_words_and_header")]
    fn a_link_never_hears_the_secrets_in_a_servers_command(arguments: &[&str], sent: &[&str]) {
        let command: Vec<String> = iter::once(PROGRAM)
            .chain(arguments.iter().copied())
            .map(String::from)
            .collect();
        let mut server = http_server();
        server.review.command = Some(command.clone());

        let projected = server.project().review.command;

        let expected: Vec<String> = iter::once(PROGRAM)
            .chain(sent.iter().copied())
            .map(String::from)
            .collect();
        assert_eq!(projected, Some(expected));
        assert_eq!(server.review.command, Some(command));
    }

    /// R-CBOUNDS: a copy reads the transport kind its host named as one of its own, and any
    /// other as the one fallback, so a host never grows what a copy keeps.
    #[test_case(HTTP_TRANSPORT, HTTP_TRANSPORT; "known")]
    #[test_case(UNHEARD_TRANSPORT, UNKNOWN_TRANSPORT; "unknown")]
    fn a_copy_reads_a_transport_kind_as_one_it_knows(sent: &str, read: &str) {
        let mut wire = http_server().project();
        wire.transport_kind = sent.into();

        let copied = McpServerInfo::from_wire(wire).unwrap().transport_kind;

        assert_eq!(copied, read);
    }

    fn http_server() -> McpServerInfo {
        McpServerInfo {
            name: SERVER.into(),
            transport_kind: HTTP_TRANSPORT,
            tool_count: 0,
            prompt_count: 0,
            status: McpServerStatus::Disabled,
            config_path: PathBuf::new(),
            url: Some(CREDENTIAL_URL.into()),
            oauth: None,
            resolved_addresses: Vec::new(),
            review: McpReviewSummary {
                command: None,
                url: None,
                config_source: McpConfigSource::Project,
                environment_names: Vec::new(),
                project_env_names: Vec::new(),
                header_names: Vec::new(),
            },
            kind: None,
            discovery: None,
        }
    }

    #[test]
    fn a_link_owes_a_client_of_a_session_on_no_servers_nothing() {
        let mut feed = McpFeed::new(Live::default());

        assert!(feed.frame().is_none());
    }
}
