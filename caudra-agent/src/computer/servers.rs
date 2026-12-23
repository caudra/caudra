//! The MCP servers set up inside a computer, kept running between the turns of the sessions that
//! picked them, so what a server holds in memory outlives one prompt.

use std::collections::HashMap;
use std::mem;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use caudra_config::is_valid_server_name;
use caudra_storage::StateDir;
use caudra_storage::id::SessionId;
use smol::{Task, Timer};

use super::PickedServers;
use crate::mcp::config::{McpConfig, McpConfigSource, RawTransport, read_config};
use crate::mcp::{McpHandle, start_in};

/// How many servers one computer offers.
pub const MAX_SERVERS: usize = 16;
/// How long a session's servers outlive its last turn.
const IDLE: Duration = Duration::from_secs(10 * 60);
const CONFIG_FILE: &str = ".config/caudra/mcp.toml";
const ENV_PROGRAM: &str = "/usr/bin/env";
const UNSET: &str = "-u";
/// The guest's own private directories, which hold no program a server could run.
const PRIVATE_DIRECTORIES: &[&str] = &[
    "XDG_CACHE_HOME",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_STATE_HOME",
];

/// The enabled stdio servers in `home`'s `mcp.toml`. A project's file is never read.
fn configured(home: &Path) -> McpConfig {
    let mut config = read_config(&home.join(CONFIG_FILE), McpConfigSource::Global)
        .ok()
        .flatten()
        .unwrap_or_default();
    config.mcp.retain(|name, server| {
        server.enabled
            && is_valid_server_name(name)
            && matches!(server.transport, RawTransport::Stdio(_))
    });
    config
}

/// The servers a session in `home` can pick, by name.
pub fn offered(home: &Path) -> Vec<String> {
    let mut names: Vec<_> = configured(home).mcp.into_keys().collect();
    names.sort_unstable();
    names.truncate(MAX_SERVERS);
    names
}

/// `names` of `config`, started in `cwd` as the user's own programs would be.
fn picked(mut config: McpConfig, names: &[String], cwd: &Path) -> Option<McpConfig> {
    config.mcp.retain(|name, _| names.contains(name));
    if config.mcp.len() != names.len() {
        return None;
    }
    for (name, server) in &mut config.mcp {
        config.sources.insert(name.clone(), McpConfigSource::Global);
        if let RawTransport::Stdio(stdio) = &mut server.transport {
            let unset = PRIVATE_DIRECTORIES
                .iter()
                .filter(|variable| !stdio.environment.contains_key(**variable))
                .flat_map(|variable| [UNSET, variable]);
            stdio.command = [ENV_PROGRAM]
                .into_iter()
                .chain(unset)
                .map(str::to_owned)
                .chain(mem::take(&mut stdio.command))
                .collect();
        }
    }
    config.cwd = Some(cwd.to_owned());
    Some(config)
}

/// Running servers, and the names, definitions and timeouts they were started by.
struct Running {
    pick: Vec<(String, String, u64)>,
    handle: McpHandle,
}

struct Kept {
    running: Running,
    expiry: Task<()>,
}

/// The servers of one turn, which [`SessionServers::keep`] takes back after it.
pub struct TurnServers {
    session: SessionId,
    running: Running,
}

impl TurnServers {
    pub fn picked(&self) -> PickedServers {
        PickedServers {
            names: self
                .running
                .pick
                .iter()
                .map(|(name, ..)| name.clone())
                .collect(),
            handle: self.running.handle.clone(),
        }
    }
}

/// A picked server the computer does not offer.
#[derive(Debug, PartialEq, Eq)]
pub struct UnknownServer;

pub struct SessionServers {
    idle: Duration,
    kept: Mutex<HashMap<SessionId, Kept>>,
}

impl Default for SessionServers {
    fn default() -> Self {
        Self::expiring(IDLE)
    }
}

impl SessionServers {
    fn expiring(idle: Duration) -> Self {
        Self {
            idle,
            kept: Mutex::default(),
        }
    }

    fn kept(&self) -> MutexGuard<'_, HashMap<SessionId, Kept>> {
        self.kept.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The servers `names` for a turn of `session` in `cwd`: the ones its last turn left running
    /// when they are the same and still run, else new ones in their place.
    pub async fn take(
        &self,
        home: &Path,
        state: &StateDir,
        session: SessionId,
        cwd: PathBuf,
        names: &[String],
    ) -> Result<Option<TurnServers>, UnknownServer> {
        let kept = self.kept().remove(&session).map(|kept| kept.running);
        let config = (!names.is_empty()).then(|| picked(configured(home), names, &cwd));
        let pick = match &config {
            Some(Some(config)) => {
                let mut pick: Vec<_> = names
                    .iter()
                    .filter_map(|name| {
                        let timeout = config.mcp.get(name)?.timeout;
                        Some((name.clone(), config.authority(name)?, timeout))
                    })
                    .collect();
                pick.sort_unstable();
                pick
            }
            _ => Vec::new(),
        };
        if let Some(running) = kept {
            if !pick.is_empty() && running.pick == pick && running.handle.all_running() {
                return Ok(Some(TurnServers { session, running }));
            }
            running.handle.shutdown().await;
        }
        let Some(config) = config else {
            return Ok(None);
        };
        let handle = start_in(config.ok_or(UnknownServer)?, state.clone());
        let running = Running { pick, handle };
        Ok(Some(TurnServers { session, running }))
    }

