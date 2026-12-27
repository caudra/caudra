use std::time::Duration;

use caudra_agent::tools::native::computer::wire::AgentRequest;
use caudra_computer::backend::Size;
use caudra_computer::registry::{
    Computers, DraftRequest, LifecycleView, LinkedRequest, TEMPLATE_PROTOCOL, TemplateAction,
    TemplateResult, TemplateView,
};
use caudra_storage::auth::now_millis;
use caudra_storage::computers::{ComputerKind, SystemId, TemplateSource};
use caudra_storage::id::ComputerId;
use color_eyre::Result;
use color_eyre::eyre::{Context, bail};
use indicatif::{HumanBytes, HumanDuration};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::local::{ListRow, computer_command};
use crate::cli::{ComputerAction, TemplateCommand, TemplateSize};

pub(super) const RESET: &str = "A linked computer loses all changes outside /home when it stops. Each start uses a fresh system.";
const DRAFT: &str = "Starting the draft invalidates unpublished candidates. Changes stay private until you publish.";
const DELETE_HOME: &str = "Removing this computer also deletes its private /home.";
const UNREADABLE: &str = "the machine returned an unexpected template reply";
const UNSUPPORTED: &str = "This machine does not support templates.";
const DETACHED: &str = "detached mirror: its home machine no longer sends versions. Make it independent to edit it here.";
const PROTOCOL: &str = "protocol";

pub(super) fn warn(action: &ComputerAction, kind: ComputerKind) {
    match (action, kind) {
        (ComputerAction::Start { .. }, ComputerKind::Draft) => eprintln!("{DRAFT}"),
        (
            ComputerAction::Rm { .. },
            ComputerKind::Linked | ComputerKind::Draft | ComputerKind::Disposable,
        ) => eprintln!("{DELETE_HOME}"),
        (ComputerAction::Start { .. } | ComputerAction::Stop { .. }, ComputerKind::Linked) => {
            eprintln!("{RESET}");
        }
        _ => {}
    }
}

pub(super) fn system(id: ComputerId, lifecycle: &LifecycleView) -> String {
    let mut text = match lifecycle.kind {
        ComputerKind::Independent => return lifecycle.kind.to_string(),
        ComputerKind::Draft => format!("draft {id}"),
        ComputerKind::Linked => {
            let policy = lifecycle
                .pinned
                .map_or_else(|| "following".to_owned(), |v| format!("pinned v{v}"));
            let source = lifecycle
                .template
                .map_or_else(String::new, |template| format!(", template {template}"));
            format!(
                "linked {id}, revision {}{source}, {policy}",
                lifecycle.revision
            )
        }
        ComputerKind::Disposable => match lifecycle.deadline_ms {
            Some(deadline) => {
                let remaining = Duration::from_millis(deadline.saturating_sub(now_millis()));
                format!("disposable, {} left", HumanDuration(remaining))
            }
            None => lifecycle.kind.to_string(),
        },
    };
    if let Some(system) = lifecycle.system {
        text.push_str(&format!(", system {system}"));
    }
    if let Some(pending) = lifecycle.pending {
        text.push_str(&format!(", {pending} pending"));
    }
    text
}

enum Request {
    Bases,
    Action(TemplateAction),
}

impl From<&TemplateSize> for Size {
    fn from(size: &TemplateSize) -> Self {
        Self {
            cpus: size.cpus,
            memory_mib: size.memory_mib,
            disk_gib: size.disk_gib,
        }
    }
}

fn request(command: &TemplateCommand) -> Result<Request> {
    Ok(Request::Action(match command {
        TemplateCommand::Copy { .. } | TemplateCommand::Mirrors { .. } => unreachable!(),
        TemplateCommand::Bases => return Ok(Request::Bases),
        TemplateCommand::List => TemplateAction::List,
        TemplateCommand::Draft {
            name,
            image,
            digest,
            size,
        } => TemplateAction::Draft(DraftRequest {
            name: name.clone(),
            image: image.clone(),
            digest: digest.clone(),
            size: size.into(),
            home_gib: size.home_gib,
        }),
        TemplateCommand::Link {
            name,
            template,
            version,
            pin,
            size,
        } => TemplateAction::Link(LinkedRequest {
            name: name.clone(),
            template: *template,
            version: *version,
            follow: !pin,
            firewall: None,
            size: size.into(),
            home_gib: size.home_gib,
            space: None,
        }),
        TemplateCommand::Seal(target) => TemplateAction::Seal {
            template: target.template,
            revision: target.revision,
        },
        TemplateCommand::Preview(candidate) => TemplateAction::Preview {
            template: candidate.target.template,
            revision: candidate.target.revision,
            system: serde_json::from_value(candidate.system.into())?,
        },
        TemplateCommand::Publish {
            candidate, notes, ..
        } => TemplateAction::Publish {
            template: candidate.target.template,
            revision: candidate.target.revision,
            system: serde_json::from_value(candidate.system.into())?,
            notes: notes.clone(),
        },
        TemplateCommand::Revert { target, version } => TemplateAction::Revert {
            template: target.template,
            revision: target.revision,
            version: *version,
        },
        TemplateCommand::Retire(candidate) => TemplateAction::Retire {
            template: candidate.target.template,
            revision: candidate.target.revision,
            system: serde_json::from_value(candidate.system.into())?,
        },
        TemplateCommand::Pin { target, version } => TemplateAction::Pin {
            id: target.id,
            revision: target.revision,
            version: Some(*version),
        },
        TemplateCommand::Follow(target) => TemplateAction::Pin {
            id: target.id,
            revision: target.revision,
            version: None,
        },
        TemplateCommand::MakeIndependent(target) => TemplateAction::MakeIndependent {
            template: target.template,
            revision: target.revision,
        },
    }))
}

