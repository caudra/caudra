//! `caudra computer --node`: the computers of a linked machine, reached through the `caudra serve`
//! of this state directory as a session's agent reaches them. Each call returns once done, so a
//! command's output comes back when it ends.

use std::io;
use std::process::ExitCode;

use base64::engine::general_purpose::STANDARD;
use base64::{Engine, encoded_len};
use caudra_agent::tools::native::computer::ComputerReach;
use caudra_agent::tools::native::computer::wire::{
    AgentCall, AgentReply, AgentRequest, ExecReply, MAX_EXEC_TIMEOUT_SECS, MAX_FILE_BYTES,
    PROTOCOL_VERSION,
};
use caudra_computer::catalog::memory_warning;
use caudra_computer::registry::{
    AdminAccess, LifecycleView, RegistryError, TEMPLATE_PROTOCOL, TemplateAction,
};
use caudra_config::computers::ComputerNetwork;
use caudra_config::spaces::CallerSpace;
use caudra_serve::{computer_reach, linked_machine};
use caudra_storage::StateDir;
use caudra_storage::id::ComputerId;
use color_eyre::Result;
use color_eyre::eyre::{Context, bail, eyre};
use futures_lite::future;
use serde::Deserialize;
use serde_json::Value;
use tokio::runtime::Builder;

use super::local::{
    Copy, DESKTOP_UNKNOWN, NO_DESKTOP, TOO_LARGE_TO_COPY, admin_access, admin_text, copy_ends,
    desktop_text, exit_code, guest_target, list_row, print_table, read_upload, running_hint,
    started_text, warn_of_memory, within_copy, write_all, write_download,
};
use super::update::Update;
use super::{firewall, launches, templates};
use crate::cli::{ComputerAction, ComputerNetworkArg};

const NO_SHELL: &str = "`--node` opens no shell on a linked machine. Run commands there with `caudra computer exec --node`, or open a terminal from the Computers page of the web UI";
const NO_KERNEL: &str = "`--node` installs no kernel on a linked machine. Run `caudra computer install-kernel` on that machine";
const NO_IMAGE: &str = "`--node` loads no images on a linked machine. Run `caudra computer image load` on that machine";
const NO_SET: &str = "`--node` changes no computer's size on a linked machine yet. Run `caudra computer set` on that machine, or use Change size on the Computers page of the web UI";
const KILLED: &str = "the command was killed for running too long or writing too much output";
const UNREADABLE: &str = "the linked machine's answer is unreadable";
const DATA_FIELD: &str = "data";
const NAME_FIELD: &str = "name";
const STATE_FIELD: &str = "state";
const IMAGE_FIELD: &str = "image";
const IMAGE_ID_FIELD: &str = "image_id";
const CPUS_FIELD: &str = "cpus";
const MEMORY_FIELD: &str = "memory_mib";
const CAPABILITIES_FIELD: &str = "capabilities";
const RECOMMENDED_MEMORY_FIELD: &str = "recommended_memory_mib";
const DESKTOP_FIELD: &str = "desktop";
const REASON_FIELD: &str = "reason";
const COMPUTER_FIELD: &str = "computer";
const ADMIN_FIELD: &str = "admin";
const PROTOCOL_FIELD: &str = "protocol";

#[derive(Deserialize)]
struct Target {
    id: ComputerId,
    lifecycle: Option<LifecycleView>,
}

