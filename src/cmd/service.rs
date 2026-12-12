use std::env;
use std::fs;
use std::io::Write;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use caudra_storage::paths::{NAMESPACE_ENV, home};
use color_eyre::Result;
use color_eyre::eyre::{Context, OptionExt, bail, ensure};
use tempfile::NamedTempFile;

#[cfg(unix)]
use super::held_terminals;

const SYSTEMCTL: &str = "systemctl";
pub(super) const NO_STARTUP_LINK: &str = "--no-startup-link";
const LAUNCHCTL: &str = "launchctl";
const USER: &str = "--user";
const LINUX: &str = "linux";
const MACOS: &str = "macos";
const PATH: &str = "PATH";
const XDG_HOMES: &[&str] = &[
    "XDG_STATE_HOME",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_CACHE_HOME",
];
const PRINT: &str = "print";
const BOOTOUT: &str = "bootout";
const BOOTSTRAP: &str = "bootstrap";
const ENABLE: &str = "enable";
const DISABLE: &str = "disable";
const NOW: &str = "--now";
const SHOW_ENV: &str = "show-environment";
const ID: &str = "id";
const UID: &str = "-u";
const RELOAD: &str = "daemon-reload";
const INSTALLED: &str = "The Caudra server now starts when you log in.";
const SIGN_IN: &str = "Run `caudra serve` to sign in. It finds the running server, prints a sign-in link, and opens it in your browser.";
const UNINSTALL: &str = "Remove the service with `caudra serve uninstall`.";
const NODE_INSTALLED: &str = "The Caudra node now starts when you log in.";
const NODE_PAIR: &str = "It links to the hubs this machine paired with. To pair with one, run `caudra link` with the URL that `caudra serve pair --node` printed on the hub.";
const NODE_UNINSTALL: &str = "Remove the service with `caudra node uninstall`.";
const LINGER: &str = "To keep serving after logout, run loginctl enable-linger \"$USER\".";
const SERVE: &str = "serve";
const NODE: &str = "node";
const BIND: &str = "--bind";
const PORT: &str = "--port";
/// Bytes an `ExecStart=` word may hold without quotes.
const UNQUOTED: &[u8] = b"-_./:,+=@";

/// Which Caudra command a login service runs.
#[derive(Clone, Copy)]
pub(super) enum Program {
    Serve,
    Node,
}

impl Program {
    fn command(self) -> &'static str {
        match self {
            Self::Serve => SERVE,
            Self::Node => NODE,
        }
    }

    fn description(self) -> &'static str {
        match self {
            Self::Serve => "Caudra server",
            Self::Node => "Caudra node",
        }
    }
}

/// What a login service starts: `program` with `args`, in
/// `working_directory` when set.
pub(super) struct Invocation {
    program: Program,
    args: Vec<String>,
    working_directory: Option<PathBuf>,
}

impl Invocation {
    /// `caudra serve` at `lan` and `port` when given, with no sign-in link.
    pub(super) fn serve(lan: Option<IpAddr>, port: Option<u16>) -> Self {
        let bind = lan
            .into_iter()
            .flat_map(|ip| [BIND.to_owned(), ip.to_string()]);
        let port = port
            .into_iter()
            .flat_map(|port| [PORT.to_owned(), port.to_string()]);
        Self {
            program: Program::Serve,
            args: bind
                .chain(port)
                .chain([NO_STARTUP_LINK.to_owned()])
                .collect(),
            working_directory: None,
        }
    }

    /// `caudra node` with `args`, in `working_directory`, whose path a node
    /// started without roots serves.
    pub(super) fn node(args: Vec<String>, working_directory: PathBuf) -> Self {
        Self {
            program: Program::Node,
            args,
            working_directory: Some(working_directory),
        }
    }
}

enum Manager {
    Systemd,
    Launchd,
}

pub(super) struct Service {
    manager: Manager,
    program: Program,
    name: String,
    path: PathBuf,
    namespace: Option<String>,
}

