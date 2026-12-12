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
const LINGER: &str = "To keep serving after logout, run loginctl enable-linger \"$USER\".";

enum Manager {
    Systemd,
    Launchd,
}

pub(super) struct Service {
    manager: Manager,
    name: String,
    path: PathBuf,
    namespace: Option<String>,
}

impl Service {
    fn local() -> Result<Self> {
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
            &home().ok_or_eyre("no home directory")?,
            namespace,
        ))
    }

    fn at(manager: Manager, home: &Path, namespace: Option<String>) -> Self {
        let suffix = namespace
            .as_ref()
            .map(|ns| format!("-{ns}"))
            .unwrap_or_default();
        let (name, path) = match manager {
            Manager::Systemd => {
                let name = format!("caudra-serve{suffix}.service");
                let path = home.join(".config/systemd/user").join(&name);
                (name, path)
            }
            Manager::Launchd => {
                let name = format!("ai.caudra.serve{suffix}");
                let path = home
                    .join("Library/LaunchAgents")
                    .join(format!("{name}.plist"));
                (name, path)
            }
        };
        Self {
            manager,
            name,
            path,
            namespace,
        }
    }

    fn render(
        &self,
        exe: &Path,
        lan: Option<IpAddr>,
        port: Option<u16>,
        environment: &[(&str, String)],
    ) -> Result<String> {
        let exe = exe
            .to_str()
            .ok_or_eyre("service executable path is not UTF-8")?;
        ensure!(
            !exe.chars().any(char::is_control),
            "control character in executable path"
        );
        let name = &self.name;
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
                let exe = escape(exe);
                let port = port
                    .map(|port| format!(" --port {port}"))
                    .unwrap_or_default();
                let bind = lan.map(|ip| format!(" --bind {ip}")).unwrap_or_default();
                let env: String = environment
                    .map(|(key, value)| format!("Environment=\"{key}={}\"\n", escape(value)))
                    .collect();
                format!(
                    "[Unit]\nDescription=Caudra server\n\n[Service]\n{env}ExecStart=\":{exe}\" serve{bind}{port} {NO_STARTUP_LINK}\nStandardOutput=null\nStandardError=journal\nRestart=on-failure\n\n[Install]\nWantedBy=default.target\n"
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
                let port = port
                    .map(|port| format!("<string>--port</string><string>{port}</string>"))
                    .unwrap_or_default();
                let bind = lan
                    .map(|ip| format!("<string>--bind</string><string>{ip}</string>"))
                    .unwrap_or_default();
                let env: String = environment
                    .map(|(key, value)| {
                        format!("<key>{key}</key><string>{}</string>", escape(value))
                    })
                    .collect();
                format!(
                    "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\"><dict>\n<key>Label</key><string>{name}</string>\n<key>ProgramArguments</key><array><string>{exe}</string><string>serve</string>{bind}{port}<string>{NO_STARTUP_LINK}</string></array>\n<key>EnvironmentVariables</key><dict>{env}</dict>\n<key>RunAtLoad</key><true/>\n<key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>\n</dict></plist>\n"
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

    /// What to do once the service is installed: sign in, check on it, or
    /// remove it.
    pub(super) fn installed_help(&self) -> String {
        format!(
            "{INSTALLED}\n{SIGN_IN}\n{}\n{UNINSTALL}",
            self.startup_help()
        )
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
    lan: Option<IpAddr>,
    port: Option<u16>,
    stop: impl FnOnce() -> Result<()>,
) -> Result<Service> {
    let service = Service::local()?;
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
    let contents = service.render(&env::current_exe()?, lan, port, &environment)?;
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

pub(super) fn uninstall() -> Result<()> {
    let service = Service::local()?;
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
    held_terminals::settle_uninstalled()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{Manager, PATH, Service, XDG_HOMES};
    use std::net::{IpAddr, Ipv4Addr};
    use std::path::Path;
    use tempfile::tempdir;
    use test_case::test_case;

    const TEST_EXE: &str = "/A B/%&";
    const TEST_PATH: &str = "/user bin/%&:/bin";
    const TEST_PORT: u16 = 2143;

    #[test_case(None, "caudra-serve.service"; "default_unit")]
    #[test_case(Some("phone"), "caudra-serve-phone.service"; "namespaced_unit")]
    fn systemd_failure_names_the_unit(namespace: Option<&str>, unit: &str) {
        let service = Service::at(
            Manager::Systemd,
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
        let service = Service::at(manager, home.path(), None);
        assert_eq!(service.path, home.path().join(relative));
        let rendered = service
            .render(
                Path::new(TEST_EXE),
                Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
                Some(TEST_PORT),
                &[(PATH, TEST_PATH.into())],
            )
            .unwrap();
        assert!(rendered.contains(expected));
        assert!(rendered.contains(path));
    }

    #[test_case(Manager::Systemd, "Environment=\"KEY=/user bin/%%&:/bin\""; "systemd_homes")]
    #[test_case(Manager::Launchd, "<key>KEY</key><string>/user bin/%&amp;:/bin</string>"; "launchd_homes")]
    fn service_keeps_xdg_homes(manager: Manager, expected: &str) {
        let service = Service::at(manager, Path::new("/"), None);
        let homes: Vec<_> = XDG_HOMES
            .iter()
            .map(|&key| (key, TEST_PATH.into()))
            .collect();
        let rendered = service
            .render(Path::new(TEST_EXE), None, None, &homes)
            .unwrap();
        for key in XDG_HOMES {
            assert!(rendered.contains(&expected.replace("KEY", key)));
        }
    }
}
