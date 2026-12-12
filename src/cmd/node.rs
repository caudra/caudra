#[cfg(unix)]
mod keys;

use std::env;
use std::fs;
use std::io::{self, IsTerminal};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Instant;

use caudra_agent::worktree::Backend;
use caudra_config::Feature;
#[cfg(unix)]
use caudra_serve::TerminalHolders;
use caudra_serve::{
    HeadlessNode, HostSessions, LimitDefaults, LinkStore, LiveNodePolicy, Look, NodeClaim,
    NodeError, NodeLabel, NodeParts, Projects, Starting, StatusFeed, colour, pair_unless_paired,
    print_line, show_starting,
};
use caudra_storage::{StateDir, hold_instance, paths};
use color_eyre::Result;
use color_eyre::eyre::Context;

use super::acp::{self, Served, ServedGuards};
#[cfg(unix)]
use super::held_terminals::{self, Stop};
use super::link::failed;
use super::restart::Relaunch;
use super::serve::{SharedHost, told_to};
use super::{Finish, HeldToExit};
use crate::cli::Cli;
use crate::setup;

/// A hub may start sessions on a `caudra node` unless the link limits say
/// not.
const NODE_ALLOWS_NEW_SESSIONS: bool = true;
const RESTARTING_LINE: &str = "Caudra node stopped, restarting";

/// `caudra node`: serves this machine to the hubs it paired with, inside
/// the link limits, until stopped, as `name` to a hub that has no name for
/// it yet. `roots` replace the roots of the machine's own limits. With
/// `invitation_file`, pairs with the hub its URL names first, unless paired
/// with it already. Exits at once, before any dial, when the link storage
/// refuses.
pub fn run(
    roots: Vec<PathBuf>,
    hubs: Vec<String>,
    name: Option<NodeLabel>,
    invitation_file: Option<PathBuf>,
    cli: &Cli,
    held: &mut HeldToExit,
) -> Result<Finish> {
    let started = Instant::now();
    let relaunch = Relaunch::of_this_process();
    let storage = StateDir::resolve().context("resolve data directory")?;
    let store = match LinkStore::open(storage.persistent_path()) {
        Ok(store) => store,
        Err(refused) => return Ok(failed(&refused.into()).into()),
    };
    let claim = match NodeClaim::take(&storage) {
        Ok(claim) => claim,
        Err(error) => return Ok(failed(&error).into()),
    };
    if let Some(file) = invitation_file {
        let url = fs::read_to_string(&file)
            .with_context(|| format!("read the invitation in {}", file.display()))?;
        match pair_unless_paired(&store, url.trim()) {
            Ok(Some(paired)) => print_line(paired),
            Ok(None) => {}
            Err(error) => return Ok(failed(&error).into()),
        }
    }
    let terminal = io::stdout().is_terminal();
    let colour = colour(|name| env::var_os(name));
    if terminal {
        show_starting(colour, Starting::Node);
    }
    let hold = hold_instance(&storage).context("register this Caudra as running")?;
    let served = acp::prepare(None, cli, storage, setup::MODE_NODE, started)?;
    let graphs = cli.startup.features.enabled(Feature::Graphs);
    let (
        parts,
        ServedGuards {
            ephemeral_root,
            logging,
            library: _library,
        },
    ) = match node_parts(&store, served, roots, hubs, name, graphs)? {
        Ok(prepared) => prepared,
        Err(error) => return Ok(failed(&error).into()),
    };
    #[cfg(unix)]
    let holders = TerminalHolders::of_node(&parts.state_dir);
    let node = match HeadlessNode::start(store, parts, claim) {
        Ok(node) => node,
        Err(error) => return Ok(failed(&error).into()),
    };
    #[cfg(unix)]
    let keys = terminal
        .then(|| keys::read(node.controls(relaunch.as_ref().map(Relaunch::restarts))))
        .flatten();
    #[cfg(unix)]
    let reads_keys = keys.is_some();
    #[cfg(not(unix))]
    let reads_keys = false;
    node.show_ready(match terminal {
        true => Look::Styled {
            colour,
            keys: reads_keys,
        },
        false => Look::Plain,
    });
    let cause = node.stop_cause();
    let waited = node.wait();
    #[cfg(unix)]
    drop(keys);
    #[cfg(unix)]
    if let Some(holders) = holders {
        held_terminals::settle(holders.dir(), Stop::of(&cause));
    }
    if let Err(error) = &waited
        && error.sessions_may_run()
    {
        if let Some(root) = ephemeral_root {
            root.leave_behind();
        }
        held.hold((logging, hold));
    }
    if let Some(relaunch) = relaunch.filter(|_| cause.restarts()) {
        if let Err(error) = &waited {
            tracing::warn!(%error, "the node stopped uncleanly; restarting it all the same");
            eprintln!("{error}");
        }
        print_line(RESTARTING_LINE);
        return Ok(Finish::Restart(relaunch.node()));
    }
    Ok(match waited {
        Ok(()) => ExitCode::SUCCESS.into(),
        Err(error) => failed(&error).into(),
    })
}

/// What `caudra node` serves its hubs with, from what `acp::prepare` set up,
/// and the guards to hold while it runs: the host of its sessions, held to
/// the link limits in force, with `roots`, else the current directory, where
/// the machine's own limits name none. Fails inside when the limits do not
/// load.
fn node_parts(
    store: &LinkStore,
    served: Served,
    roots: Vec<PathBuf>,
    hubs: Vec<String>,
    name: Option<NodeLabel>,
    graphs: bool,
) -> Result<Result<(NodeParts, ServedGuards), NodeError>> {
    let Served {
        params,
        storage,
        worktrees,
        guards,
        serve: _,
        browser,
        code_intel,
        link,
        connect: _,
        push: _,
        forks: _,
        peer_host,
        messaging: _,
    } = served;
    let defaults = LimitDefaults {
        allow_new_sessions: NODE_ALLOWS_NEW_SESSIONS,
        replace_roots: !roots.is_empty(),
        roots: if roots.is_empty() {
            vec![env::current_dir().context("resolve the current directory")?]
        } else {
            roots
        },
    };
    let policy = match store.node_policy(&defaults) {
        Ok(policy) => LiveNodePolicy::from(policy),
        Err(error) => return Ok(Err(error)),
    };
    let status = StatusFeed::default();
    let host = caudra_acp::host(params, storage.clone(), Some(told_to(&status)));
    let host = Arc::new(SharedHost::for_hubs(host, policy.clone()));
    let projects = Projects::new(
        storage.clone(),
        Backend::select(&worktrees, None),
        Arc::clone(&host) as Arc<dyn HostSessions>,
    )
    .browsing(
        browser,
        paths::cache_dir().context("resolve the cache directory")?,
    )
    .with_code_intel(code_intel)
    .with_graphs(graphs);
    #[cfg(unix)]
    let projects = projects.holding_terminals(TerminalHolders::of_node(&storage));
    let parts = NodeParts {
        state_dir: storage,
        acp: host,
        projects,
        status,
        policy,
        hubs: if hubs.is_empty() { link.hubs } else { hubs },
        auto_local: link.auto_local,
        label: name,
        peer_host: peer_host.as_deref().cloned(),
        mail_hub: link.mail_hub,
        limits: Some(defaults),
    };
    Ok(Ok((parts, guards)))
}

#[cfg(all(test, unix))]
pub(super) mod e2e;