impl Service {
    fn local(program: Program) -> Result<Self> {
        let manager = match env::consts::OS {
            LINUX => Manager::Systemd,
            MACOS => Manager::Launchd,
            _ => bail!("Service installation requires Linux with systemd or macOS with launchd."),
        };
        let namespace = env::var(NAMESPACE_ENV)
            .ok()
            .filter(|ns| !ns.trim().is_empty());
        ensure!(
            namespace.as_ref().is_none_or(|ns| ns
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))),
            "Login services need a namespace containing only letters, digits, dots, hyphens or underscores."
        );
        Ok(Self::at(
            manager,
            program,
            &home().ok_or_eyre("no home directory")?,
            namespace,
        ))
    }

    fn at(manager: Manager, program: Program, home: &Path, namespace: Option<String>) -> Self {
        let suffix = namespace
            .as_ref()
            .map(|ns| format!("-{ns}"))
            .unwrap_or_default();
        let command = program.command();
        let (name, path) = match manager {
            Manager::Systemd => {
                let name = format!("caudra-{command}{suffix}.service");
                let path = home.join(".config/systemd/user").join(&name);
                (name, path)
            }
            Manager::Launchd => {
                let name = format!("ai.caudra.{command}{suffix}");
                let path = home
                    .join("Library/LaunchAgents")
                    .join(format!("{name}.plist"));
                (name, path)
            }
        };
        Self {
            manager,
            program,
            name,
            path,
            namespace,
        }
    }

    fn render(
        &self,
        exe: &Path,
        invocation: &Invocation,
        environment: &[(&str, String)],
    ) -> Result<String> {
        let exe = exe
            .to_str()
            .ok_or_eyre("service executable path is not UTF-8")?;
        ensure!(
            !exe.chars().any(char::is_control),
            "control character in executable path"
        );
        let working_directory = invocation
            .working_directory
            .as_deref()
            .map(|dir| {
                dir.to_str()
                    .ok_or_eyre("service working directory is not UTF-8")
            })
            .transpose()?;
        for value in invocation
            .args
            .iter()
            .map(String::as_str)
            .chain(working_directory)
        {
            ensure!(
                !value.chars().any(char::is_control),
                "control character in a service argument"
            );
        }
        let name = &self.name;
        let description = self.program.description();
        let command = self.program.command();
        let environment = environment
            .iter()
            .map(|(key, value)| (*key, value.as_str()))
            .chain(self.namespace.as_deref().map(|ns| (NAMESPACE_ENV, ns)));
        for (key, value) in environment.clone() {
            ensure!(
                !value.chars().any(char::is_control),
                "control character in {key}"
            );
        }
        Ok(match self.manager {
            Manager::Systemd => {
                let escape = |value: &str| {
                    value
                        .replace('\\', "\\\\")
                        .replace('"', "\\\"")
                        .replace('%', "%%")
                };
                let word = |value: &str| {
                    if !value.is_empty()
                        && value
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || UNQUOTED.contains(&b))
                    {
                        value.to_owned()
                    } else {
                        format!("\"{}\"", escape(value).replace('$', "$$"))
                    }
                };
                let exe = escape(exe).replace('$', "$$");
                let args: String = invocation
                    .args
                    .iter()
                    .map(|arg| format!(" {}", word(arg)))
                    .collect();
                let env: String = environment
                    .map(|(key, value)| format!("Environment=\"{key}={}\"\n", escape(value)))
                    .collect();
                let working_directory = working_directory
                    .map(|dir| format!("WorkingDirectory={}\n", dir.replace('%', "%%")))
                    .unwrap_or_default();
                format!(
                    "[Unit]\nDescription={description}\n\n[Service]\n{env}{working_directory}ExecStart=\":{exe}\" {command}{args}\nStandardOutput=null\nStandardError=journal\nRestart=on-failure\n\n[Install]\nWantedBy=default.target\n"
                )
            }
            Manager::Launchd => {
                let escape = |value: &str| {
                    value
                        .replace('&', "&amp;")
                        .replace('<', "&lt;")
                        .replace('>', "&gt;")
                };
                let exe = escape(exe);
                let args: String = invocation
                    .args
                    .iter()
                    .map(|arg| format!("<string>{}</string>", escape(arg)))
                    .collect();
                let env: String = environment
                    .map(|(key, value)| {
                        format!("<key>{key}</key><string>{}</string>", escape(value))
                    })
                    .collect();
                let working_directory = working_directory
                    .map(|dir| {
                        format!(
                            "<key>WorkingDirectory</key><string>{}</string>\n",
                            escape(dir)
                        )
                    })
                    .unwrap_or_default();
                format!(
                    "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\"><dict>\n<key>Label</key><string>{name}</string>\n<key>ProgramArguments</key><array><string>{exe}</string><string>{command}</string>{args}</array>\n{working_directory}<key>EnvironmentVariables</key><dict>{env}</dict>\n<key>RunAtLoad</key><true/>\n<key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>\n</dict></plist>\n"
                )
            }
        })
    }

    pub(super) fn startup_help(&self) -> String {
        let name = &self.name;
        match self.manager {
            Manager::Systemd => format!(
                "Check the service with `systemctl --user status {name}`. Read its log with `journalctl --user -u {name}`."
            ),
            Manager::Launchd => {
                format!("Check the service with `launchctl print gui/$(id -u)/{name}`.")
            }
        }
    }

    /// What to do once the service is installed: sign in or pair, check on
    /// it, or remove it.
    pub(super) fn installed_help(&self) -> String {
        let (installed, next, uninstall) = match self.program {
            Program::Serve => (INSTALLED, SIGN_IN, UNINSTALL),
            Program::Node => (NODE_INSTALLED, NODE_PAIR, NODE_UNINSTALL),
        };
        format!("{installed}\n{next}\n{}\n{uninstall}", self.startup_help())
    }

    fn unload_agent(&self, domain: &str) -> Result<()> {
        let label = format!("{domain}/{}", self.name);
        if Command::new(LAUNCHCTL)
            .args([PRINT, &label])
            .output()?
            .status
            .success()
        {
            run(LAUNCHCTL, &[BOOTOUT, &label])?;
        }
        Ok(())
    }
}

