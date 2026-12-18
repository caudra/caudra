use agent_client_protocol_schema::v1::{
    PermissionOption, PermissionOptionId, PermissionOptionKind, RequestPermissionOutcome,
};
use caudra_agent::permissions::{
    PermissionAnswer, PermissionLifetime, PermissionRequest, StructuredPermissionEffect,
};

const ALLOW_ONCE_ID: &str = "allow_once";
const ALLOW_ALWAYS_ID: &str = "allow_always";
const REJECT_ONCE_ID: &str = "reject_once";
const REJECT_ALWAYS_ID: &str = "reject_always";
const ALLOW_ONCE: &str = "Allow once";
/// Starts the ID of an option that picks one of the request's own options for one lifetime, as
/// `allow:<lifetime>:<option>`.
const OPTION_PREFIX: &str = "allow:";
const OPTION_SEPARATOR: char = ':';
/// The lifetimes a computer's options are offered for, each where the grant allows it, as the
/// terminal UI and the web offer them.
const COMPUTER_LIFETIMES: [PermissionLifetime; 4] = [
    PermissionLifetime::Once,
    PermissionLifetime::Conversation,
    PermissionLifetime::Project,
    PermissionLifetime::Global,
];

pub fn permission_options() -> Vec<PermissionOption> {
    let mut options = vec![
        PermissionOption::new(
            PermissionOptionId::from(ALLOW_ONCE_ID),
            ALLOW_ONCE,
            PermissionOptionKind::AllowOnce,
        ),
        PermissionOption::new(
            PermissionOptionId::from(ALLOW_ALWAYS_ID),
            "Allow exact call for conversation",
            PermissionOptionKind::AllowAlways,
        ),
    ];
    options.extend(reject_options());
    options
}

fn reject_options() -> [PermissionOption; 2] {
    [
        PermissionOption::new(
            PermissionOptionId::from(REJECT_ONCE_ID),
            "Reject once",
            PermissionOptionKind::RejectOnce,
        ),
        PermissionOption::new(
            PermissionOptionId::from(REJECT_ALWAYS_ID),
            "Reject exact call for project",
            PermissionOptionKind::RejectAlways,
        ),
    ]
}

/// The options a call in a computer offers: each of the request's own grants for each lifetime
/// it allows, so a client can remember a command pattern or every such call in that computer
/// and not only the exact call. A grant that asks the user to type a confirmation is left out,
/// since a client has no way to ask for one.
pub fn computer_options(request: &PermissionRequest) -> Vec<PermissionOption> {
    let mut options: Vec<PermissionOption> = request
        .options
        .iter()
        .filter(|option| {
            option.rule.effect == StructuredPermissionEffect::Allow && option.confirmation.is_none()
        })
        .flat_map(|option| {
            COMPUTER_LIFETIMES
                .iter()
                .filter(|lifetime| option.allowed_lifetimes.contains(lifetime))
                .map(move |lifetime| {
                    let (name, kind) = match lifetime {
                        PermissionLifetime::Once => {
                            (ALLOW_ONCE.to_owned(), PermissionOptionKind::AllowOnce)
                        }
                        PermissionLifetime::Conversation => (
                            format!("Allow {} this session", option.label),
                            PermissionOptionKind::AllowAlways,
                        ),
                        PermissionLifetime::Project => (
                            format!("Always allow {} in this project", option.label),
                            PermissionOptionKind::AllowAlways,
                        ),
                        PermissionLifetime::Global => (
                            format!("Always allow {} in every project", option.label),
                            PermissionOptionKind::AllowAlways,
                        ),
                    };
                    PermissionOption::new(
                        PermissionOptionId::from(format!(
                            "{OPTION_PREFIX}{}{OPTION_SEPARATOR}{}",
                            lifetime_id(lifetime),
                            option.id
                        )),
                        name,
                        kind,
                    )
                })
        })
        .collect();
    options.extend(reject_options());
    options
}

fn lifetime_id(lifetime: &PermissionLifetime) -> &'static str {
    match lifetime {
        PermissionLifetime::Once => "once",
        PermissionLifetime::Conversation => "conversation",
        PermissionLifetime::Project => "project",
        PermissionLifetime::Global => "global",
    }
}

/// The request's option and lifetime an `allow:<lifetime>:<option>` ID picks.
fn picked_option(option_id: &str) -> Option<PermissionAnswer> {
    let (lifetime, option_id) = option_id
        .strip_prefix(OPTION_PREFIX)?
        .split_once(OPTION_SEPARATOR)?;
    let lifetime = [
        PermissionLifetime::Once,
        PermissionLifetime::Conversation,
        PermissionLifetime::Project,
        PermissionLifetime::Global,
    ]
    .into_iter()
    .find(|candidate| lifetime_id(candidate) == lifetime)?;
    Some(PermissionAnswer::AllowOption {
        option_id: option_id.to_owned(),
        lifetime,
    })
}