/// Runs `action` on linked machine `given`, its name or id, which the hints it prints repeat.
pub(super) fn run(action: ComputerAction, given: String) -> Result<ExitCode> {
    let state_dir = StateDir::resolve().context("resolve state directory")?;
    let node = linked_machine(&state_dir, &given).map_err(|error| eyre!(error))?;
    let reach = computer_reach(state_dir);
    if let ComputerAction::Launch(command) = action {
        let host = launches::Host::Linked(launches::Remote {
            node: &node,
            reach: reach.as_ref(),
        });
        return Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(host.run(command));
    }
    if let ComputerAction::Update {
        names,
        stage_node: None,
        restart_followers,
        json,
        ..
    } = action
    {
        let update = Update::new(names, restart_followers, json);
        return Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(update.linked(&node, reach.as_ref()));
    }
    if let ComputerAction::Admin { name, access } = &action {
        let id = target(reach.as_ref(), &node, name)?.id;
        let asked = call(node, admin_request(id, admin_access(*access))?);
        let answer = match future::block_on(reach.call(asked)) {
            AgentReply::Ok(answer) => answer,
            AgentReply::Error(refusal) => bail!(refusal),
        };
        let admin =
            AdminAccess::deserialize(&answer[COMPUTER_FIELD][ADMIN_FIELD]).context(UNREADABLE)?;
        println!("{}", admin_text(name, admin));
        return Ok(ExitCode::SUCCESS);
    }
    let mut asked = call(node.clone(), request(&action)?);
    if let Some(name) = asked.request.computer()
        && !matches!(asked.request, AgentRequest::Create { .. })
    {
        let target = target(reach.as_ref(), &node, name)?;
        if let Some(lifecycle) = target.lifecycle {
            templates::warn(&action, lifecycle.kind);
            asked.boot = Some(lifecycle.boot);
        }
        asked.computer = Some(target.id.to_string());
    }
    let answer = future::block_on(reach.call(asked));
    let answer = match (answer, &action) {
        (AgentReply::Ok(value), _) => value,
        (AgentReply::Error(refusal), ComputerAction::Rm { name, stop: false })
            if refusal == RegistryError::Running(name.clone()).to_string() =>
        {
            bail!(running_hint(name, Some(&given)))
        }
        (AgentReply::Error(refusal), _) => bail!(refusal),
    };
    match action {
        ComputerAction::Launch(_)
        | ComputerAction::Move(_)
        | ComputerAction::Copy { .. }
        | ComputerAction::Admin { .. }
        | ComputerAction::Sessions { .. }
        | ComputerAction::Update { .. } => {
            unreachable!()
        }
        ComputerAction::Firewall { action, json } => {
            return firewall::print(&action, &answer, json);
        }
        ComputerAction::Template { action, json } => {
            templates::print_linked(&action, answer, json, &given)?
        }
        ComputerAction::List { json } => print_list(&answer, json)?,
        ComputerAction::Create { name, .. } => {
            println!("Created {name}.");
            warn_of_memory(created_memory_warning(&answer));
        }
        ComputerAction::Start { name } => println!("{}", started(&name, &answer)),
        ComputerAction::Stop { name } => println!("Stopped {name}."),
        ComputerAction::Rm { name, .. } => println!("Removed {name}."),
        ComputerAction::Exec { .. } => return exec_ended(answer),
        ComputerAction::Cp {
            source,
            destination,
        } => {
            if let Copy::OutOf { path, to, .. } = copy_ends(source, destination)? {
                let data = answer[DATA_FIELD]
                    .as_str()
                    .ok_or_else(|| eyre!(UNREADABLE))?;
                write_download(&to, &path, decoded(data, &path)?)?;
            }
        }
        ComputerAction::Shell { .. } => bail!(NO_SHELL),
        ComputerAction::InstallKernel { .. } => bail!(NO_KERNEL),
        ComputerAction::Image { .. } => bail!(NO_IMAGE),
        ComputerAction::Set { .. } => bail!(NO_SET),
    }
    Ok(ExitCode::SUCCESS)
}

/// The ID of computer `name` on linked machine `node`, which has to answer.
pub(super) fn computer_id(state: StateDir, node: &str, name: &str) -> Result<ComputerId> {
    Ok(target(computer_reach(state).as_ref(), node, name)?.id)
}

/// Computer `name` on linked machine `node`, as the user sees it.
fn target(reach: &dyn ComputerReach, node: &str, name: &str) -> Result<Target> {
    let get = call(
        node.to_owned(),
        AgentRequest::Get {
            name: name.to_owned(),
        },
    );
    match future::block_on(reach.call(get)) {
        AgentReply::Ok(value) => serde_json::from_value(value).context(UNREADABLE),
        AgentReply::Error(refusal) => bail!(refusal),
    }
}

/// Sets the administrator access of computer `id`. Machines that predate the setting refuse it.
fn admin_request(id: ComputerId, admin: AdminAccess) -> Result<AgentRequest> {
    let mut request = serde_json::to_value(TemplateAction::Admin { id, admin })?;
    request[PROTOCOL_FIELD] = TEMPLATE_PROTOCOL.into();
    Ok(AgentRequest::Templates { request })
}

/// `request` as a call to linked machine `node`, from the user rather than a session.
pub(super) fn call(node: String, request: AgentRequest) -> AgentCall {
    AgentCall {
        version: PROTOCOL_VERSION,
        session: None,
        space: CallerSpace::default(),
        user: true,
        computer: None,
        boot: None,
        review: None,
        control: None,
        lease: None,
        node: Some(node),
        apps: None,
        request,
    }
}