pub(super) fn available() -> bool {
    match env::consts::OS {
        LINUX => Command::new(SYSTEMCTL)
            .args([USER, SHOW_ENV])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success()),
        MACOS => true,
        _ => false,
    }
}

fn run(command: &str, args: &[&str]) -> Result<()> {
    let status = Command::new(command)
        .args(args)
        .status()
        .wrap_err_with(|| format!("run {command}"))?;
    ensure!(status.success(), "{command} {}: {status}", args.join(" "));
    Ok(())
}

fn gui_domain() -> Result<String> {
    let uid = Command::new(ID).arg(UID).output()?;
    ensure!(uid.status.success(), "could not read the current user ID");
    Ok(format!(
        "gui/{}",
        String::from_utf8(uid.stdout)?.trim().parse::<u32>()?
    ))
}

pub(super) fn install(
    invocation: &Invocation,
    stop: impl FnOnce() -> Result<()>,
) -> Result<Service> {
    let service = Service::local(invocation.program)?;
    let mut environment = vec![(
        PATH,
        env::var(PATH).wrap_err("read PATH for the login service")?,
    )];
    for &key in XDG_HOMES {
        match env::var(key) {
            Ok(value) => environment.push((key, value)),
            Err(env::VarError::NotPresent) => (),
            Err(error) => {
                return Err(error).wrap_err_with(|| format!("read {key} for the login service"));
            }
        }
    }
    let contents = service.render(&env::current_exe()?, invocation, &environment)?;
    let dir = service
        .path
        .parent()
        .ok_or_eyre("missing service directory")?;
    fs::create_dir_all(dir)?;
    let mut file = NamedTempFile::new_in(dir)?;
    file.write_all(contents.as_bytes())?;
    file.persist(&service.path)?;
    match service.manager {
        Manager::Systemd => {
            run(SYSTEMCTL, &[USER, RELOAD])?;
            stop()?;
            run(SYSTEMCTL, &[USER, ENABLE, NOW, &service.name])
                .wrap_err_with(|| service.startup_help())?;
            println!("{LINGER}");
        }
        Manager::Launchd => {
            let domain = gui_domain()?;
            stop()?;
            service.unload_agent(&domain)?;
            run(
                LAUNCHCTL,
                &[
                    BOOTSTRAP,
                    &domain,
                    service.path.to_str().ok_or_eyre("non-UTF-8 service path")?,
                ],
            )
            .wrap_err_with(|| service.startup_help())?;
        }
    }
    Ok(service)
}