pub(super) fn linked(command: &TemplateCommand) -> Result<AgentRequest> {
    Ok(match request(command)? {
        Request::Bases => AgentRequest::Images,
        Request::Action(action) => {
            let mut request = serde_json::to_value(action)?;
            request[PROTOCOL] = TEMPLATE_PROTOCOL.into();
            AgentRequest::Templates { request }
        }
    })
}

#[derive(Serialize, Deserialize)]
struct Base {
    id: String,
    local_digest: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum Reply {
    Bases(Vec<Base>),
    List {
        protocol: u32,
        supported: bool,
        templates: Vec<TemplateView>,
    },
    Computer {
        computer: Value,
    },
    System {
        system: SystemId,
    },
    Version {
        version: u32,
    },
    Revision {
        revision: u64,
    },
}

pub(super) fn print_linked(
    command: &TemplateCommand,
    answer: Value,
    json: bool,
    node: &str,
) -> Result<()> {
    serde_json::from_value::<Reply>(answer)
        .context(UNREADABLE)?
        .print(command, json, Some(node))
}

pub(super) async fn local(
    computers: &Computers,
    command: &TemplateCommand,
    json: bool,
) -> Result<()> {
    let reply = match request(command)? {
        Request::Bases => {
            let mut bases = Vec::new();
            for image in computers.catalog().images() {
                bases.push(Base {
                    id: image.id.clone(),
                    local_digest: computers.template_digest(image).await,
                });
            }
            Reply::Bases(bases)
        }
        Request::Action(action) => match computers.template_action(action).await? {
            TemplateResult::List(templates) => Reply::List {
                protocol: TEMPLATE_PROTOCOL,
                supported: computers.supports_templates(),
                templates,
            },
            TemplateResult::Computer(computer) => Reply::Computer {
                computer: serde_json::to_value(ListRow::from(computer.as_ref()))?,
            },
            TemplateResult::System(system) => Reply::System { system },
            TemplateResult::Version(version) => Reply::Version { version },
            TemplateResult::Revision(revision) => Reply::Revision { revision },
        },
    };
    reply.print(command, json, None)
}

#[derive(Deserialize)]
struct Created {
    id: ComputerId,
    name: String,
    lifecycle: LifecycleView,
}

impl Reply {
    fn print(mut self, command: &TemplateCommand, json: bool, node: Option<&str>) -> Result<()> {
        if let Self::Bases(bases) = &mut self {
            bases.retain(|base| base.local_digest.is_some());
        }
        if matches!(command, TemplateCommand::List)
            && !matches!(
                self,
                Self::List {
                    protocol: TEMPLATE_PROTOCOL,
                    ..
                }
            )
        {
            bail!(UNREADABLE);
        }
        if json {
            println!("{}", serde_json::to_string(&self)?);
            return Ok(());
        }
        let cli = computer_command(node);
        match (command, self) {
            (TemplateCommand::Bases, Self::Bases(bases)) => {
                if bases.is_empty() {
                    println!(
                        "No local template bases. Check support with `{cli} template list`, then load a trusted dev-ubuntu or desktop-ubuntu image on that machine."
                    );
                }
                for base in bases {
                    println!("{}  {}", base.id, base.local_digest.unwrap_or_default());
                }
            }
            (
                TemplateCommand::List,
                Self::List {
                    supported,
                    templates,
                    ..
                },
            ) => {
                if !supported {
                    println!("{UNSUPPORTED}");
                } else if templates.is_empty() {
                    println!("No templates yet. Start with `{cli} template bases`.");
                }
                for view in templates {
                    print_template(view);
                }
            }
            (_, Self::Computer { computer }) => {
                let Created {
                    id,
                    name,
                    lifecycle,
                } = serde_json::from_value(computer).context(UNREADABLE)?;
                println!("Started {name} offline: {}.", system(id, &lifecycle));
                match command {
                    TemplateCommand::Draft { .. } => println!(
                        "Edit {name} with `{cli} exec {name} -- sudo -n COMMAND`. Stop it before sealing. Changes stay private until you publish."
                    ),
                    TemplateCommand::Preview(_) => println!(
                        "This preview has a temporary /home. Discard it with `{cli} rm --stop {name}`."
                    ),
                    TemplateCommand::Link { .. } => println!("{RESET}"),
                    _ => bail!(UNREADABLE),
                }
            }
            (TemplateCommand::Seal(_), Self::System { system }) => {
                println!("Sealed system {system} without /home. Preview it before publishing.")
            }
            (TemplateCommand::Publish { .. }, Self::Version { version }) => println!(
                "Published version {version}. Followers switch on their next start. Pinned computers keep their version."
            ),
            (TemplateCommand::Revert { version, .. }, Self::Revision { revision }) => println!(
                "Template revision {revision}. Followers switch to version {version} on their next start. Their homes stay unchanged."
            ),
            (TemplateCommand::Retire(target), Self::Revision { revision }) => println!(
                "Retired system {}. Template revision {revision}.",
                target.system
            ),
            (TemplateCommand::Pin { version, .. }, Self::Revision { revision }) => println!(
                "Computer revision {revision}. Pinned to version {version} on the next start. {RESET}"
            ),
            (TemplateCommand::Follow(_), Self::Revision { revision }) => println!(
                "Computer revision {revision}. Following the template on the next start. {RESET}"
            ),
            (TemplateCommand::MakeIndependent(_), Self::Revision { revision }) => println!(
                "Template revision {revision}. The template is your own now. Its draft runs offline from its newest version: edit it, then seal and publish."
            ),
            _ => bail!(UNREADABLE),
        }
        Ok(())
    }
}

/// Where the versions of template `name` come from, unless they are made on this machine.
fn source_text(name: &str, source: &TemplateSource) -> Option<String> {
    match source {
        TemplateSource::Local => None,
        TemplateSource::Mirror {
            home_node,
            home_label,
            ..
        } => {
            let home = if home_label.is_empty() {
                home_node
            } else {
                home_label
            };
            Some(format!("mirror of {name} on {home}"))
        }
        TemplateSource::Detached => Some(DETACHED.to_owned()),
    }
}

fn print_template(view: TemplateView) {
    let template = view.template;
    let current = template
        .current
        .map_or_else(|| "unpublished".to_owned(), |v| format!("current v{v}"));
    println!(
        "{}  {}  revision {}  {current}",
        template.name, template.id, template.revision
    );
    if let Some(source) = source_text(&template.name, &template.source) {
        println!("  {source}");
    }
    for system in view.systems {
        let version = system
            .version
            .map_or_else(String::new, |v| format!("  v{v}"));
        println!(
            "  system {}  {}{version}  {} capacity",
            system.id,
            system.state,
            HumanBytes(system.size_bytes)
        );
        if !system.notes.is_empty() {
            println!("    {}", system.notes.escape_debug());
        }
        for reference in system.references {
            println!("    {}", reference.escape_debug());
        }
    }
}

#[cfg(test)]
mod tests {
    use caudra_computer::registry::TEMPLATE_PROTOCOL;
    use caudra_storage::computers::TemplateSource;
    use caudra_storage::id::ComputerId;
    use serde_json::{Value, json};
    use test_case::test_case;

