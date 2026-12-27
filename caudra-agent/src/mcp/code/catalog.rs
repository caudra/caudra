//! The `# MCP servers` reminder: what the `code` tool can reach, within a token budget.
//!
//! Every server is announced; tool lines share what the budget leaves, round-robin across
//! servers and cheapest first, so one large server cannot crowd out the rest.

use std::collections::{HashMap, VecDeque};
use std::sync::LazyLock;

use caudra_providers::{Message, estimate_tokens};

use super::naming::Names;
use super::signature::{one_line, signature, summary};
use super::view::{ServerState, ServerView};
use crate::agent::{last_announced, standing_notice};
use crate::code::{decide, embed};
use crate::mcp::McpSession;
use crate::prompt::{
    CATALOG_SLOT, MCP_SERVERS_MARKER, MCP_SERVERS_PROMPT, MCP_SERVERS_WITHDRAWN_PROMPT,
};

pub const CATALOG_BUDGET_TOKENS: usize = 2_000;

const USAGE: &str = "Call these with the `code` tool: `await <server>.<tool>(...)`.";
const NO_SERVERS: &str = "No MCP server is enabled.";
const COMPLETE: &str = "This list is complete: do not guess other names.";
const PARTIAL: &str = "Some tools are not listed: find them with `mcp.search(\"query\")`, which returns exact signatures.";
const CONNECTED: &str = "connected";
const CONNECTING: &str = "connecting";
const AWAITING_TRUST: &str = "awaiting trust";
const NEEDS_LOGIN: &str = "needs login";
const FAILED: &str = "failed";
const RESOURCES: &str = "resources";
const TOOL: &str = "tool";
const TOOLS: &str = "tools";
const MAX_FAILURE_CHARS: usize = 120;
const DECISIONS_HEADING: &str = "\n\n## Decision helpers\n";
/// Appended when the session has a decision engine, which the `decisions` module needs.
static DECISIONS_SECTION: LazyLock<String> =
    LazyLock::new(|| format!("{DECISIONS_HEADING}{}", decide::GUIDANCE));
const EMBEDDINGS_HEADING: &str = "\n\n## Embedding helpers\n";
/// Appended while an embedding endpoint is active, which the `embeddings` module needs.
static EMBEDDINGS_SECTION: LazyLock<String> =
    LazyLock::new(|| format!("{EMBEDDINGS_HEADING}{}", embed::GUIDANCE));

/// The modules the reminder describes beside the servers, which only some sessions can use.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Helpers {
    pub decisions: bool,
    pub embeddings: bool,
}

/// What keeps a server's tools out of reach, or `None` when it is connected.
pub fn unavailable(state: &ServerState) -> Option<String> {
    match state {
        ServerState::Connected => None,
        ServerState::Connecting => Some(CONNECTING.to_owned()),
        ServerState::AwaitingTrust => Some(AWAITING_TRUST.to_owned()),
        ServerState::NeedsLogin => Some(NEEDS_LOGIN.to_owned()),
        ServerState::Failed(message) => Some(format!(
            "{FAILED}: {}",
            one_line(message, MAX_FAILURE_CHARS)
        )),
    }
}

/// The `# MCP servers` block a turn should carry, `None` when the transcript already states it.
/// `session` is what the agent reaches through the `code` tool, `None` when it cannot reach the
/// tool; with nothing to list, a list still in force is withdrawn. `helpers` adds what
/// a session with a decision engine or an embedding endpoint can also call, and states the block
/// even when no server is listed.
pub fn notice(
    history: &[Message],
    session: Option<&McpSession>,
    helpers: Helpers,
) -> Option<Message> {
    let catalog = session
        .filter(|session| session.has_enabled_server())
        .map(|session| {
            let servers = session.servers();
            render(&servers, &Names::new(&servers))
        })
        .filter(|catalog| !catalog.is_empty());
    let listed = (catalog.is_some() || helpers != Helpers::default()).then(|| {
        let mut body = catalog.unwrap_or_else(|| NO_SERVERS.to_owned());
        if helpers.decisions {
            body.push_str(&DECISIONS_SECTION);
        }
        if helpers.embeddings {
            body.push_str(&EMBEDDINGS_SECTION);
        }
        MCP_SERVERS_PROMPT.replace(CATALOG_SLOT, &body)
    });
    let withdrawn =
        || last_announced(history, &[MCP_SERVERS_MARKER]).map(|_| MCP_SERVERS_WITHDRAWN_PROMPT);
    standing_notice(
        history,
        MCP_SERVERS_MARKER,
        listed.as_deref().or_else(withdrawn),
    )
}