/// What `action` asks the linked machine, with the file a copy into a computer sends read.
fn request(action: &ComputerAction) -> Result<AgentRequest> {
    Ok(match action {
        ComputerAction::Launch(_)
        | ComputerAction::Move(_)
        | ComputerAction::Copy { .. }
        | ComputerAction::Admin { .. }
        | ComputerAction::Sessions { .. }
        | ComputerAction::Update { .. } => {
            unreachable!()
        }
        ComputerAction::Firewall { action, .. } => firewall::linked(action)?,
        ComputerAction::Template { action, .. } => templates::linked(action)?,
        ComputerAction::List { .. } => AgentRequest::List,
        ComputerAction::Create {
            name,
            image,
            cpus,
            memory_mib,
            disk_gib,
            network,
            restrict_admin,
        } => AgentRequest::Create {
            name: name.clone(),
            image: image.clone(),
            cpus: *cpus,
            memory_mib: *memory_mib,
            disk_gib: *disk_gib,
            network: network.map(|network| match network {
                ComputerNetworkArg::Public => ComputerNetwork::Public,
                ComputerNetworkArg::None => ComputerNetwork::None,
            }),
            restrict_admin: *restrict_admin,
        },
        ComputerAction::Start { name } => AgentRequest::Start { name: name.clone() },
        ComputerAction::Stop { name } => AgentRequest::Stop { name: name.clone() },
        ComputerAction::Rm { name, stop } => AgentRequest::Remove {
            name: name.clone(),
            stop: *stop,
        },
        ComputerAction::Exec { name, command } => AgentRequest::Exec {
            name: name.clone(),
            command: shell_words::join(command),
            cwd: None,
            env: Default::default(),
            timeout_sec: Some(MAX_EXEC_TIMEOUT_SECS),
        },
        ComputerAction::Cp {
            source,
            destination,
        } => match copy_ends(source.clone(), destination.clone())? {
            Copy::Into { from, name, path } => AgentRequest::Upload {
                data: STANDARD.encode(read_upload(&from)?),
                path: guest_target(path, &from),
                name,
            },
            Copy::OutOf { name, path, .. } => AgentRequest::Download { name, path },
        },
        ComputerAction::Shell { .. } => bail!(NO_SHELL),
        ComputerAction::InstallKernel { .. } => bail!(NO_KERNEL),
        ComputerAction::Image { .. } => bail!(NO_IMAGE),
        ComputerAction::Set { .. } => bail!(NO_SET),
    })
}

fn print_list(answer: &Value, json: bool) -> Result<()> {
    let listed = answer.as_array().ok_or_else(|| eyre!(UNREADABLE))?;
    if json {
        for computer in listed {
            println!("{computer}");
        }
        return Ok(());
    }
    let text =
        |computer: &Value, field: &str| computer[field].as_str().unwrap_or_default().to_owned();
    let number = |computer: &Value, field: &str| {
        computer[field]
            .as_u64()
            .and_then(|number| u32::try_from(number).ok())
            .unwrap_or_default()
    };
    let rows = listed
        .iter()
        .map(|computer| {
            let image = computer[IMAGE_ID_FIELD]
                .as_str()
                .map_or_else(|| text(computer, IMAGE_FIELD), str::to_owned);
            let target = Target::deserialize(computer).context(UNREADABLE)?;
            let system = target.lifecycle.map_or_else(String::new, |lifecycle| {
                launches::system(target.id, &lifecycle)
            });
            Ok(list_row(
                &text(computer, NAME_FIELD),
                &text(computer, STATE_FIELD),
                &image,
                number(computer, CPUS_FIELD),
                number(computer, MEMORY_FIELD),
                system,
            ))
        })
        .collect::<Result<Vec<_>>>()?;
    print_table(&rows)
}

/// The warning for `computer` the linked machine answered, when it has less memory than its image
/// recommends.
fn created_memory_warning(computer: &Value) -> Option<String> {
    let mib = |value: &Value| value.as_u64().and_then(|mib| u32::try_from(mib).ok());
    memory_warning(
        mib(&computer[CAPABILITIES_FIELD][RECOMMENDED_MEMORY_FIELD]),
        mib(&computer[MEMORY_FIELD])?,
    )
}