    use super::{DETACHED, UNREADABLE, print_linked, source_text};
    use crate::cli::TemplateCommand;

    const NODE: &str = "4b1d-9c2e";
    const TEMPLATE: &str = "tpl";
    const HUB: &str = "hub";

    #[test_case(TemplateSource::Local, None ; "local")]
    #[test_case(mirror(HUB), Some(format!("mirror of {TEMPLATE} on {HUB}")) ; "mirror")]
    #[test_case(mirror(""), Some(format!("mirror of {TEMPLATE} on {NODE}")) ; "mirror_without_a_label")]
    #[test_case(TemplateSource::Detached, Some(DETACHED.to_owned()) ; "detached")]
    fn a_template_list_says_where_versions_come_from(source: TemplateSource, text: Option<String>) {
        assert_eq!(source_text(TEMPLATE, &source), text);
    }

    fn mirror(label: &str) -> TemplateSource {
        TemplateSource::Mirror {
            home_node: NODE.to_owned(),
            home_template_id: ComputerId::generate(),
            home_label: label.to_owned(),
        }
    }

    #[test_case(json!([]); "unversioned_list")]
    #[test_case(json!({"protocol": TEMPLATE_PROTOCOL + 1, "supported": true, "templates": []}); "different_protocol")]
    fn a_template_list_requires_a_matching_protocol_even_in_json_mode(answer: Value) {
        let error = print_linked(&TemplateCommand::List, answer, true, NODE).unwrap_err();
        assert_eq!(error.to_string(), UNREADABLE);
    }
}
