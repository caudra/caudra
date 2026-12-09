//! Which of the user's connections each role of a revision is bound to, and what the binding
//! grants. A publish keeps a role's connection while its service is unchanged, binds a new role
//! to the one connection of its service, and asks the caller to choose when there are several.
//!
//! Each messaging name `meta.uses.sessions.message` lists is bound the same way, as a role named
//! for it, to the id of the session that held the name when the user approved it. A handler's
//! message goes to that session only, so a session that takes the name later gets nothing.
//!
//! Each role `meta.uses.mcp` lists is bound to one of the user's global or hub MCP servers, its
//! `connection` and `label` the server's name and its `identity` the authority digest of the
//! server's definition. Its `methods` are the granted tools, each one the server did not say only
//! reads when it was granted marked with [`WRITE_MARK`].

use std::collections::BTreeMap;

use caudra_storage::apps::AppBinding;

use crate::meta::{McpRole, Role, Uses};

/// The Integrations page of the user docs, where a connection is made.
pub const INTEGRATIONS_DOCS: &str = "https://caudra.ai/docs/integrations/";
/// The service of a binding that names the session a messaging name is bound to.
pub const SESSION_SERVICE: &str = "session";
/// The service of a binding that grants an MCP server's tools.
pub const MCP_SERVICE: &str = "mcp";
/// Marks a granted MCP tool that may write: its server did not say it only reads.
pub const WRITE_MARK: char = '*';
const GRANT_SEPARATOR: &str = ", ";
/// What to do about an MCP server a role cannot be bound to.
pub const MCP_PAGE_ADVICE: &str = "on the MCP page, then publish again";

/// One of the user's MCP servers, as a publish or bind finds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpServer {
    pub name: String,
    /// The digest of the server's definition and where it came from; a binding holds while it
    /// stays the same.
    pub authority: String,
    pub disabled: bool,
    /// What the server lists now; empty while it is disabled.
    pub tools: Vec<McpTool>,
}

/// A tool an MCP server lists, whether it only reads, and why the user keeps it from every
/// agent, if they do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpTool {
    pub name: String,
    /// A server trusted to say so says it only reads (`readOnlyHint`), or the user vouched for it.
    pub read_only: bool,
    pub refused: Option<String>,
}

/// One of the user's connections, as the integrations hub lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Available {
    pub id: String,
    /// The integration id, such as `jira`.
    pub service: String,
    /// How it is shown, such as `alice on acme.atlassian.net`.
    pub label: String,
    /// The user it signs in as, empty when the service named none.
    pub identity: String,
}

/// A session that holds a messaging name now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Holder {
    /// The messaging name with its `@`.
    pub name: String,
    pub session: String,
    pub title: String,
}

/// The bindings a revision gets, and what they grant that the earlier ones did not: another
/// connection, another user on the same connection, or a write method.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub bindings: Vec<AppBinding>,
    /// One line per role, `+` when it grants more than before.
    pub lines: Vec<String>,
    pub widens: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum BindingError {
    #[error("connections.{0} names no role in meta.uses.connections")]
    UnknownRole(String),
    #[error(
        "role {role} needs a {service} connection and there is none: connect one on the web UI's Integrations page ({INTEGRATIONS_DOCS}), then publish again"
    )]
    NoConnection { role: String, service: String },
    #[error(
        "role {role} could use any of these {service} connections: {}. Choose one with apps.publish(dir, {{ connections: {{ {role}: \"<id or label>\" }} }})",
        .choices.join(", ")
    )]
    Ambiguous {
        role: String,
        service: String,
        choices: Vec<String>,
    },
    #[error("role {role} is a {service} role, and no {service} connection is {given:?}")]
    NotFound {
        role: String,
        service: String,
        given: String,
    },
    #[error(
        "no open session holds {0}: open the session with that messaging name, then publish or bind again"
    )]
    NoSession(String),
    #[error("mcp.{0} names no role in meta.uses.mcp")]
    UnknownMcpRole(String),
    #[error(
        "role {role}: no MCP server named {server} in your global mcp.toml or hub; add it {MCP_PAGE_ADVICE}"
    )]
    NoMcpServer { role: String, server: String },
    #[error("role {role}: the MCP server {server} is disabled; enable it {MCP_PAGE_ADVICE}")]
    McpServerDisabled { role: String, server: String },
    #[error(
        "role {role} declares the tool {tool}, which the MCP server {server} does not list; it lists: {}",
        .listed.join(GRANT_SEPARATOR)
    )]
    UnknownMcpTool {
        role: String,
        server: String,
        tool: String,
        listed: Vec<String>,
    },
    #[error(
        "role {role} declares the tool {tool} of the MCP server {server}, which {reason}: change that, then publish or bind again"
    )]
    McpToolRefused {
        role: String,
        server: String,
        tool: String,
        reason: String,
    },
}

