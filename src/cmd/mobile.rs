use std::env;
use std::io::{self, IsTerminal, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::process::{Command, ExitCode, Stdio};
use std::slice;
use std::thread;
use std::time::{Duration, Instant};

use caudra_config::connect::set_connect_enabled;
use caudra_config::global_config_path;
use caudra_serve::{CONNECT_INTERFACE, Instance, PairChoice, pair_lines, pair_screen};
use caudra_storage::StateDir;
use color_eyre::Result;
use color_eyre::eyre::{OptionExt, bail, ensure};

use super::service::{self, Invocation};

const CLAIM_BUDGET: Duration = Duration::from_secs(5);
const START_BUDGET: Duration = Duration::from_secs(15);
const CERT_BUDGET: Duration = Duration::from_secs(120);
const START_POLL: Duration = Duration::from_millis(200);
const CERT_POLL: Duration = Duration::from_secs(3);
const YES: &str = "yes";
const SHORT_YES: &str = "y";
const START_SERVER: &str = "Start the server now? Restarting stops any sessions it is running.";
const LAN_SETUP: &str = "A phone cannot reach this computer through loopback. On a trusted network, run caudra mobile setup --lan IP with the computer's LAN address, or run setup again and choose Connect.";
const NO_CONNECT_LINK: &str =
    "The Connect address is no longer ready. Run caudra connect status before pairing.";
const FOREGROUND_HELP: &str = "Run caudra serve to see the error.";

pub(super) fn confirm(yes: bool, question: &str) -> Result<bool> {
    if yes {
        return Ok(true);
    }
    ensure!(
        io::stdin().is_terminal(),
        "Run this command in a terminal or pass --yes."
    );
    eprint!("{question} [y/N] ");
    io::stderr().flush()?;
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    Ok(matches!(
        answer.trim().to_ascii_lowercase().as_str(),
        SHORT_YES | YES
    ))
}

fn stop(storage: &StateDir) -> Result<()> {
    if let Some(record) = Instance::probe(storage, CLAIM_BUDGET)? {
        Instance::replace(storage, &record, CLAIM_BUDGET)?;
    }
    Ok(())
}

pub(super) fn install(lan: Option<IpAddr>, port: Option<u16>, yes: bool) -> Result<()> {
    if !confirm(yes, START_SERVER)? {
        return Ok(());
    }
    let storage = StateDir::resolve()?;
    let service = service::install(&Invocation::serve(lan, port), || stop(&storage))?;
    println!("{}", service.installed_help());
    Ok(())
}

#[cfg(unix)]
fn detach(command: &mut Command) {
    command.process_group(0);
}

fn phone_link(links: &[PairChoice], lan: Option<IpAddr>) -> Result<&PairChoice> {
    links
        .iter()
        .find(|link| match lan {
            None => link.interface == CONNECT_INTERFACE && !link.is_loopback(),
            Some(bound) => {
                link.interface != CONNECT_INTERFACE
                    && link.address.parse::<SocketAddr>().is_ok_and(|address| {
                        let ip = address.ip().to_canonical();
                        !ip.is_loopback()
                            && !ip.is_unspecified()
                            && (bound.is_unspecified() || bound.to_canonical() == ip)
                    })
            }
        })
        .ok_or_eyre(if lan.is_some() {
            LAN_SETUP
        } else {
            NO_CONNECT_LINK
        })
}

pub(super) fn preferred_phone_link(links: &[PairChoice]) -> Option<&PairChoice> {
    phone_link(links, None)
        .or_else(|_| phone_link(links, Some(Ipv4Addr::UNSPECIFIED.into())))
        .ok()
}

pub(super) fn setup(yes: bool, lan: Option<IpAddr>) -> Result<ExitCode> {
    let path = global_config_path().ok_or_eyre("no global config directory")?;
    let install_at_login = if service::available() {
        confirm(yes, "Install caudra serve as a login service?")?
    } else {
        eprintln!("No login service is available. Setup can start caudra serve for this login.");
        false
    };
    if !confirm(yes, START_SERVER)? {
        return Ok(ExitCode::SUCCESS);
    }
    let storage = StateDir::resolve()?;
    let connect =
        lan.is_none() && confirm(yes, "Open a private HTTPS address through Caudra Connect?")?;
    if connect {
        set_connect_enabled(&path, true)?;
    } else {
        ensure!(
            lan.is_some_and(|ip| !ip.to_canonical().is_loopback()),
            LAN_SETUP
        );
    }
    let exe = env::current_exe()?;
    let (mut child, startup_help) = if install_at_login {
        let service = service::install(&Invocation::serve(lan, None), || stop(&storage))?;
        (None, service.startup_help())
    } else {
        stop(&storage)?;
        let mut command = Command::new(&exe);
        #[cfg(unix)]
        detach(&mut command);
        command.args(["serve", service::NO_STARTUP_LINK]);
        if let Some(ip) = lan {
            command.args(["--bind", &ip.to_string()]);
        }
        (
            Some(
                command
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()?,
            ),
            FOREGROUND_HELP.to_owned(),
        )
    };
    let started = Instant::now();
    let record = loop {
        if let Some(record) = Instance::probe(&storage, CLAIM_BUDGET)? {
            break record;
        }
        if let Some(child) = &mut child
            && let Some(status) = child.try_wait()?
        {
            bail!("caudra serve exited ({status}). {startup_help}");
        }
        ensure!(
            started.elapsed() < START_BUDGET,
            "Server did not start. {startup_help}"
        );
        thread::sleep(START_POLL);
    };
    if connect {
        eprintln!("Waiting for the Connect address. The first certificate can take a few minutes.");
        let waiting = Instant::now();
        while !record.connect_ready()? {
            ensure!(
                waiting.elapsed() < CERT_BUDGET,
                "Connect is not ready. Run caudra connect status, then caudra serve pair."
            );
            thread::sleep(CERT_POLL);
        }
    }
    let running = Instance::pairing(&storage, CLAIM_BUDGET)?
        .ok_or_eyre("The server stopped before pairing.")?;
    let link = phone_link(&running.pair_links, lan)?;
    ensure!(!connect || running.record.connect_ready()?, NO_CONNECT_LINK);
    let links = slice::from_ref(link);
    let output = if io::stdout().is_terminal() {
        pair_screen(links, 0, false)
    } else {
        pair_lines(links)
    };
    println!("{output}");
    eprintln!(
        "After pairing, open Settings and send a test notification. Once the push service accepts it, your phone should show it shortly."
    );
    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    use super::{
        CONNECT_INTERFACE, LAN_SETUP, NO_CONNECT_LINK, PairChoice, phone_link, preferred_phone_link,
    };
    #[cfg(target_os = "linux")]
    use std::process::{Command, Stdio};
    use test_case::test_case;

    const LAN: &str = "192.0.2.1";
    const LAN_SOCKET: &str = "192.0.2.1:8080";
    const ETHERNET: &str = "eth0";

    #[cfg(target_os = "linux")]
    #[test_case(true; "detached_fallback")]
    #[test_case(false; "ordinary_child")]
    fn fallback_session(detached: bool) {
        let mut command = Command::new("sh");
        command
            .args(["-c", "exec ps -o pgid= -p $$"])
            .stdout(Stdio::piped());
        if detached {
            super::detach(&mut command);
        }
        let child = command.spawn().unwrap();
        let pid = child.id();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success());
        let group = String::from_utf8(output.stdout).unwrap();
        assert_eq!(group.trim().parse::<u32>().unwrap() == pid, detached);
    }

    #[test_case(None, CONNECT_INTERFACE, "phone.example:443", Ok(()); "connect_link")]
    #[test_case(None, ETHERNET, LAN_SOCKET, Err(NO_CONNECT_LINK); "connect_does_not_fall_back_to_lan")]
    #[test_case(Some(LAN), CONNECT_INTERFACE, "phone.example:443", Err(LAN_SETUP); "lan_does_not_fall_back_to_connect")]
    #[test_case(Some(LAN), ETHERNET, LAN_SOCKET, Ok(()); "requested_lan")]
    #[test_case(Some("192.0.2.2"), ETHERNET, LAN_SOCKET, Err(LAN_SETUP); "wrong_lan_interface")]
    #[test_case(Some("0.0.0.0"), ETHERNET, "127.0.0.1:8080", Err(LAN_SETUP); "wildcard_loopback_only")]
    #[test_case(Some("::"), ETHERNET, "[::ffff:127.0.0.1]:8080", Err(LAN_SETUP); "mapped_loopback")]
    #[test_case(Some("::"), ETHERNET, "[::]:8080", Err(LAN_SETUP); "unspecified_is_not_a_destination")]
    fn selected_phone_route(
        lan: Option<&str>,
        interface: &str,
        address: &str,
        expected: Result<(), &str>,
    ) {
        let links = [PairChoice {
            interface: interface.into(),
            address: address.into(),
            url: String::new(),
        }];
        let result = phone_link(&links, lan.map(|ip| ip.parse().unwrap()))
            .map(|_| ())
            .map_err(|error| error.to_string());
        assert_eq!(
            result.as_ref().map(|_| ()).map_err(String::as_str),
            expected
        );
    }

    #[test_case(true, CONNECT_INTERFACE; "prefer_connect_after_lan")]
    #[test_case(false, ETHERNET; "fall_back_to_lan")]
    fn preferred_pairing_interface(connect: bool, expected: &str) {
        let mut links = vec![PairChoice {
            interface: ETHERNET.into(),
            address: LAN_SOCKET.into(),
            url: String::new(),
        }];
        if connect {
            links.push(PairChoice {
                interface: CONNECT_INTERFACE.into(),
                address: "phone.example:443".into(),
                url: String::new(),
            });
        }
        assert_eq!(preferred_phone_link(&links).unwrap().interface, expected);
    }
}
