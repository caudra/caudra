//! Which of the user's connections each role of a revision is bound to, and what the binding
//! grants. A publish keeps a role's connection while its service is unchanged, binds a new role
//! to the one connection of its service, and asks the caller to choose when there are several.
//!
//! Each messaging name `meta.uses.sessions.message` lists is bound the same way, as a role named
//! for it, to the id of the session that held the name when the user approved it. A handler's
//! message goes to that session only, so a session that takes the name later gets nothing.

use std::collections::BTreeMap;

use caudra_storage::apps::AppBinding;

use crate::meta::{Role, Uses};

/// The Integrations page of the user docs, where a connection is made.
pub const INTEGRATIONS_DOCS: &str = "https://caudra.ai/docs/integrations/";
/// The service of a binding that names the session a messaging name is bound to.
pub const SESSION_SERVICE: &str = "session";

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
                    && !plan.bindings.iter().any(|kept| kept.role == binding.role)
            })
            .map(|binding| format!("- connection {}", binding.role)),
    );
    Ok(plan)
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

/// Every role bound to a connection named after it, its declared writes granted, and every
/// messaging name to a session named after it: for fixture tests, whose host scripts each role
/// and delivers no message, and trials, whose host refuses every connection call.
pub(crate) fn stand_ins(uses: &Uses) -> Vec<AppBinding> {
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