/// Binds every role of `roles` for the revision `revision`. A role `chosen` names gets the
/// connection whose id or label it gives; another keeps its current connection while the
/// service is the same, and otherwise gets the only connection of its service. Each binding
/// grants exactly the role's declared writes.
pub fn plan(
    roles: &[Role],
    current: &[AppBinding],
    available: &[Available],
    chosen: &BTreeMap<String, String>,
    revision: &str,
) -> Result<Plan, BindingError> {
    if let Some(unknown) = chosen
        .keys()
        .find(|name| !roles.iter().any(|role| role.name == **name))
    {
        return Err(BindingError::UnknownRole(unknown.clone()));
    }
    let mut plan = Plan {
        bindings: Vec::with_capacity(roles.len()),
        lines: Vec::new(),
        widens: false,
    };
    for role in roles {
        let before = current
            .iter()
            .find(|binding| binding.role == role.name && binding.service == role.service);
        let connection = pick(role, before, available, chosen.get(&role.name))?;
        let methods: Vec<String> = role
            .write
            .iter()
            .map(|method| method.as_str().to_owned())
            .collect();
        let gains = before.is_none_or(|before| {
            before.connection != connection.id
                || before.identity != connection.identity
                || methods
                    .iter()
                    .any(|method| !before.methods.contains(method))
        });
        plan.widens |= gains;
        plan.lines.push(format!(
            "{} connection {} -> {} {} ({})",
            if gains { "+" } else { "=" },
            role.name,
            role.service,
            connection.label,
            grant(&methods)
        ));
        plan.bindings.push(AppBinding {
            role: role.name.clone(),
            service: role.service.clone(),
            connection: connection.id,
            label: connection.label,
            identity: connection.identity,
            methods,
            revision: revision.to_owned(),
            granted_at: 0,
        });
    }
    plan.lines.extend(
        current
            .iter()
            .filter(|binding| {
                binding.service != SESSION_SERVICE
                    && binding.service != MCP_SERVICE
                    && !plan.bindings.iter().any(|kept| kept.role == binding.role)
            })
            .map(|binding| format!("- connection {}", binding.role)),
    );
    Ok(plan)
}

/// The MCP server `role` is bound to: the one `chosen` names, else the one its binding `before`
/// names while the header names the server it named when that binding was made, `named_then`,
/// else the one the header names, else the server of the role's name.
pub fn mcp_server_for(
    role: &McpRole,
    before: Option<&AppBinding>,
    named_then: Option<&str>,
    chosen: Option<&String>,
) -> String {
    chosen
        .cloned()
        .or_else(|| {
            before
                .filter(|_| role.server.as_deref() == named_then)
                .map(|before| before.connection.clone())
        })
        .or_else(|| role.server.clone())
        .unwrap_or_else(|| role.name.clone())
}