/// The reminder body, or an empty string when no server is configured.
pub fn render(servers: &[ServerView], names: &Names) -> String {
    let by_name: HashMap<&str, &ServerView> = servers
        .iter()
        .map(|server| (server.name.as_str(), server))
        .collect();
    let mut sections: Vec<Section> = names
        .namespaces()
        .filter_map(|(namespace, server)| {
            Some(Section::new(
                namespace,
                by_name.get(server).copied()?,
                names,
            ))
        })
        .collect();
    if sections.is_empty() {
        return String::new();
    }
    let reserved = tokens(&intro(PARTIAL))
        + sections
            .iter()
            .map(|section| tokens(&section.preamble(Some(section.total()))))
            .sum::<usize>();
    fill(
        &mut sections,
        CATALOG_BUDGET_TOKENS.saturating_sub(reserved),
    );
    let complete = sections
        .iter()
        .all(|section| section.listed() == section.total());
    let mut catalog = intro(if complete { COMPLETE } else { PARTIAL });
    for section in &mut sections {
        let shown = (section.listed() < section.total()).then(|| section.listed());
        catalog.push_str(&section.preamble(shown));
        section.chosen.sort_unstable_by_key(|line| line.method);
        for line in &section.chosen {
            catalog.push_str(&line.text);
        }
    }
    catalog.truncate(catalog.trim_end().len());
    catalog
}

struct Line<'a> {
    method: &'a str,
    /// Ends with a newline, so its cost is what it adds to the catalog.
    text: String,
    tokens: usize,
}

struct Section<'a> {
    namespace: &'a str,
    server: &'a ServerView,
    /// Cheapest first.
    pending: VecDeque<Line<'a>>,
    chosen: Vec<Line<'a>>,
}

impl<'a> Section<'a> {
    fn new(namespace: &'a str, server: &'a ServerView, names: &'a Names) -> Self {
        let mut pending: Vec<Line> = if server.state == ServerState::Connected {
            names
                .tools(server)
                .into_iter()
                .map(|(method, tool)| {
                    let signature = signature(method, tool);
                    let summary = summary(tool);
                    let text = if summary.is_empty() {
                        format!("- {}\n", signature.text)
                    } else {
                        format!("- {}: {summary}\n", signature.text)
                    };
                    Line {
                        method,
                        tokens: tokens(&text),
                        text,
                    }
                })
                .collect()
        } else {
            Vec::new()
        };
        pending.sort_unstable_by(|left, right| {
            (left.tokens, left.method).cmp(&(right.tokens, right.method))
        });
        Self {
            namespace,
            server,
            pending: pending.into(),
            chosen: Vec::new(),
        }
    }

    fn total(&self) -> usize {
        self.server.tools.len()
    }

    fn listed(&self) -> usize {
        self.chosen.len()
    }

    /// The header and instructions. `shown` is how many tools are listed when not all of them are.
    fn preamble(&self, shown: Option<usize>) -> String {
        let title = self
            .server
            .title
            .as_deref()
            .filter(|title| *title != self.namespace)
            .map(|title| format!(": {title}"))
            .unwrap_or_default();
        let status = unavailable(&self.server.state).unwrap_or_else(|| {
            let total = self.total();
            let noun = if total == 1 { TOOL } else { TOOLS };
            let count = match shown {
                Some(shown) => format!("showing {shown} of {total} {noun}"),
                None => format!("{total} {noun}"),
            };
            let resources = if self.server.resources {
                format!(", {RESOURCES}")
            } else {
                String::new()
            };
            format!("{CONNECTED}, {count}{resources}")
        });
        let mut preamble = format!("## {}{title} ({status})\n", self.namespace);
        if let Some(instructions) = self
            .server
            .instructions
            .as_deref()
            .map(str::trim)
            .filter(|instructions| !instructions.is_empty())
        {
            preamble.push_str(instructions);
            preamble.push('\n');
        }
        preamble
    }
}

fn intro(completeness: &str) -> String {
    format!("{USAGE} {completeness}\n\n")
}

/// Hands out `budget` one line per server per round, until each server's next line no longer fits.
fn fill(sections: &mut [Section], mut budget: usize) {
    let mut open = true;
    while open {
        open = false;
        for section in sections.iter_mut() {
            let Some(next) = section.pending.front() else {
                continue;
            };
            if next.tokens > budget {
                section.pending.clear();
                continue;
            }
            budget -= next.tokens;
            section.chosen.extend(section.pending.pop_front());
            open = true;
        }
    }
}