/// What a start of computer `name` says, from the computer the linked machine answered.
fn started(name: &str, computer: &Value) -> String {
    let desktop = &computer[DESKTOP_FIELD];
    let desktop = match desktop[STATE_FIELD].as_str() {
        Some(state) => desktop_text(state, desktop[REASON_FIELD].as_str()),
        None if computer[CAPABILITIES_FIELD][DESKTOP_FIELD] == true => {
            desktop_text(DESKTOP_UNKNOWN, None)
        }
        None => NO_DESKTOP.to_owned(),
    };
    let vm = computer[STATE_FIELD].as_str().unwrap_or(DESKTOP_UNKNOWN);
    started_text(name, vm, &desktop)
}

/// The file `data` holds in base64, refused as `path` past [`MAX_FILE_BYTES`], before it is
/// decoded once its length alone tells.
pub(super) fn decoded(data: &str, path: &str) -> Result<Vec<u8>> {
    if encoded_len(MAX_FILE_BYTES, true).is_none_or(|most| data.len() > most) {
        bail!("{path} is larger than {MAX_FILE_BYTES} bytes, {TOO_LARGE_TO_COPY}");
    }
    within_copy(STANDARD.decode(data)?, &path)
}

/// Prints what the command wrote, and exits as it did.
fn exec_ended(answer: Value) -> Result<ExitCode> {
    let ended: ExecReply = serde_json::from_value(answer).context(UNREADABLE)?;
    write_all(&mut io::stdout(), ended.stdout.text.as_bytes())?;
    write_all(&mut io::stderr(), ended.stderr.text.as_bytes())?;
    match ended.exit_code {
        Some(code) => Ok(exit_code(code)),
        None => bail!(KILLED),
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::fs;
    use std::path::PathBuf;

    use tempfile::TempDir;
    use test_case::test_case;

    use base64::Engine;
    use base64::engine::general_purpose::STANDARD;
    use caudra_agent::tools::native::computer::wire::{
        AgentRequest, MAX_EXEC_TIMEOUT_SECS, MAX_FILE_BYTES,
    };
    use caudra_computer::registry::{AdminAccess, FIREWALL_PROTOCOL, TEMPLATE_PROTOCOL};
    use serde_json::{Value, json};

    use super::{
        NO_IMAGE, NO_KERNEL, NO_SHELL, TOO_LARGE_TO_COPY, admin_request, call,
        created_memory_warning, decoded, request,
    };
    use crate::cli::{Cli, Command, ComputerAction, ComputerImageAction, CopyEnd};

    const NODE: &str = "4b1d-9c2e";
    const NAME: &str = "dev";
    const GUEST_DIR: &str = "/home/ubuntu/";
    const GUEST_FILE: &str = "/home/ubuntu/copy.txt";
    const FILE: &str = "notes.txt";
    const CONTENTS: &[u8] = b"line\n";
    const ID: &str = "pc_01m232df0he19brhpvqh0g0vnj";
    const NOT_TEMPLATE: &str = "expected a template command on the linked machine";
    const TARGET: &str = "pc_01m232df0he19brhpvqh0g0vnj:5:3";
    const NOT_FIREWALL: &str = "expected a firewall command on the linked machine";
    const LOW_MEMORY_WARNING: &str =
        "Browsers and other large apps may crash with less than 2 GiB of memory.";

    #[test_case(json!({"memory_mib":1024, "capabilities":{"recommended_memory_mib":2048}}), Some(LOW_MEMORY_WARNING); "less_than_recommended")]
    #[test_case(json!({"memory_mib":2048, "capabilities":{"recommended_memory_mib":2048}}), None; "as_recommended")]
    #[test_case(json!({"memory_mib":1024, "capabilities":{}}), None; "from_a_machine_that_recommends_nothing")]
    fn a_linked_create_warns_of_less_memory_than_recommended(
        computer: Value,
        expected: Option<&str>,
    ) {
        assert_eq!(created_memory_warning(&computer).as_deref(), expected);
    }

    #[test_case(&["list"], json!({"action":"list"}); "list")]
    #[test_case(&["check", "example.org", "--protocol", "udp", "--port", "443", "--policy", "internet"], json!({"action":"check", "policy":{"version":1,"mode":"internet","rules":[]}, "destination":"example.org", "protocol_name":"udp", "port":443}); "check_on_destination_host")]
    #[test_case(&["block", ID, "--boot", "5", "--revision", "3"], json!({"action":"block","target":{"id":ID,"boot":5,"revision":3}}); "block_now")]
    #[test_case(&["apply", ID, "--boot", "5", "--revision", "3", "--policy", "internet", "--confirm"], json!({"action":"apply","target":{"id":ID,"boot":5,"revision":3},"policy":{"version":1,"mode":"internet","rules":[]}}); "apply_reviewed_target")]
    #[test_case(&["create-profile", NAME, "--policy", "offline"], json!({"action":"create_profile","name":NAME,"policy":{"version":1,"mode":"offline","rules":[]}}); "create")]
    #[test_case(&["attach", ID, "--boot", "5", "--revision", "3", "--profile", "2", "--profile-revision", "4", "--confirm"], json!({"action":"attach","target":{"id":ID,"boot":5,"revision":3},"profile":2,"revision":4}); "attach_reviewed_profile")]
    #[test_case(&["update-profile", "--profile", "2", "--profile-revision", "4", "--policy", "offline", "--target", TARGET, "--confirm"], json!({"action":"update_profile","targets":[{"id":ID,"boot":5,"revision":3}],"profile":2,"revision":4,"policy":{"version":1,"mode":"offline","rules":[]}}); "update_exact_membership")]
    #[test_case(&["delete-profile", "--profile", "2", "--profile-revision", "4", "--confirm"], json!({"action":"remove_profile","profile":2,"revision":4}); "delete")]
    fn firewall_calls_keep_reviewed_ids_and_revisions(args: &[&str], mut expected: Value) {
        let args = ["caudra", "computer", "firewall", "--node", NODE]
            .into_iter()
            .chain(args.iter().copied())
            .chain(["--json"])
            .map(OsString::from);
        let Some(Command::Computer {
            node: Some(node),
            action,
        }) = Cli::parse_validated(args).unwrap().command
        else {
            panic!("{NOT_FIREWALL}");
        };
        assert!(matches!(
            action,
            ComputerAction::Firewall { json: true, .. }
        ));
        let asked = call(node, request(&action).unwrap());
        assert!(asked.user);
        assert!(asked.session.is_none());
        assert_eq!(asked.node.as_deref(), Some(NODE));
        expected["protocol"] = FIREWALL_PROTOCOL.into();
        assert_eq!(asked.request, AgentRequest::Firewall { request: expected });
    }

    #[test_case(&["list"], json!({"action":"list"}); "capability_probe")]
    #[test_case(&["seal", ID, "--revision", "4"], json!({"action":"seal", "template":ID, "revision":4}); "seal")]
    #[test_case(&["preview", ID, "--revision", "4", "--system", "7"], json!({"action":"preview", "template":ID, "revision":4, "system":7}); "preview")]
    #[test_case(&["publish", ID, "--revision", "5", "--system", "7", "--notes", "new tools", "--confirm"], json!({"action":"publish", "template":ID, "revision":5, "system":7, "notes":"new tools"}); "publish_exact_preview")]
    #[test_case(&["retire", ID, "--revision", "6", "--system", "3"], json!({"action":"retire", "template":ID, "revision":6, "system":3}); "retire")]
    #[test_case(&["revert", ID, "--revision", "6", "--version", "2"], json!({"action":"revert", "template":ID, "revision":6, "version":2}); "revert")]
    #[test_case(&["pin", ID, "--revision", "1", "--version", "2"], json!({"action":"pin", "id":ID, "revision":1, "version":2}); "pin_child")]
    #[test_case(&["follow", ID, "--revision", "2"], json!({"action":"pin", "id":ID, "revision":2, "version":null}); "follow_child")]
    #[test_case(&["link", NAME, "--template", ID, "--version", "2", "--cpus", "4", "--memory-mib", "2048", "--disk-gib", "32", "--home-gib", "42"], json!({"action":"link", "name":NAME, "template":ID, "version":2, "follow":true, "size":{"cpus":4,"memory_mib":2048,"disk_gib":32}, "home_gib":42}); "follow_by_default_with_private_home")]
    fn template_calls_are_versioned_and_user_only(args: &[&str], mut expected: Value) {
        let args = ["caudra", "computer", "template", "--node", NODE]
            .into_iter()
            .chain(args.iter().copied())
            .chain(["--json"])
            .map(OsString::from);
        let Some(Command::Computer {
            node: Some(node),
            action,
        }) = Cli::parse_validated(args).unwrap().command
        else {
            panic!("{NOT_TEMPLATE}");
        };
        assert!(matches!(
            action,
            ComputerAction::Template { json: true, .. }
        ));
        let asked = call(node, request(&action).unwrap());
        assert!(asked.user);
        assert!(asked.session.is_none());
        assert_eq!(asked.node.as_deref(), Some(NODE));
        expected["protocol"] = TEMPLATE_PROTOCOL.into();
        assert_eq!(asked.request, AgentRequest::Templates { request: expected });
    }

    #[test]
    fn administrator_access_is_set_by_computer_id() {
        let request = admin_request(ID.parse().unwrap(), AdminAccess::Restricted).unwrap();

        assert_eq!(
            request,
            AgentRequest::Templates {
                request: json!({"protocol": TEMPLATE_PROTOCOL, "action": "admin", "id": ID, "admin": "restricted"})
            }
        );
    }

    #[test_case(ComputerAction::Rm { name: NAME.to_owned(), stop: true }, AgentRequest::Remove { name: NAME.to_owned(), stop: true } ; "rm_stop")]
    #[test_case(ComputerAction::Exec { name: NAME.to_owned(), command: vec!["echo".to_owned(), "a b".to_owned()] }, AgentRequest::Exec { name: NAME.to_owned(), command: "echo 'a b'".to_owned(), cwd: None, env: Default::default(), timeout_sec: Some(MAX_EXEC_TIMEOUT_SECS) } ; "exec_quotes_each_argument")]
    #[test_case(ComputerAction::Cp { source: CopyEnd::Computer { name: NAME.to_owned(), path: FILE.to_owned() }, destination: CopyEnd::Here(PathBuf::from(FILE)) }, AgentRequest::Download { name: NAME.to_owned(), path: FILE.to_owned() } ; "cp_out")]
    fn a_command_asks_the_linked_machine(action: ComputerAction, expected: AgentRequest) {
        let asked = call(NODE.to_owned(), request(&action).unwrap());

        assert_eq!(asked.node.as_deref(), Some(NODE));
        assert_eq!(asked.session, None);
        assert!(asked.user);
        assert_eq!(asked.request, expected);
    }

    #[test_case(GUEST_DIR, &format!("{GUEST_DIR}{FILE}") ; "into_a_directory_under_its_own_name")]
    #[test_case(GUEST_FILE, GUEST_FILE ; "to_the_path_it_names")]
    fn a_copy_into_a_computer_sends_the_file(destination: &str, landed: &str) {
        let dir = TempDir::new().unwrap();
        let from = dir.path().join(FILE);
        fs::write(&from, CONTENTS).unwrap();
        let action = ComputerAction::Cp {
            source: CopyEnd::Here(from),
            destination: CopyEnd::Computer {
                name: NAME.to_owned(),
                path: destination.to_owned(),
            },
        };

        assert_eq!(
            request(&action).unwrap(),
            AgentRequest::Upload {
                name: NAME.to_owned(),
                path: landed.to_owned(),
                data: STANDARD.encode(CONTENTS),
            }
        );
    }

    #[test_case(MAX_FILE_BYTES, true ; "at_the_bound")]
    #[test_case(MAX_FILE_BYTES + 1, false ; "past_the_bound")]
    #[test_case(MAX_FILE_BYTES + 3, false ; "a_base64_length_past_the_bound")]
    fn a_copy_out_of_a_linked_machine_decodes_only_up_to_the_bound(size: usize, decodes: bool) {
        let data = STANDARD.encode(vec![0; size]);

        let read = decoded(&data, FILE);

        match decodes {
            true => assert_eq!(read.unwrap().len(), size),
            false => assert!(read.unwrap_err().to_string().contains(TOO_LARGE_TO_COPY)),
        }
    }

    #[test_case(ComputerAction::Shell { name: NAME.to_owned() }, NO_SHELL ; "shell")]
    #[test_case(ComputerAction::InstallKernel { yes: true }, NO_KERNEL ; "install_kernel")]
    #[test_case(ComputerAction::Image { action: ComputerImageAction::Load { archive: PathBuf::from(FILE), tags: Vec::new() } }, NO_IMAGE ; "image_load")]
    fn what_needs_this_machine_is_refused(action: ComputerAction, refusal: &str) {
        assert_eq!(request(&action).unwrap_err().to_string(), refusal);
    }
}