/// Binds every role of `roles` for the revision `revision` to the server of `servers`
/// [`mcp_server_for`] picks, `named_then` holding the server each role's header named when its
/// binding was made, granting the tools it declares. A tool the server does not say only
/// reads is granted as a write. It widens on a new role, another server or definition of it, a
/// tool not granted before, or one granted as a read that is now a write.
pub fn plan_mcp(
    roles: &[McpRole],
    current: &[AppBinding],
    servers: &[McpServer],
    named_then: &BTreeMap<String, Option<String>>,
    chosen: &BTreeMap<String, String>,
    revision: &str,
) -> Result<Plan, BindingError> {
    if let Some(unknown) = chosen
        .keys()
        .find(|name| !roles.iter().any(|role| role.name == **name))
    {
        return Err(BindingError::UnknownMcpRole(unknown.clone()));
    }
    let mut plan = Plan {
        bindings: Vec::with_capacity(roles.len()),
        lines: Vec::new(),
        widens: false,
    };
    for role in roles {
        let before = current
            .iter()
            .find(|binding| binding.role == role.name && binding.service == MCP_SERVICE);
        let name = mcp_server_for(
            role,
            before,
            named_then.get(&role.name).and_then(Option::as_deref),
            chosen.get(&role.name),
        );
        let server = servers
            .iter()
            .find(|server| server.name == name)
            .ok_or_else(|| BindingError::NoMcpServer {
                role: role.name.clone(),
                server: name.clone(),
            })?;
        let binding = mcp_binding(role, server, revision)?;
        let gains = before.is_none_or(|before| {
            before.connection != binding.connection
                || before.identity != binding.identity
                || binding
                    .methods
                    .iter()
                    .map(|tool| granted_tool(tool))
                    .any(|(tool, write)| {
                        !before
                            .methods
                            .iter()
                            .map(|granted| granted_tool(granted))
                            .any(|(granted, granted_write)| {
                                granted == tool && (granted_write || !write)
                            })
                    })
        });
        plan.widens |= gains;
        plan.lines.push(format!(
            "{} {}",
            if gains { "+" } else { "=" },
            describe_mcp(&binding)
        ));
        plan.bindings.push(binding);
    }
    plan.lines.extend(
        current
            .iter()
            .filter(|binding| {
                binding.service == MCP_SERVICE
                    && !roles.iter().any(|role| role.name == binding.role)
            })
            .map(|binding| format!("- {MCP_SERVICE} {}", binding.role)),
    );
    Ok(plan)
}

