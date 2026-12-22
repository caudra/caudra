use std::collections::BTreeSet;
use std::process::ExitCode;

use caudra_config::LinkService;
use caudra_serve::{
    LimitsChange, LinkStore, NodeError, change_limits, hub_lines, hub_status, limit_lines,
    manage_hub, own_node_id, pair_hub, remove_hub, reset_key, reset_key_preview,
};
use caudra_storage::StateDir;
use color_eyre::Result;
use color_eyre::eyre::Context;
use serde_json::json;

use super::mobile::confirm;
use super::{Finish, HeldToExit, node};
use crate::cli::{Cli, LinkAction};

const RESET_KEY_QUESTION: &str = "Make a new link key?";
const SERVE_HINT: &str = "Run caudra node to serve it.";
const NODE_ID_FIELD: &str = "node_id";

/// `caudra link`: pairs with the hub `url` names, managed by it with
/// `manage` unless another hub manages this machine, then with `serve`
/// serves the paired hubs as `caudra node` does. Otherwise runs `action` on
/// the hubs this machine paired with, listing them without either.
pub fn run(
    action: Option<LinkAction>,
    url: Option<String>,
    label: Option<&str>,
    manage: bool,
    serve: Option<(&Cli, &mut HeldToExit)>,
) -> Result<Finish> {
    let storage = StateDir::resolve().context("resolve data directory")?;
    if let Some(LinkAction::Whoami { json }) = action {
        return Ok(finish(node_id_line(&storage, json)).into());
    }
    let store = match LinkStore::open(storage.persistent_path()) {
        Ok(store) => store,
        Err(refused) => return Ok(failed(&refused.into()).into()),
    };
    let printed = match (action, url) {
        (Some(LinkAction::List), _) | (None, None) => hub_lines(&store),
        (Some(LinkAction::Whoami { json }), _) => node_id_line(&storage, json),
        (Some(LinkAction::Status { hub }), _) => hub_status(&store, hub.as_deref()),
        (Some(LinkAction::Remove { hub }), _) => remove_hub(&store, &hub),
        (Some(LinkAction::Manage { hub, .. }), _) => manage_hub(&store, hub.as_deref()),
        (Some(LinkAction::ResetKey { yes }), _) => {
            drop(store);
            return reset(&storage, yes).map(Finish::from);
        }
        (
            Some(LinkAction::Limits {
                roots,
                allow_new_sessions,
                max_permission_mode,
                services,
                no_services,
                reset,
            }),
            _,
        ) => {
            let change = LimitsChange {
                reset,
                roots: (!roots.is_empty()).then_some(roots),
                allow_new_sessions,
                max_permission_mode,
                services: services_change(services, no_services),
            };
            if change.changes_nothing() {
                limit_lines(&store)
            } else {
                change_limits(&store, change)
            }
        }
        (None, Some(url)) => {
            let paired = pair_hub(&store, &url, label, manage);
            drop(store);
            return pair(paired, serve);
        }
    };
    Ok(finish(printed).into())
}

/// Tells how pairing went, then once paired, serves the paired hubs with
/// `serve`, or says how to.
fn pair(
    paired: Result<String, NodeError>,
    serve: Option<(&Cli, &mut HeldToExit)>,
) -> Result<Finish> {
    let paired = match paired {
        Ok(paired) => paired,
        Err(error) => return Ok(failed(&error).into()),
    };
    let Some((cli, held)) = serve else {
        println!("{paired} {SERVE_HINT}");
        return Ok(ExitCode::SUCCESS.into());
    };
    println!("{paired}");
    node::run(Vec::new(), Vec::new(), None, None, Vec::new(), cli, held)
}

/// Prints what a link command answered, or why it failed, and exits so.
fn finish(printed: Result<String, NodeError>) -> ExitCode {
    match printed {
        Ok(printed) => {
            println!("{printed}");
            ExitCode::SUCCESS
        }
        Err(error) => failed(&error),
    }
}

/// `caudra link reset-key`: tells what a new key changes, and once
/// confirmed, makes it. The link store must be closed, as it holds the key
/// this replaces.
fn reset(storage: &StateDir, yes: bool) -> Result<ExitCode> {
    match reset_key_preview(storage) {
        Ok(preview) => eprintln!("{preview}"),
        Err(error) => return Ok(failed(&error)),
    }
    if !confirm(yes, RESET_KEY_QUESTION)? {
        return Ok(ExitCode::FAILURE);
    }
    Ok(finish(reset_key(storage)))
}

/// What `caudra link whoami` prints: this machine's node id, as `{"node_id":
/// ...}` with `json`. Runs before the link store opens, which makes a key.
fn node_id_line(storage: &StateDir, json: bool) -> Result<String, NodeError> {
    let id = own_node_id(storage)?;
    Ok(if json {
        json!({ NODE_ID_FIELD: id }).to_string()
    } else {
        id
    })
}

/// Says why a link command could not run, and fails it.
pub(super) fn failed(error: &NodeError) -> ExitCode {
    eprintln!("{error}");
    ExitCode::FAILURE
}

/// The services `caudra link limits` sets: those named, none with `none`,
/// and no change when it names neither.
fn services_change(named: Vec<LinkService>, none: bool) -> Option<BTreeSet<LinkService>> {
    (none || !named.is_empty()).then(|| named.into_iter().collect())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use caudra_config::LinkService;
    use clap::Parser;
    use test_case::test_case;

    use super::services_change;
    use crate::cli::{Cli, Command, LinkAction};

    #[test_case(&[], None ; "unchanged")]
    #[test_case(&["--no-services"], Some(BTreeSet::new()) ; "none")]
    #[test_case(&["--service", "mail"], Some(BTreeSet::from([LinkService::Mail])) ; "named")]
    fn link_limits_set_the_services_named(flags: &[&str], expected: Option<BTreeSet<LinkService>>) {
        let args = ["caudra", "link", "limits"].iter().chain(flags);
        let Some(Command::Link {
            action:
                Some(LinkAction::Limits {
                    services,
                    no_services,
                    ..
                }),
            ..
        }) = Cli::try_parse_from(args).unwrap().command
        else {
            panic!("{flags:?}");
        };

        assert_eq!(services_change(services, no_services), expected);
    }

    #[test]
    fn link_limits_take_no_services_or_named_ones() {
        let args = [
            "caudra",
            "link",
            "limits",
            "--no-services",
            "--service",
            "mail",
        ];

        assert!(Cli::try_parse_from(args).is_err());
    }
}