    /// Leaves a turn's servers running for the session's next one.
    pub async fn keep(self: &Arc<Self>, servers: TurnServers) {
        let TurnServers { session, running } = servers;
        let replaced = {
            let mut kept = self.kept();
            let expiry = smol::spawn(Self::expire(Arc::downgrade(self), self.idle, session));
            kept.insert(session, Kept { running, expiry })
        };
        if let Some(kept) = replaced {
            kept.running.handle.shutdown().await;
        }
    }

    async fn expire(servers: Weak<Self>, idle: Duration, session: SessionId) {
        Timer::after(idle).await;
        let Some(kept) = servers
            .upgrade()
            .and_then(|servers| servers.kept().remove(&session))
        else {
            return;
        };
        kept.expiry.detach();
        kept.running.handle.shutdown().await;
    }

    /// Stops every server no turn holds.
    pub async fn shutdown(&self) {
        let kept = mem::take(&mut *self.kept());
        for kept in kept.into_values() {
            kept.running.handle.shutdown().await;
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::fs;
    use std::future::Future;

    use futures_lite::future::or;
    use smol::block_on;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::mcp::kill_process_groups;

    const SERVER: &str = "scripted";
    const OTHER: &str = "other";
    const PID_FILE: &str = "pid";
    const ENV_FILE: &str = "env";
    const NEVER: Duration = Duration::from_secs(3600);
    const AT_ONCE: Duration = Duration::ZERO;
    const DEADLINE: Duration = Duration::from_secs(30);
    const POLL: Duration = Duration::from_millis(10);
    const TIMED_OUT: &str = "the servers did not reach the expected state";
    /// Writes its process and environment beside itself, then answers `initialize` and
    /// `tools/list` until its input ends.
    const SCRIPT: &str = r#"
env > "$1/env"
echo $$ >> "$1/pid"
while read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  case "$line" in
    *'"initialize"'*) echo '{"jsonrpc":"2.0","id":'$id',"result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":"scripted","version":"1"}}}' ;;
    *'"tools/list"'*) echo '{"jsonrpc":"2.0","id":'$id',"result":{"tools":[]}}' ;;
  esac
done
"#;

    struct Computer {
        home: TempDir,
        cwd: TempDir,
        state: TempDir,
        session: SessionId,
        servers: Arc<SessionServers>,
    }

    impl Computer {
        fn new(idle: Duration) -> Self {
            let computer = Self {
                home: TempDir::new().unwrap(),
                cwd: TempDir::new().unwrap(),
                state: TempDir::new().unwrap(),
                session: SessionId::generate(),
                servers: Arc::new(SessionServers::expiring(idle)),
            };
            fs::write(computer.home.path().join("server.sh"), SCRIPT).unwrap();
            let config = [SERVER, OTHER]
                .map(|name| computer.stdio(name, ""))
                .concat();
            write_config(computer.home.path(), &config);
            computer
        }

        fn stdio(&self, name: &str, extra: &str) -> String {
            let home = self.home.path().display();
            format!("[mcp.{name}]\ncommand = ['/bin/sh', '{home}/server.sh', '{home}']\n{extra}\n")
        }

        async fn take(&self, names: &[&str]) -> Result<Option<TurnServers>, UnknownServer> {
            let names: Vec<_> = names.iter().map(|name| (*name).to_owned()).collect();
            let taken = self
                .servers
                .take(
                    self.home.path(),
                    &StateDir::from_path(self.state.path().into()),
                    self.session,
                    self.cwd.path().into(),
                    &names,
                )
                .await?;
            if let Some(servers) = &taken {
                servers.running.handle.ready().await;
            }
            Ok(taken)
        }

        fn pids(&self) -> Vec<String> {
            fs::read_to_string(self.home.path().join(PID_FILE))
                .unwrap_or_default()
                .lines()
                .map(str::to_owned)
                .collect()
        }

        async fn stopped(&self, pid: &str) {
            let process = Path::new("/proc").join(pid);
            until(async {
                while process.exists() {
                    Timer::after(POLL).await;
                }
            })
            .await;
        }
    }

    async fn until(reached: impl Future<Output = ()>) {
        or(reached, async {
            Timer::after(DEADLINE).await;
            panic!("{TIMED_OUT}");
        })
        .await;
    }

