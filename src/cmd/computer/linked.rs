//! `caudra computer --node`: the computers of a linked machine, reached through the `caudra serve`
//! of this state directory as a session's agent reaches them. Each call returns once done, so a
//! command's output comes back when it ends.

use std::io;
use std::process::ExitCode;

use base64::engine::general_purpose::STANDARD;
use base64::{Engine, encoded_len};
use caudra_agent::tools::native::computer::wire::{
    AgentCall, AgentReply, AgentRequest, ExecReply, MAX_EXEC_TIMEOUT_SECS, MAX_FILE_BYTES,
    PROTOCOL_VERSION,
};
use caudra_computer::registry::RegistryError;
use caudra_config::computers::ComputerNetwork;
use caudra_serve::computer_reach;
use caudra_storage::StateDir;
use color_eyre::Result;
use color_eyre::eyre::{Context, bail, eyre};
use futures_lite::future;
use serde_json::Value;

use super::linux::{
    Copy, DESKTOP_UNKNOWN, NO_DESKTOP, TOO_LARGE_TO_COPY, copy_ends, desktop_text, exit_code,
    guest_target, list_row, print_table, read_upload, running_hint, started_text, within_copy,
    write_all, write_download,
};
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
const DESKTOP_FIELD: &str = "desktop";
const REASON_FIELD: &str = "reason";

pub(super) fn run(action: ComputerAction, node: String) -> Result<ExitCode> {
    let reach = computer_reach(StateDir::resolve().context("resolve state directory")?);
    let answer = future::block_on(reach.call(call(node, request(&action)?)));
    let answer = match (answer, &action) {
        (AgentReply::Ok(value), _) => value,
        (AgentReply::Error(refusal), ComputerAction::Rm { name, stop: false })
            if refusal == RegistryError::Running(name.clone()).to_string() =>
        {
            bail!(running_hint(name))
        }
        (AgentReply::Error(refusal), _) => bail!(refusal),
    };
    match action {
        ComputerAction::List { json } => print_list(&answer, json)?,
        ComputerAction::Create { name, .. } => println!("Created {name}."),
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

/// `request` as a call to linked machine `node`, from the user rather than a session.
fn call(node: String, request: AgentRequest) -> AgentCall {
    AgentCall {
        version: PROTOCOL_VERSION,
        session: None,
        user: true,
        computer: None,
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
        ComputerAction::List { .. } => AgentRequest::List,
        ComputerAction::Create {
            name,
            image,
            cpus,
            memory_mib,
            disk_gib,
            network,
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
    let rows: Vec<[String; 5]> = listed
        .iter()
        .map(|computer| {
            let image = computer[IMAGE_ID_FIELD]
                .as_str()
                .map_or_else(|| text(computer, IMAGE_FIELD), str::to_owned);
            list_row(
                &text(computer, NAME_FIELD),
                &text(computer, STATE_FIELD),
                &image,
                number(computer, CPUS_FIELD),
                number(computer, MEMORY_FIELD),
            )
        })
        .collect();
    print_table(&rows)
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
fn decoded(data: &str, path: &str) -> Result<Vec<u8>> {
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
    use std::fs;
    use std::path::PathBuf;

    use tempfile::TempDir;
    use test_case::test_case;

    use base64::Engine;
    use base64::engine::general_purpose::STANDARD;
    use caudra_agent::tools::native::computer::wire::{
        AgentRequest, MAX_EXEC_TIMEOUT_SECS, MAX_FILE_BYTES,
    };

    use super::{NO_IMAGE, NO_KERNEL, NO_SHELL, TOO_LARGE_TO_COPY, call, decoded, request};
    use crate::cli::{ComputerAction, ComputerImageAction, CopyEnd};

    const NODE: &str = "4b1d-9c2e";
    const NAME: &str = "dev";
    const GUEST_DIR: &str = "/home/ubuntu/";
    const GUEST_FILE: &str = "/home/ubuntu/copy.txt";
    const FILE: &str = "notes.txt";
    const CONTENTS: &[u8] = b"line\n";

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
