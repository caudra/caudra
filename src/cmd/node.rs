#[cfg(unix)]
mod keys;

use std::env;
use std::fs;
use std::io::{self, IsTerminal};
use std::path::{self, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration, Instant};

use caudra_agent::worktree::Backend;
#[cfg(unix)]
use caudra_serve::TerminalHolders;
#[cfg(target_os = "linux")]
use caudra_serve::{ComputerAsk, ask_from_computer};
use caudra_serve::{
    HeadlessNode, HostSessions, LimitDefaults, LinkStore, LiveNodePolicy, Look, NodeClaim,
    NodeError, NodeLabel, NodeParts, Projects, Starting, StatusFeed, colour, pair_unless_paired,
    print_line, show_starting, stop_node,
};
#[cfg(unix)]
use caudra_serve::{ServeError, pid_line, restart_node};
use caudra_storage::id::{ComputerId, NodeId, SessionId};
use caudra_storage::{StateDir, hold_instance, paths};
use color_eyre::Result;
#[cfg(not(target_os = "linux"))]
use color_eyre::eyre::bail;
use color_eyre::eyre::{Context, OptionExt};

use super::acp::{self, Served, ServedGuards};
#[cfg(unix)]
use super::held_terminals::{self, Stop};
use super::link::failed;
use super::mobile::confirm;
use super::restart::Relaunch;
use super::serve::{SharedHost, told_to};
use super::service::{self, Invocation};
use super::{Finish, HeldToExit};
use crate::cli::Cli;
use crate::setup;

/// A hub may start sessions on a `caudra node` unless the link limits say
/// not.
const NODE_ALLOWS_NEW_SESSIONS: bool = true;
const RESTARTING_LINE: &str = "Caudra node stopped, restarting";
#[cfg(unix)]
const NOT_RUNNING: &str = "No Caudra node runs. Start one with caudra node.";
#[cfg(not(unix))]
const NO_RESTART: &str =
    "caudra node restart works only on Unix. Stop the node and start it again.";