/// The binding of `role` to `server` for the revision `revision`, granting the tools the role
/// declares, each one `server` does not say only reads marked as a write. Refused while the
/// server is disabled or lists no tool the role declares.
pub fn mcp_binding(
    role: &McpRole,
    server: &McpServer,
    revision: &str,
) -> Result<AppBinding, BindingError> {
    if server.disabled {
        return Err(BindingError::McpServerDisabled {
            role: role.name.clone(),
            server: server.name.clone(),
        });
    }
    let methods = role
        .tools
        .iter()
        .map(|tool| {
            let listed = server
                .tools
                .iter()
                .find(|listed| listed.name == *tool)
                .ok_or_else(|| BindingError::UnknownMcpTool {
                    role: role.name.clone(),
                    server: server.name.clone(),
                    tool: tool.clone(),
                    listed: server.tools.iter().map(|tool| tool.name.clone()).collect(),
                })?;
            if let Some(reason) = &listed.refused {
                return Err(BindingError::McpToolRefused {
                    role: role.name.clone(),
                    server: server.name.clone(),
                    tool: tool.clone(),
                    reason: reason.clone(),
                });
            }
            Ok(match listed.read_only {
                true => tool.clone(),
                false => format!("{tool}{WRITE_MARK}"),
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(AppBinding {
        role: role.name.clone(),
        service: MCP_SERVICE.to_owned(),
        connection: server.name.clone(),
        label: server.name.clone(),
        identity: server.authority.clone(),
        methods,
        revision: revision.to_owned(),
        granted_at: 0,
    })
}

/// A granted tool's name, and whether it was granted as a write.
pub fn granted_tool(granted: &str) -> (&str, bool) {
    match granted.strip_suffix(WRITE_MARK) {
        Some(tool) => (tool, true),
        None => (granted, false),
    }
}

/// An MCP binding for a prompt: the role, the server and the tools it grants.
pub fn describe_mcp(binding: &AppBinding) -> String {
    format!(
        "{MCP_SERVICE} {} -> {} ({})",
        binding.role,
        binding.label,
        binding.methods.join(GRANT_SEPARATOR)
    )
}

/// Binds every messaging name of `targets` for the revision `revision` to the session that holds
/// it now, or keeps its binding while no session holds it. A name no session holds and nothing
/// bound is refused: the user approves a session, never a name.
pub fn plan_sessions(
    targets: &[String],
    current: &[AppBinding],
    holders: &[Holder],
    revision: &str,
) -> Result<Plan, BindingError> {
    let mut plan = Plan {
        bindings: Vec::with_capacity(targets.len()),
        lines: Vec::new(),
        widens: false,
    };
    for target in targets {
        let before = current
            .iter()
            .find(|binding| binding.service == SESSION_SERVICE && binding.role == *target);
        let binding = match (holders.iter().find(|holder| holder.name == *target), before) {
            (Some(holder), _) => session_binding(holder, revision),
            (None, Some(before)) => AppBinding {
                revision: revision.to_owned(),
                ..before.clone()
            },
            (None, None) => return Err(BindingError::NoSession(target.clone())),
        };
        let gains = before.is_none_or(|before| before.connection != binding.connection);
        plan.widens |= gains;
        plan.lines.push(format!(
            "{} {}",
            if gains { "+" } else { "=" },
            describe_session(&binding)
        ));
        plan.bindings.push(binding);
    }
    plan.lines.extend(
        current
            .iter()
            .filter(|binding| {
                binding.service == SESSION_SERVICE && !targets.contains(&binding.role)
            })
            .map(|binding| format!("- session {}", binding.role)),
    );
    Ok(plan)
}

/// The binding of `holder`'s messaging name to its session.
pub fn session_binding(holder: &Holder, revision: &str) -> AppBinding {
    AppBinding {
        role: holder.name.clone(),
        service: SESSION_SERVICE.to_owned(),
        connection: holder.session.clone(),
        label: holder.title.clone(),
        identity: String::new(),
        methods: Vec::new(),
        revision: revision.to_owned(),
        granted_at: 0,
    }
}

/// A session binding for a prompt: the name, and the session's title and id.
pub fn describe_session(binding: &AppBinding) -> String {
    format!(
        "session {} -> {:?} ({})",
        binding.role, binding.label, binding.connection
    )
}

/// Every role bound to a connection named after it, its declared writes granted, every
/// messaging name to a session named after it, and every MCP role to a server named after it,
/// each tool granted as a read so a read-only tool may call it too: for fixture tests, whose
/// host scripts each role and delivers no message, and trials, whose host refuses every
/// connection and MCP call.
pub(crate) fn stand_ins(uses: &Uses) -> Vec<AppBinding> {
    let servers = uses.mcp.iter().map(|role| AppBinding {
        role: role.name.clone(),
        service: MCP_SERVICE.to_owned(),
        connection: role.name.clone(),
        label: role.server().to_owned(),
        identity: String::new(),
        methods: role.tools.clone(),
        revision: String::new(),
        granted_at: 0,
    });
    let sessions = uses.message_targets().iter().map(|target| {
        session_binding(
            &Holder {
                name: target.clone(),
                session: target.clone(),
                title: target.clone(),
            },
            "",
        )
    });
    uses.connections
        .iter()
        .map(|role| AppBinding {
            role: role.name.clone(),
            service: role.service.clone(),
            connection: role.name.clone(),
            label: role.name.clone(),
            identity: String::new(),
            methods: role
                .write
                .iter()
                .map(|method| method.as_str().to_owned())
                .collect(),
            revision: String::new(),
            granted_at: 0,
        })
        .chain(sessions)
        .chain(servers)
        .collect()
}

/// What a binding lets a role send, for a prompt.
pub fn grant(methods: &[String]) -> String {
    if methods.is_empty() {
        "read-only".to_owned()
    } else {
        format!("reads, {}", methods.join(", "))
    }
}

/// The connection `given` names among those of `service`: by id, else by a unique label.
pub fn find(role: &Role, available: &[Available], given: &str) -> Result<Available, BindingError> {
    let of_service = || {
        available
            .iter()
            .filter(|connection| connection.service == role.service)
    };
    let by_id = of_service().find(|connection| connection.id == given);
    let mut by_label = of_service().filter(|connection| connection.label == given);
    match (by_id, by_label.next(), by_label.next()) {
        (Some(connection), _, _) | (None, Some(connection), None) => Ok(connection.clone()),
        (None, Some(_), Some(_)) => Err(ambiguous(role, available)),
        (None, None, _) => Err(BindingError::NotFound {
            role: role.name.clone(),
            service: role.service.clone(),
            given: given.to_owned(),
        }),
    }
}

fn pick(
    role: &Role,
    before: Option<&AppBinding>,
    available: &[Available],
    chosen: Option<&String>,
) -> Result<Available, BindingError> {
    if let Some(given) = chosen {
        return find(role, available, given);
    }
    if let Some(kept) = before.and_then(|before| {
        available
            .iter()
            .find(|connection| connection.id == before.connection)
    }) {
        return Ok(kept.clone());
    }
    let mut of_service = available
        .iter()
        .filter(|connection| connection.service == role.service);
    match (of_service.next(), of_service.next()) {
        (Some(only), None) => Ok(only.clone()),
        (None, _) => Err(BindingError::NoConnection {
            role: role.name.clone(),
            service: role.service.clone(),
        }),
        (Some(_), Some(_)) => Err(ambiguous(role, available)),
    }
}

fn ambiguous(role: &Role, available: &[Available]) -> BindingError {
    BindingError::Ambiguous {
        role: role.name.clone(),
        service: role.service.clone(),
        choices: available
            .iter()
            .filter(|connection| connection.service == role.service)
            .map(|connection| format!("{} ({})", connection.id, connection.label))
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use std::slice;

    use test_case::test_case;

    use super::*;
    use crate::host::Method;

    const REVISION: &str = "next";
    const ROLE: &str = "tracker";
    const JIRA: &str = "jira";
    const GITHUB: &str = "github";
    const FIRST: &str = "first";
    const SECOND: &str = "second";
    const FIRST_LABEL: &str = "alice@acme.atlassian.net";

    fn role(service: &str, write: &[Method]) -> Role {
        Role {
            name: ROLE.to_owned(),
            service: service.to_owned(),
            write: write.to_vec(),
        }
    }

    fn connection(id: &str, service: &str) -> Available {
        Available {
            id: id.to_owned(),
            service: service.to_owned(),
            label: if id == FIRST {
                FIRST_LABEL.to_owned()
            } else {
                format!("{id}@example.com")
            },
            identity: id.to_owned(),
        }
    }

    fn bound(id: &str, service: &str, methods: &[&str]) -> AppBinding {
        AppBinding {
            role: ROLE.to_owned(),
            service: service.to_owned(),
            connection: id.to_owned(),
            label: connection(id, service).label,
            identity: id.to_owned(),
            methods: methods.iter().map(|method| (*method).to_owned()).collect(),
            revision: "before".to_owned(),
            granted_at: 0,
        }
    }

    fn planned(
        role: &Role,
        current: &[AppBinding],
        available: &[Available],
        chosen: &[(&str, &str)],
    ) -> Result<Plan, BindingError> {
        let chosen = chosen
            .iter()
            .map(|(role, given)| ((*role).to_owned(), (*given).to_owned()))
            .collect();
        plan(slice::from_ref(role), current, available, &chosen, REVISION)
    }

    #[test]
    fn the_only_connection_of_the_service_is_proposed() {
        let plan = planned(
            &role(JIRA, &[]),
            &[],
            &[connection(FIRST, JIRA), connection(SECOND, GITHUB)],
            &[],
        )
        .unwrap();
        assert_eq!(plan.bindings[0].connection, FIRST);
        assert!(plan.widens);
    }

    #[test]
    fn several_connections_need_a_choice_that_names_them() {
        let available = [connection(FIRST, JIRA), connection(SECOND, JIRA)];
        let error = planned(&role(JIRA, &[]), &[], &available, &[]).unwrap_err();
        assert!(matches!(error, BindingError::Ambiguous { ref choices, .. } if choices.len() == 2));
        let plan = planned(&role(JIRA, &[]), &[], &available, &[(ROLE, FIRST_LABEL)]).unwrap();
        assert_eq!(plan.bindings[0].connection, FIRST);
    }

    #[test]
    fn no_connection_of_the_service_points_to_the_integrations_page() {
        let error = planned(&role(JIRA, &[]), &[], &[connection(FIRST, GITHUB)], &[]).unwrap_err();
        assert_eq!(
            error,
            BindingError::NoConnection {
                role: ROLE.to_owned(),
                service: JIRA.to_owned()
            }
        );
        assert!(error.to_string().contains(INTEGRATIONS_DOCS));
    }

    #[test]
    fn a_choice_for_an_undeclared_role_is_refused() {
        let error = planned(
            &role(JIRA, &[]),
            &[],
            &[connection(FIRST, JIRA)],
            &[("other", FIRST)],
        )
        .unwrap_err();
        assert_eq!(error, BindingError::UnknownRole("other".to_owned()));
    }

    #[test_case(role(JIRA, &[]), &[], false ; "unchanged_role_keeps_its_grant")]
    #[test_case(role(JIRA, &[Method::Post]), &["POST"], false ; "granted_write_kept")]
    #[test_case(role(JIRA, &[Method::Post]), &[], true ; "new_write_method")]
    #[test_case(role(GITHUB, &[]), &[], true ; "changed_service")]
    fn a_revision_widens_when_its_roles_reach_more(next: Role, granted: &[&str], widens: bool) {
        let available = [
            connection(FIRST, JIRA),
            connection(SECOND, JIRA),
            connection(FIRST, GITHUB),
        ];
        let plan = planned(&next, &[bound(FIRST, JIRA, granted)], &available, &[]).unwrap();
        assert_eq!(plan.widens, widens);
        assert_eq!(plan.bindings[0].connection, FIRST);
    }

    #[test]
    fn a_connection_that_now_signs_in_as_another_user_widens() {
        let mut moved = connection(FIRST, JIRA);
        moved.identity = SECOND.to_owned();

        let plan = planned(&role(JIRA, &[]), &[bound(FIRST, JIRA, &[])], &[moved], &[]).unwrap();

        assert!(plan.widens);
        assert_eq!(plan.bindings[0].identity, SECOND);
    }

    const LINEAR: &str = "linear";
    const OTHER_SERVER: &str = "other";
    const MISSING_SERVER: &str = "missing";
    const DISABLED_SERVER: &str = "disabled";
    const REFUSING_SERVER: &str = "refusing";
    const REFUSAL: &str = "is in your global disabled_tools";
    const AUTHORITY: &str = "authority-1";
    const OTHER_AUTHORITY: &str = "authority-2";
    const LIST: &str = "list_issues";
    const CREATE: &str = "create_issue";
    const LIST_WRITE: &str = "list_issues*";
    const CREATE_WRITE: &str = "create_issue*";
    const UNLISTED: &str = "delete_everything";

    fn mcp_role(tools: &[&str]) -> McpRole {
        McpRole {
            name: ROLE.to_owned(),
            server: Some(LINEAR.to_owned()),
            tools: tools.iter().map(|tool| (*tool).to_owned()).collect(),
        }
    }

    fn server(name: &str, authority: &str, list_reads: bool) -> McpServer {
        McpServer {
            name: name.to_owned(),
            authority: authority.to_owned(),
            disabled: name == DISABLED_SERVER,
            tools: vec![
                McpTool {
                    name: LIST.to_owned(),
                    read_only: list_reads,
                    refused: None,
                },
                McpTool {
                    name: CREATE.to_owned(),
                    read_only: false,
                    refused: (name == REFUSING_SERVER).then(|| REFUSAL.to_owned()),
                },
            ],
        }
    }

    fn mcp_bound(methods: &[&str]) -> AppBinding {
        AppBinding {
            role: ROLE.to_owned(),
            service: MCP_SERVICE.to_owned(),
            connection: LINEAR.to_owned(),
            label: LINEAR.to_owned(),
            identity: AUTHORITY.to_owned(),
            methods: methods.iter().map(|method| (*method).to_owned()).collect(),
            revision: "before".to_owned(),
            granted_at: 0,
        }
    }

    fn mcp_planned(
        role: &McpRole,
        before: Option<&[&str]>,
        linear_authority: &str,
        list_reads: bool,
        chosen: Option<&str>,
    ) -> Result<Plan, BindingError> {
        let servers = [
            server(LINEAR, linear_authority, list_reads),
            server(OTHER_SERVER, AUTHORITY, list_reads),
            server(DISABLED_SERVER, AUTHORITY, list_reads),
            server(REFUSING_SERVER, AUTHORITY, list_reads),
        ];
        let current: Vec<AppBinding> = before.map(mcp_bound).into_iter().collect();
        let chosen = chosen
            .map(|server| (ROLE.to_owned(), server.to_owned()))
            .into_iter()
            .collect();
        plan_mcp(
            slice::from_ref(role),
            &current,
            &servers,
            &BTreeMap::new(),
            &chosen,
            REVISION,
        )
    }

    #[test_case(None, &[LIST], AUTHORITY, true, None => true ; "new_role")]
    #[test_case(Some(&[LIST]), &[LIST], AUTHORITY, true, None => false ; "unchanged")]
    #[test_case(Some(&[LIST]), &[LIST], AUTHORITY, true, Some(OTHER_SERVER) => true ; "another_server")]
    #[test_case(Some(&[LIST]), &[LIST], OTHER_AUTHORITY, true, None => true ; "changed_definition")]
    #[test_case(Some(&[LIST]), &[LIST, CREATE], AUTHORITY, true, None => true ; "new_tool")]
    #[test_case(Some(&[LIST]), &[LIST], AUTHORITY, false, None => true ; "read_now_writes")]
    #[test_case(Some(&[LIST_WRITE]), &[LIST], AUTHORITY, true, None => false ; "write_now_reads")]
    #[test_case(Some(&[LIST, CREATE_WRITE]), &[LIST], AUTHORITY, true, None => false ; "dropped_tool")]
    fn an_mcp_plan_widens_when_its_role_reaches_more(
        before: Option<&[&str]>,
        tools: &[&str],
        linear_authority: &str,
        list_reads: bool,
        chosen: Option<&str>,
    ) -> bool {
        let plan = mcp_planned(
            &mcp_role(tools),
            before,
            linear_authority,
            list_reads,
            chosen,
        )
        .unwrap();
        assert_eq!(plan.lines[0].starts_with('+'), plan.widens);
        plan.widens
    }

    #[test]
    fn an_mcp_grant_marks_each_tool_that_may_write() {
        let plan = mcp_planned(&mcp_role(&[LIST, CREATE]), None, AUTHORITY, true, None).unwrap();
        assert_eq!(plan.bindings[0].methods, [LIST, CREATE_WRITE]);
        assert_eq!(plan.bindings[0].identity, AUTHORITY);
        assert_eq!(
            plan.lines,
            [format!("+ mcp {ROLE} -> {LINEAR} ({LIST}, {CREATE_WRITE})")]
        );
    }

    #[test_case(&[LIST], Some(MISSING_SERVER) => matches BindingError::NoMcpServer { .. } ; "missing_server")]
    #[test_case(&[LIST], Some(DISABLED_SERVER) => matches BindingError::McpServerDisabled { .. } ; "disabled_server")]
    #[test_case(&[LIST, UNLISTED], None => matches BindingError::UnknownMcpTool { ref tool, ref listed, .. } if tool == UNLISTED && listed == &[LIST, CREATE] ; "unlisted_tool")]
    #[test_case(&[CREATE], Some(REFUSING_SERVER) => matches BindingError::McpToolRefused { ref tool, ref reason, .. } if tool == CREATE && reason == REFUSAL ; "tool_the_user_keeps_from_agents")]
    fn an_mcp_role_the_server_cannot_serve_is_refused(
        tools: &[&str],
        chosen: Option<&str>,
    ) -> BindingError {
        mcp_planned(&mcp_role(tools), None, AUTHORITY, true, chosen).unwrap_err()
    }

    #[test_case(Some(MISSING_SERVER), Some(LINEAR), Some(LINEAR) => MISSING_SERVER ; "a_choice_wins")]
    #[test_case(None, Some(LINEAR), Some(LINEAR) => OTHER_SERVER ; "the_binding_outlasts_an_unchanged_header")]
    #[test_case(None, Some(LINEAR), Some(OTHER_SERVER) => LINEAR ; "a_changed_header_moves_the_binding")]
    #[test_case(None, Some(LINEAR), None => LINEAR ; "a_header_naming_a_server_it_did_not_moves_it")]
    #[test_case(None, None, None => OTHER_SERVER ; "the_binding_outlasts_no_header")]
    fn an_mcp_role_keeps_its_server_until_the_user_or_the_header_moves_it(
        chosen: Option<&str>,
        header: Option<&str>,
        named_then: Option<&str>,
    ) -> String {
        let role = McpRole {
            server: header.map(str::to_owned),
            ..mcp_role(&[LIST])
        };
        let mut before = mcp_bound(&[LIST]);
        before.connection = OTHER_SERVER.to_owned();
        let chosen = chosen.map(str::to_owned);
        mcp_server_for(&role, Some(&before), named_then, chosen.as_ref())
    }

    #[test]
    fn a_missing_mcp_server_says_where_to_add_it() {
        let error = mcp_planned(
            &mcp_role(&[LIST]),
            None,
            AUTHORITY,
            true,
            Some(MISSING_SERVER),
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains(MCP_PAGE_ADVICE), "{error}");
    }

    #[test]
    fn a_dropped_role_is_listed() {
        let plan = plan(
            &[],
            &[bound(FIRST, JIRA, &[])],
            &[connection(FIRST, JIRA)],
            &BTreeMap::new(),
            REVISION,
        )
        .unwrap();
        assert_eq!(plan.lines, [format!("- connection {ROLE}")]);
        assert!(!plan.widens);
    }
}