fn tokens(text: &str) -> usize {
    estimate_tokens(text) as usize
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use test_case::test_case;

    use super::*;
    use crate::mcp::code::naming::tests::{server, tool};
    use crate::mcp::code::view::ToolView;

    const INSTRUCTIONS: &str = "Prefer list_issues over search.";
    const STUB_TOOL: &str = "stub.list_issues";
    const OTHER_STUB_TOOL: &str = "stub.close_issue";
    const DECIDING: Helpers = Helpers {
        decisions: true,
        embeddings: false,
    };
    const LISTED: &str = "a list the transcript lacks must be announced";
    const REPEATED: &str = "a list the transcript already states must not repeat";
    const WITHDRAWN: &str = "an announced list must be withdrawn once nothing is left";
    const LONG_DESCRIPTION: &str = "Does one specific thing to a resource in the remote service.";

    fn described(name: &str) -> ToolView {
        ToolView {
            description: LONG_DESCRIPTION.to_owned(),
            input_schema: json!({"properties": {"owner": {"type": "string"}, "repo": {"type": "string"}}}),
            ..tool(name)
        }
    }

    fn many_tools(prefix: &str, count: usize) -> Vec<ToolView> {
        (0..count)
            .map(|index| described(&format!("{prefix}_{index}")))
            .collect()
    }

    fn catalog(servers: &[ServerView]) -> String {
        render(servers, &Names::new(servers))
    }

    #[test]
    fn no_servers_render_nothing() {
        assert_eq!(catalog(&[]), "");
    }

    #[test]
    fn a_small_catalog_is_complete() {
        let github = ServerView {
            title: Some("GitHub".to_owned()),
            instructions: Some(INSTRUCTIONS.to_owned()),
            resources: true,
            ..server("github", vec![described("list_issues")])
        };
        let broken = ServerView {
            state: ServerState::Failed("connection\nrefused".to_owned()),
            ..server("broken", Vec::new())
        };
        let linear = ServerView {
            state: ServerState::NeedsLogin,
            ..server("linear", Vec::new())
        };
        let expected = format!(
            "{USAGE} {COMPLETE}\n\n\
             ## broken (failed: connection refused)\n\
             ## github: GitHub (connected, 1 tool, resources)\n\
             {INSTRUCTIONS}\n\
             - list_issues(input?: {{ owner?: string; repo?: string }}): Promise<any>: {LONG_DESCRIPTION}\n\
             ## linear (needs login)"
        );
        assert_eq!(catalog(&[linear, github, broken]), expected);
    }

    #[test]
    fn the_catalog_ignores_input_order() {
        let mut servers = vec![
            server("alpha", many_tools("a", 40)),
            server("beta", many_tools("b", 40)),
            server("gamma", many_tools("c", 3)),
        ];
        let forward = catalog(&servers);
        servers.reverse();
        servers.iter_mut().for_each(|server| server.tools.reverse());
        assert_eq!(catalog(&servers), forward);
    }

    #[test]
    fn a_catalog_over_budget_lists_what_fits_and_says_so() {
        let servers = [
            ServerView {
                instructions: Some(INSTRUCTIONS.to_owned()),
                ..server("alpha", many_tools("a", 100))
            },
            server("beta", many_tools("b", 100)),
        ];
        let catalog = catalog(&servers);
        assert!(catalog.contains(PARTIAL), "{catalog}");
        assert!(catalog.contains(INSTRUCTIONS), "{catalog}");
        assert!(
            catalog.contains("## alpha (connected, showing "),
            "{catalog}"
        );
        assert!(
            catalog.contains("## beta (connected, showing "),
            "{catalog}"
        );
        assert!(tokens(&catalog) <= CATALOG_BUDGET_TOKENS, "{catalog}");
        let alpha = catalog.matches("- a_").count();
        let beta = catalog.matches("- b_").count();
        assert!(alpha > 0 && alpha.abs_diff(beta) <= 1, "{alpha} vs {beta}");
    }

    #[test]
    fn headers_survive_when_no_tool_fits() {
        let instructions = "word ".repeat(CATALOG_BUDGET_TOKENS * 2);
        let servers = [ServerView {
            instructions: Some(instructions),
            ..server("alpha", many_tools("a", 2))
        }];
        let catalog = catalog(&servers);
        assert!(
            catalog.contains("## alpha (connected, showing 0 of 2 tools)"),
            "{catalog}"
        );
        assert!(!catalog.contains("- a_"), "{catalog}");
    }

    #[test]
    fn listed_tools_print_in_method_order() {
        let tools = vec![
            described("zeta"),
            described("alpha_with_a_much_longer_name"),
        ];
        let catalog = catalog(&[server("srv", tools)]);
        let alpha = catalog
            .find("- alpha_with_a_much_longer_name(")
            .expect("alpha listed");
        let zeta = catalog.find("- zeta(").expect("zeta listed");
        assert!(alpha < zeta, "{catalog}");
    }

    #[test]
    fn nothing_is_said_without_a_server() {
        assert!(notice(&[], None, Helpers::default()).is_none());
    }

    #[test]
    fn a_list_is_stated_once_and_restated_when_it_changes() {
        let session = crate::mcp::stub_session(&[(STUB_TOOL, LONG_DESCRIPTION)]);
        let listed = notice(&[], Some(&session), Helpers::default()).expect(LISTED);
        let text = listed.user_text().unwrap();
        assert!(text.contains(MCP_SERVERS_MARKER), "{text}");
        assert!(text.contains("- list_issues("), "{text}");
        let history = [listed];
        assert!(
            notice(&history, Some(&session), Helpers::default()).is_none(),
            "{REPEATED}"
        );

        let changed = crate::mcp::stub_session(&[(OTHER_STUB_TOOL, LONG_DESCRIPTION)]);
        let restated = notice(&history, Some(&changed), Helpers::default()).expect(LISTED);
        assert!(restated.user_text().unwrap().contains("- close_issue("));
    }

    #[test_case(true ; "with_an_engine")]
    #[test_case(false ; "without_an_engine")]
    fn decision_helpers_are_listed_only_with_an_engine(decisions: bool) {
        let session = crate::mcp::stub_session(&[(STUB_TOOL, LONG_DESCRIPTION)]);
        let listed = notice(
            &[],
            Some(&session),
            Helpers {
                decisions,
                embeddings: false,
            },
        )
        .expect(LISTED);
        let text = listed.user_text().unwrap();
        assert_eq!(
            text.contains(DECISIONS_SECTION.as_str()),
            decisions,
            "{text}"
        );
    }

    #[test]
    fn decision_helpers_are_stated_without_a_server() {
        let expected = MCP_SERVERS_PROMPT
            .replace(CATALOG_SLOT, &format!("{NO_SERVERS}{}", *DECISIONS_SECTION));
        let listed = notice(&[], None, DECIDING).expect(LISTED);
        assert_eq!(listed.user_text(), Some(expected.as_str()));
        let history = [listed];
        assert!(notice(&history, None, DECIDING).is_none(), "{REPEATED}");
    }

    #[test]
    fn embedding_helpers_follow_the_decision_helpers() {
        let listed = notice(
            &[],
            None,
            Helpers {
                embeddings: true,
                ..DECIDING
            },
        )
        .expect(LISTED);
        let both = format!("{}{}", *DECISIONS_SECTION, *EMBEDDINGS_SECTION);
        assert!(listed.user_text().unwrap().contains(&both));
        let history = [listed];
        let restated = notice(&history, None, DECIDING).expect(LISTED);
        assert!(
            !restated
                .user_text()
                .unwrap()
                .contains(EMBEDDINGS_SECTION.as_str())
        );
    }

    #[test]
    fn embedding_helpers_stay_within_their_budget() {
        const EMBEDDINGS_SECTION_TOKENS: usize = 150;
        const OVER_BUDGET: &str = "the embedding helpers outgrew their share of the reminder";
        let tokens = estimate_tokens(&EMBEDDINGS_SECTION) as usize;
        assert!(
            tokens <= EMBEDDINGS_SECTION_TOKENS,
            "{OVER_BUDGET}: {tokens}"
        );
    }

    #[test]
    fn decision_helpers_stay_within_their_budget() {
        const DECISIONS_SECTION_TOKENS: usize = 420;
        const OVER_BUDGET: &str = "the decision helpers outgrew their share of the reminder";
        let tokens = estimate_tokens(&DECISIONS_SECTION) as usize;
        assert!(
            tokens <= DECISIONS_SECTION_TOKENS,
            "{OVER_BUDGET}: {tokens}"
        );
    }

    #[test]
    fn an_announced_list_is_withdrawn_once() {
        let session = crate::mcp::stub_session(&[(STUB_TOOL, LONG_DESCRIPTION)]);
        let history = [notice(&[], Some(&session), Helpers::default()).expect(LISTED)];
        let withdrawal = notice(&history, None, Helpers::default()).expect(WITHDRAWN);
        assert_eq!(withdrawal.user_text(), Some(MCP_SERVERS_WITHDRAWN_PROMPT));

        let history = [history[0].clone(), withdrawal];
        assert!(
            notice(&history, None, Helpers::default()).is_none(),
            "{REPEATED}"
        );
    }
}