/// How long `caudra node restart` waits for the restarted node, and
/// `caudra node install` for a running node to stop. A stop that finishes a
/// worktree change may take longer.
const STOP_BUDGET: Duration = Duration::from_secs(60);
const START_NODE: &str = "Start the node now? Restarting stops any sessions it is running.";
const ROOT_ARG: &str = "--root=";
const HUB_ARG: &str = "--hub=";
const NAME_ARG: &str = "--name=";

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
    forwarding: Vec<(NodeId, ComputerId)>,
    cli: &Cli,
    held: &mut HeldToExit,
) -> Result<Finish> {
    let started = Instant::now();
    let relaunch = Relaunch::of_this_process();
    let storage = StateDir::resolve().context("resolve data directory")?;
    let store = match LinkStore::open(storage.persistent_path()) {
        Ok(store) => store.with_computer_forwarding(forwarding),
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
    let (
        parts,
        ServedGuards {
            ephemeral_root,
            logging,
            library: _library,
        },
    ) = match node_parts(&store, served, roots, hubs, name)? {
        Ok(prepared) => prepared,
        Err(error) => return Ok(failed(&error).into()),
    };
    #[cfg(unix)]
    let holders = TerminalHolders::of_node(&parts.state_dir);
    let node = match HeadlessNode::start(
        store,
        parts,
        claim,
        relaunch
            .as_ref()
            .map(|binary| binary.restarts(None, |_| Ok(()))),
    ) {
        Ok(node) => node,
        Err(error) => return Ok(failed(&error).into()),
    };
    #[cfg(unix)]
    let keys = terminal.then(|| keys::read(node.controls())).flatten();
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

/// Restarts the running node in place and waits for it to publish its
/// record again.
#[cfg(unix)]
pub fn restart() -> Result<ExitCode> {
    let storage = StateDir::resolve().context("resolve data directory")?;
    match restart_node(&storage, STOP_BUDGET) {
        Ok(Some(restarted)) => {
            println!(
                "Caudra node restarted: {} on Caudra {}",
                pid_line(restarted.pid),
                restarted.version
            );
            Ok(ExitCode::SUCCESS)
        }
        Ok(None) => {
            eprintln!("{NOT_RUNNING}");
            Ok(ExitCode::FAILURE)
        }
        Err(NodeError::Serve(ServeError::Refused { said, .. })) if !said.is_empty() => {
            eprintln!("{said}");
            Ok(ExitCode::FAILURE)
        }
        Err(error) => Err(error.into()),
    }
}

#[cfg(not(unix))]
pub fn restart() -> Result<ExitCode> {
    eprintln!("{NO_RESTART}");
    Ok(ExitCode::FAILURE)
}

#[cfg(target_os = "linux")]
pub fn ask(
    prompt: String,
    directory: Option<PathBuf>,
    session: Option<SessionId>,
    model: Option<String>,
    changes: bool,
) -> Result<ExitCode> {
    let finished = ask_from_computer(ComputerAsk {
        session,
        directory,
        model,
        changes,
        prompt,
    })?;
    Ok(if finished {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

#[cfg(not(target_os = "linux"))]
pub fn ask(
    _: String,
    _: Option<PathBuf>,
    _: Option<SessionId>,
    _: Option<String>,
    _: bool,
) -> Result<ExitCode> {
    bail!("caudra node ask works only inside a Linux computer that runs Caudra")
}

/// Installs the login service that runs `caudra node` with `roots`, `hubs`,
/// and `name` in the current directory, and starts it in place of a node
/// that runs now.
pub fn install(
    roots: Vec<PathBuf>,
    hubs: Vec<String>,
    name: Option<NodeLabel>,
    yes: bool,
) -> Result<()> {
    if !confirm(yes, START_NODE)? {
        return Ok(());
    }
    let storage = StateDir::resolve().context("resolve data directory")?;
    let invocation = Invocation::node(
        service_args(&roots, &hubs, name.as_ref())?,
        env::current_dir().context("resolve the current directory")?,
    );
    let service = service::install(&invocation, || Ok(stop_node(&storage, STOP_BUDGET)?))?;
    println!("{}", service.installed_help());
    Ok(())
}

/// The arguments of `caudra node` that start it with `roots`, made
/// absolute, `hubs`, and `name`.
fn service_args(
    roots: &[PathBuf],
    hubs: &[String],
    name: Option<&NodeLabel>,
) -> Result<Vec<String>> {
    let roots = roots.iter().map(|root| {
        let root =
            path::absolute(root).with_context(|| format!("resolve the root {}", root.display()))?;
        let root = root.to_str().ok_or_eyre("a root path is not UTF-8")?;
        Ok(format!("{ROOT_ARG}{root}"))
    });
    let hubs = hubs.iter().map(|hub| Ok(format!("{HUB_ARG}{hub}")));
    let name = name.map(|name| Ok(format!("{NAME_ARG}{}", name.as_str())));
    roots.chain(hubs).chain(name).collect()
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
        computers,
        incognito,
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
    let host = Arc::new(SharedHost::for_hubs(host, policy.clone()).with_incognito(incognito));
    let projects = Projects::new(
        storage.clone(),
        Backend::select(&worktrees, None),
        Arc::clone(&host) as Arc<dyn HostSessions>,
    )
    .browsing(
        browser,
        paths::cache_dir().context("resolve the cache directory")?,
    )
    .with_code_intel(code_intel);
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
        computers,
    };
    Ok(Ok((parts, guards)))
}

#[cfg(all(test, unix))]
pub(super) mod e2e;

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use clap::Parser;

    use super::service_args;
    use crate::cli::{Cli, Command};

    const ROOT: &str = "/srv/my projects";
    const HUB: &str = "-home";
    const NAME: &str = "-build box";
    const NODE_ARGS: [&str; 2] = ["caudra", "node"];
    const NOT_A_NODE_RUN: &str = "the service's arguments did not parse as a caudra node run";

    #[test]
    fn the_service_starts_the_node_with_the_roots_hubs_and_name_given() {
        let args = service_args(
            &[PathBuf::from(ROOT)],
            &[HUB.to_owned()],
            Some(&NAME.parse().unwrap()),
        )
        .unwrap();

        let cli =
            Cli::try_parse_from(NODE_ARGS.map(str::to_owned).into_iter().chain(args)).unwrap();

        let Some(Command::Node {
            action: None,
            roots,
            hubs,
            name: Some(name),
            invitation_file: None,
            ..
        }) = cli.command
        else {
            panic!("{NOT_A_NODE_RUN}");
        };
        assert_eq!(
            (roots, hubs, name.as_str()),
            (vec![PathBuf::from(ROOT)], vec![HUB.to_owned()], NAME)
        );
    }
}