    fn write_config(directory: &Path, config: &str) {
        let path = directory.join(CONFIG_FILE);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, config).unwrap();
    }

    #[test]
    fn only_enabled_stdio_servers_are_offered() {
        let computer = Computer::new(NEVER);
        let config = [
            computer.stdio(SERVER, ""),
            computer.stdio("off", "enabled = false"),
            "[mcp.remote]\nurl = 'https://example.com/mcp'\n".to_owned(),
            computer.stdio(OTHER, ""),
        ];
        write_config(computer.home.path(), &config.concat());
        assert_eq!(offered(computer.home.path()), [OTHER, SERVER]);
    }

    #[test_case(None; "missing")]
    #[test_case(Some("[mcp"); "unreadable")]
    fn a_computer_without_a_usable_file_offers_nothing(config: Option<&str>) {
        let home = TempDir::new().unwrap();
        if let Some(config) = config {
            write_config(home.path(), config);
        }
        assert!(offered(home.path()).is_empty());
    }

    #[test_case(&["missing"]; "alone")]
    #[test_case(&[SERVER, "missing"]; "beside_a_known_one")]
    fn an_unknown_server_starts_nothing(names: &[&str]) {
        let computer = Computer::new(NEVER);
        let taken = block_on(computer.take(names));
        assert_eq!(taken.err(), Some(UnknownServer));
        assert!(computer.pids().is_empty());
    }

    #[test]
    fn a_projects_servers_are_ignored() {
        let computer = Computer::new(NEVER);
        let project = computer.cwd.path().join(".caudra");
        fs::create_dir(&project).unwrap();
        fs::write(project.join("mcp.toml"), computer.stdio("project", "")).unwrap();
        assert!(block_on(computer.take(&["project"])).is_err());
    }

    #[test]
    fn a_server_starts_without_the_private_directories() {
        let computer = Computer::new(NEVER);
        block_on(async {
            let servers = computer.take(&[SERVER]).await.unwrap().unwrap();
            assert_eq!(servers.picked().names, [SERVER]);
            servers.running.handle.shutdown().await;
        });
        let environment = fs::read_to_string(computer.home.path().join(ENV_FILE)).unwrap();
        for variable in PRIVATE_DIRECTORIES {
            assert!(!environment.contains(variable), "{variable}");
        }
        let cwd = format!("PWD={}\n", computer.cwd.path().display());
        assert!(environment.contains(&cwd));
    }

    #[test]
    fn a_session_keeps_its_servers_until_its_pick_changes() {
        let computer = Computer::new(NEVER);
        block_on(async {
            for _ in 0..2 {
                let servers = computer.take(&[SERVER]).await.unwrap().unwrap();
                computer.servers.keep(servers).await;
            }
            assert_eq!(computer.pids().len(), 1);

            let servers = computer.take(&[OTHER]).await.unwrap().unwrap();
            let pids = computer.pids();
            assert_eq!(pids.len(), 2);
            computer.stopped(&pids[0]).await;

            computer.servers.keep(servers).await;
            assert!(computer.take(&[]).await.unwrap().is_none());
            computer.stopped(&pids[1]).await;
        });
    }

    #[test]
    fn a_server_that_died_starts_again() {
        let computer = Computer::new(NEVER);
        block_on(async {
            let servers = computer.take(&[SERVER]).await.unwrap().unwrap();
            let handle = servers.running.handle.clone();
            assert!(handle.all_running());
            kill_process_groups(&[computer.pids()[0].parse().unwrap()]);
            until(async {
                while handle.all_running() {
                    Timer::after(POLL).await;
                }
            })
            .await;
            computer.servers.keep(servers).await;
            let servers = computer.take(&[SERVER]).await.unwrap().unwrap();
            assert!(servers.running.handle.all_running());
            assert_eq!(computer.pids().len(), 2);
            servers.running.handle.shutdown().await;
        });
    }

    #[test_case("environment = { EDITED = '1' }"; "environment")]
    #[test_case("timeout = 5000"; "timeout")]
    fn an_edited_server_starts_again(edit: &str) {
        let computer = Computer::new(NEVER);
        block_on(async {
            let servers = computer.take(&[SERVER]).await.unwrap().unwrap();
            computer.servers.keep(servers).await;
            let edited = computer.stdio(SERVER, edit);
            write_config(computer.home.path(), &edited);
            let servers = computer.take(&[SERVER]).await.unwrap().unwrap();
            assert_eq!(computer.pids().len(), 2);
            servers.running.handle.shutdown().await;
        });
    }

    #[test_case(AT_ONCE, false; "after_its_last_turn")]
    #[test_case(NEVER, true; "when_the_guest_ends")]
    fn kept_servers_stop(idle: Duration, ends: bool) {
        let computer = Computer::new(idle);
        block_on(async {
            let servers = computer.take(&[SERVER]).await.unwrap().unwrap();
            computer.servers.keep(servers).await;
            if ends {
                computer.servers.shutdown().await;
            }
            computer.stopped(&computer.pids()[0]).await;
            assert!(computer.servers.kept().is_empty());
        });
    }
}