/// Whether picking `option_id` rejects the call.
pub fn rejects(option_id: &str) -> bool {
    matches!(option_id, REJECT_ONCE_ID | REJECT_ALWAYS_ID)
}

/// What `outcome` answers. An `allow:<lifetime>:<option>` pick answers only a request `in_computer`,
/// the one kind offered such picks.
pub fn outcome_to_answer(
    outcome: &RequestPermissionOutcome,
    exact_project_deny: bool,
    in_computer: bool,
) -> PermissionAnswer {
    match outcome {
        RequestPermissionOutcome::Cancelled => PermissionAnswer::Deny,
        RequestPermissionOutcome::Selected(selected) => match selected.option_id.0.as_ref() {
            ALLOW_ONCE_ID => exact_allow(PermissionLifetime::Once),
            ALLOW_ALWAYS_ID => exact_allow(PermissionLifetime::Conversation),
            REJECT_ONCE_ID => PermissionAnswer::Deny,
            REJECT_ALWAYS_ID if exact_project_deny => PermissionAnswer::DenyAlwaysLocal,
            REJECT_ALWAYS_ID => PermissionAnswer::Deny,
            picked if in_computer => picked_option(picked).unwrap_or(PermissionAnswer::Deny),
            _ => PermissionAnswer::Deny,
        },
        _ => PermissionAnswer::Deny,
    }
}

fn exact_allow(lifetime: PermissionLifetime) -> PermissionAnswer {
    PermissionAnswer::AllowOption {
        option_id: "allow_exact".into(),
        lifetime,
    }
}