pub(super) fn uninstall(program: Program) -> Result<()> {
    let service = Service::local(program)?;
    if !service.path.try_exists()? {
        return Ok(());
    }
    match service.manager {
        Manager::Systemd => run(SYSTEMCTL, &[USER, DISABLE, NOW, &service.name])
            .wrap_err_with(|| service.startup_help())?,
        Manager::Launchd => service.unload_agent(&gui_domain()?)?,
    }
    fs::remove_file(service.path)?;
    if matches!(service.manager, Manager::Systemd) {
        run(SYSTEMCTL, &[USER, RELOAD])?;
    }
    #[cfg(unix)]
    held_terminals::settle_uninstalled(program)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        Invocation, Manager, NODE_UNINSTALL, PATH, Program, Service, UNINSTALL, XDG_HOMES,
    };
    use std::net::{IpAddr, Ipv4Addr};
    use std::path::{Path, PathBuf};
    use tempfile::tempdir;
    use test_case::test_case;

    const TEST_EXE: &str = "/A B/%&";
    const TEST_PATH: &str = "/user bin/%&:/bin";
    const TEST_PORT: u16 = 2143;
    const ROOT_FLAG: &str = "--root";
    const HUB_FLAG: &str = "--hub";
    const NODE_ROOT: &str = "/My \"Projects\"/$HOME%";
    const NODE_HUB: &str = "home";
    const NODE_DIRECTORY: &str = "/work dir/%";
    const SERVE_UNIT: &str = "[Unit]\nDescription=Caudra server\n\n[Service]\nEnvironment=\"PATH=/user bin/%%&:/bin\"\nExecStart=\":/A B/%%&\" serve --bind 127.0.0.1 --port 2143 --no-startup-link\nStandardOutput=null\nStandardError=journal\nRestart=on-failure\n\n[Install]\nWantedBy=default.target\n";
    const SERVE_AGENT: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\"><dict>\n<key>Label</key><string>ai.caudra.serve</string>\n<key>ProgramArguments</key><array><string>/A B/%&amp;</string><string>serve</string><string>--bind</string><string>127.0.0.1</string><string>--port</string><string>2143</string><string>--no-startup-link</string></array>\n<key>EnvironmentVariables</key><dict><key>PATH</key><string>/user bin/%&amp;:/bin</string></dict>\n<key>RunAtLoad</key><true/>\n<key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>\n</dict></plist>\n";
    const NODE_UNIT: &str = "[Unit]\nDescription=Caudra node\n\n[Service]\nEnvironment=\"PATH=/user bin/%%&:/bin\"\nWorkingDirectory=/work dir/%%\nExecStart=\":/A B/%%&\" node --root \"/My \\\"Projects\\\"/$$HOME%%\" --hub home\nStandardOutput=null\nStandardError=journal\nRestart=on-failure\n\n[Install]\nWantedBy=default.target\n";
    const NODE_AGENT: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\"><dict>\n<key>Label</key><string>ai.caudra.node</string>\n<key>ProgramArguments</key><array><string>/A B/%&amp;</string><string>node</string><string>--root</string><string>/My \"Projects\"/$HOME%</string><string>--hub</string><string>home</string></array>\n<key>WorkingDirectory</key><string>/work dir/%</string>\n<key>EnvironmentVariables</key><dict><key>PATH</key><string>/user bin/%&amp;:/bin</string></dict>\n<key>RunAtLoad</key><true/>\n<key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>\n</dict></plist>\n";

    fn serving() -> Invocation {
        Invocation::serve(Some(IpAddr::V4(Ipv4Addr::LOCALHOST)), Some(TEST_PORT))
    }

    fn node() -> Invocation {
        Invocation::node(
            [ROOT_FLAG, NODE_ROOT, HUB_FLAG, NODE_HUB]
                .map(str::to_owned)
                .to_vec(),
            PathBuf::from(NODE_DIRECTORY),
        )
    }

    #[test_case(None, "caudra-serve.service"; "default_unit")]
    #[test_case(Some("phone"), "caudra-serve-phone.service"; "namespaced_unit")]
    fn systemd_failure_names_the_unit(namespace: Option<&str>, unit: &str) {
        let service = Service::at(
            Manager::Systemd,
            Program::Serve,
            Path::new("/"),
            namespace.map(str::to_owned),
        );
        let help = service.startup_help();
        assert!(help.contains(&format!("systemctl --user status {unit}")));
        assert!(help.contains(&format!("journalctl --user -u {unit}")));
    }

    #[test_case(Manager::Systemd, ".config/systemd/user/caudra-serve.service", "ExecStart=\":/A B/%%&\" serve --bind 127.0.0.1 --port 2143", "Environment=\"PATH=/user bin/%%&:/bin\""; "systemd_unit")]
    #[test_case(Manager::Launchd, "Library/LaunchAgents/ai.caudra.serve.plist", "<string>/A B/%&amp;</string><string>serve</string><string>--bind</string><string>127.0.0.1</string><string>--port</string><string>2143</string>", "<key>PATH</key><string>/user bin/%&amp;:/bin</string>"; "launchd_agent")]
    fn service_under_fake_home(manager: Manager, relative: &str, expected: &str, path: &str) {
        let home = tempdir().unwrap();
        let service = Service::at(manager, Program::Serve, home.path(), None);
        assert_eq!(service.path, home.path().join(relative));
        let rendered = service
            .render(Path::new(TEST_EXE), &serving(), &[(PATH, TEST_PATH.into())])
            .unwrap();
        assert!(rendered.contains(expected));
        assert!(rendered.contains(path));
    }

    #[test_case(Manager::Systemd, "Environment=\"KEY=/user bin/%%&:/bin\""; "systemd_homes")]
    #[test_case(Manager::Launchd, "<key>KEY</key><string>/user bin/%&amp;:/bin</string>"; "launchd_homes")]
    fn service_keeps_xdg_homes(manager: Manager, expected: &str) {
        let service = Service::at(manager, Program::Serve, Path::new("/"), None);
        let homes: Vec<_> = XDG_HOMES
            .iter()
            .map(|&key| (key, TEST_PATH.into()))
            .collect();
        let rendered = service
            .render(Path::new(TEST_EXE), &Invocation::serve(None, None), &homes)
            .unwrap();
        for key in XDG_HOMES {
            assert!(rendered.contains(&expected.replace("KEY", key)));
        }
    }

    #[test_case(Manager::Systemd, serving(), ".config/systemd/user/caudra-serve.service", SERVE_UNIT ; "serve_unit")]
    #[test_case(Manager::Launchd, serving(), "Library/LaunchAgents/ai.caudra.serve.plist", SERVE_AGENT ; "serve_agent")]
    #[test_case(Manager::Systemd, node(), ".config/systemd/user/caudra-node.service", NODE_UNIT ; "node_unit")]
    #[test_case(Manager::Launchd, node(), "Library/LaunchAgents/ai.caudra.node.plist", NODE_AGENT ; "node_agent")]
    fn a_service_runs_its_command_with_its_arguments(
        manager: Manager,
        invocation: Invocation,
        relative: &str,
        expected: &str,
    ) {
        let home = tempdir().unwrap();
        let service = Service::at(manager, invocation.program, home.path(), None);

        let rendered = service
            .render(
                Path::new(TEST_EXE),
                &invocation,
                &[(PATH, TEST_PATH.into())],
            )
            .unwrap();

        assert_eq!(service.path, home.path().join(relative));
        assert_eq!(rendered, expected);
    }

    #[test_case(Program::Serve, "caudra-serve.service", UNINSTALL ; "serve")]
    #[test_case(Program::Node, "caudra-node.service", NODE_UNINSTALL ; "node")]
    fn installed_help_names_the_unit_and_how_to_remove_it(
        program: Program,
        unit: &str,
        uninstall: &str,
    ) {
        let help = Service::at(Manager::Systemd, program, Path::new("/"), None).installed_help();

        assert!(
            help.contains(&format!("systemctl --user status {unit}")),
            "{help}"
        );
        assert!(help.ends_with(uninstall), "{help}");
    }

    #[test]
    fn a_service_refuses_a_control_character_in_an_argument() {
        let service = Service::at(Manager::Systemd, Program::Node, Path::new("/"), None);
        let invocation = Invocation::node(
            [ROOT_FLAG, "/a\nb"].map(str::to_owned).to_vec(),
            PathBuf::from(NODE_DIRECTORY),
        );

        assert!(
            service
                .render(Path::new(TEST_EXE), &invocation, &[])
                .is_err()
        );
    }
}