pub fn exact_project_deny_is_representable(request: &PermissionRequest) -> bool {
    request.options.iter().any(|option| {
        option.id == "deny_exact"
            && option
                .allowed_lifetimes
                .contains(&caudra_agent::permissions::PermissionLifetime::Project)
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::Path;

    use caudra_agent::permissions::{
        COMPUTER_ACTION_ATTRIBUTE, COMPUTER_ATTRIBUTE, COMPUTER_OPTION, ComputerAction,
        NORMALIZED_COMMAND_ATTRIBUTE, PermissionAuthorityProfile, PermissionExecutorKind,
        PermissionResource, PermissionResourceAccess, PermissionResourceKind, PermissionRisk,
        PermissionSubject,
    };
    use caudra_agent::tools::{PermissionIntent, PermissionScopes};
    use caudra_config::ToolKey;
    use serde_json::json;
    use test_case::test_case;

    use super::*;

    const COMMAND: &str = "cargo build --release";
    const COMPUTER_ID: &str = "0f3c9a52";
    const PLACE: &str =
        "In computer `web-test` (desktop-ubuntu · isolated VM · network: public · no host folders)";
    const COMPUTER_TOOL: &str = "computer";
    const PROJECT: &str = "/project";
    const OWNER: &str = "caudra";
    const FILE_RESOURCE: &str = "computer_file";
    const DESKTOP_RESOURCE: &str = "computer_desktop";

    fn computer_request() -> PermissionRequest {
        computer_request_asked(false)
    }

    /// A command in a computer, `every_time` when nothing may cover it but this call's answer.
    fn computer_request_asked(every_time: bool) -> PermissionRequest {
        computer_call(
            ComputerAction::Exec,
            PermissionResourceKind::Command,
            PermissionResourceAccess::Execute,
            every_time,
        )
    }

    /// A call that does `action` in a computer, on a resource of `kind`.
    fn computer_call(
        action: ComputerAction,
        kind: PermissionResourceKind,
        access: PermissionResourceAccess,
        every_time: bool,
    ) -> PermissionRequest {
        let resource = PermissionResource {
            kind,
            value: COMMAND.into(),
            access: Some(access),
            protected: every_time,
            requires_prompt: every_time,
            attributes: BTreeMap::from([
                (COMPUTER_ATTRIBUTE.into(), COMPUTER_ID.into()),
                (COMPUTER_ACTION_ATTRIBUTE.into(), action.as_str().into()),
                (NORMALIZED_COMMAND_ATTRIBUTE.into(), COMMAND.into()),
            ]),
        };
        let intent = PermissionIntent::new(
            PermissionScopes::single(COMMAND.into()),
            vec![resource],
            PermissionRisk::High,
        )
        .with_authority(PermissionAuthorityProfile::Shell)
        .with_place(PLACE.into());
        PermissionRequest::from_intent_with_identity(
            COMPUTER_TOOL.into(),
            ToolKey::native(COMPUTER_TOOL),
            &intent,
            json!({"command": COMMAND}),
            Path::new(PROJECT),
            PermissionSubject::Native {
                owner: OWNER.into(),
                contract: COMPUTER_TOOL.into(),
            },
            PermissionExecutorKind::Native,
        )
    }

    fn selected(option_id: &str) -> RequestPermissionOutcome {
        serde_json::from_value(json!({"outcome": "selected", "optionId": option_id})).unwrap()
    }

    /// Every command in the computer asks the user to type a confirmation, which a client cannot
    /// ask for, so it is never offered.
    #[test_case(false, &["allow:once:allow_exact", "allow:conversation:allow_command_patterns", REJECT_ONCE_ID, REJECT_ALWAYS_ID] ; "a_command")]
    #[test_case(true, &["allow:once:allow_exact", REJECT_ONCE_ID, REJECT_ALWAYS_ID] ; "a_command_asked_every_time")]
    fn a_computer_call_offers_each_grant_for_each_lifetime_it_allows(
        every_time: bool,
        expected: &[&str],
    ) {
        let request = computer_request_asked(every_time);

        let ids: Vec<String> = computer_options(&request)
            .into_iter()
            .map(|option| option.option_id.0.to_string())
            .collect();

        assert!(request.in_computer());
        assert_eq!(
            request
                .options
                .iter()
                .any(|option| option.id == COMPUTER_OPTION),
            !every_time
        );
        assert_eq!(ids, expected);
    }

    /// A grant of every such call in the computer is offered for each lifetime the terminal UI
    /// offers it for: desktop input for the session at most.
    #[test_case(ComputerAction::Write, PermissionResourceKind::Custom { name: FILE_RESOURCE.into() }, PermissionResourceAccess::Write, &["allow:once:allow_exact", "allow:conversation:allow_in_computer", "allow:project:allow_in_computer", "allow:global:allow_in_computer", REJECT_ONCE_ID, REJECT_ALWAYS_ID] ; "a_file_write")]
    #[test_case(ComputerAction::Gui, PermissionResourceKind::Custom { name: DESKTOP_RESOURCE.into() }, PermissionResourceAccess::Write, &["allow:once:allow_exact", "allow:conversation:allow_in_computer", REJECT_ONCE_ID, REJECT_ALWAYS_ID] ; "desktop_input")]
    fn a_computer_grant_is_offered_for_every_lifetime_it_allows(
        action: ComputerAction,
        kind: PermissionResourceKind,
        access: PermissionResourceAccess,
        expected: &[&str],
    ) {
        let request = computer_call(action, kind, access, false);

        let ids: Vec<String> = computer_options(&request)
            .into_iter()
            .map(|option| option.option_id.0.to_string())
            .collect();

        assert_eq!(ids, expected);
    }

    #[test_case(true, true ; "in_a_computer")]
    #[test_case(false, false ; "on_this_machine")]
    fn a_pick_of_a_grant_answers_only_a_call_in_a_computer(in_computer: bool, allowed: bool) {
        let answer = outcome_to_answer(&selected("allow:once:allow_exact"), false, in_computer);

        assert_eq!(answer != PermissionAnswer::Deny, allowed, "{answer:?}");
    }

    #[test]
    fn each_computer_option_answers_with_its_grant_and_lifetime() {
        let request = computer_request();

        for option in computer_options(&request) {
            let id = option.option_id.0.to_string();
            let answer = outcome_to_answer(&selected(&id), false, true);
            if rejects(&id) {
                assert_eq!(answer, PermissionAnswer::Deny);
                continue;
            }
            let PermissionAnswer::AllowOption {
                option_id,
                lifetime,
            } = answer
            else {
                panic!("{id} answered {answer:?}");
            };
            let offered = request
                .options
                .iter()
                .find(|offered| offered.id == option_id)
                .unwrap();
            assert!(offered.allowed_lifetimes.contains(&lifetime), "{id}");
        }
    }

    #[test_case("allow:forever:allow_exact" ; "an_unknown_lifetime")]
    #[test_case("allow:once" ; "no_option")]
    #[test_case("pick:once:allow_exact" ; "another_prefix")]
    fn a_malformed_option_rejects(option_id: &str) {
        assert_eq!(
            outcome_to_answer(&selected(option_id), false, true),
            PermissionAnswer::Deny
        );
    }

    #[test_case(vec!["cargo test".into()] ; "exact_scope")]
    #[test_case(vec!["cargo *".into()] ; "broad_command_scope")]
    #[test_case(vec!["/project/src/**".into()] ; "broad_path_scope")]
    #[test_case(Vec::new() ; "missing_scope")]
    fn reject_always_uses_the_host_generated_exact_option(scopes: Vec<String>) {
        let request = PermissionRequest::from_legacy(
            "request-id".into(),
            ToolKey::native("bash"),
            scopes,
            json!({"command": "cargo test"}),
            Path::new("/project"),
            false,
        );

        assert!(exact_project_deny_is_representable(&request));
    }
}
