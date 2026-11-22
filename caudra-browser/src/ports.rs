//! The TCP ports this user's processes listen on, each probed over HTTP, so a dev server opens in
//! one click. Other users' listeners never show.

#[cfg(any(test, target_os = "macos"))]
use std::collections::HashMap;
#[cfg(any(test, target_os = "macos"))]
use std::net::IpAddr;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time;

const PROBE_TIMEOUT: Duration = Duration::from_millis(400);
const PROBE_BYTES: usize = 16 * 1024;
const MAX_COMMAND_CHARS: usize = 160;
const LOCAL_URL_PREFIX: &str = "http://localhost:";
/// The longest character reference [`decode_entities`] reads, `&#x10FFFF;`.
const MAX_ENTITY_CHARS: usize = 9;
/// A word in a listener's command line, and the framework it names.
const FRAMEWORKS: &[(&str, &str)] = &[
    ("vite", "Vite"),
    ("next", "Next.js"),
    ("webpack", "webpack"),
    ("astro", "Astro"),
    ("nuxt", "Nuxt"),
    ("remix", "Remix"),
    ("storybook", "Storybook"),
    ("http.server", "Python http.server"),
    ("rails", "Rails"),
    ("manage.py", "Django"),
    ("bun", "Bun"),
    ("deno", "Deno"),
    ("node", "Node"),
    ("python", "Python"),
];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListeningPort {
    pub port: u16,
    pub url: String,
    pub status: u16,
    pub html: bool,
    /// The page's `<title>`: untrusted.
    pub title: Option<String>,
    pub server: Option<String>,
    pub pid: Option<u32>,
    pub command: String,
    pub framework: Option<String>,
    pub likely_dev_server: bool,
    /// The listening process's working directory, which says the project it serves.
    pub cwd: Option<String>,
}

struct Probe {
    status: u16,
    content_type: String,
    title: Option<String>,
    server: Option<String>,
}

/// Every port this user listens on over loopback or every address, but `exclude`, that answers
/// HTTP.
pub async fn scan(exclude: &[u16]) -> Vec<ListeningPort> {
    let listeners: Vec<_> = listeners::own()
        .await
        .into_iter()
        .filter(|listener| !exclude.contains(&listener.port))
        .collect();
    let probes =
        futures_util::future::join_all(listeners.iter().map(|listener| probe(listener.port))).await;
    listeners
        .into_iter()
        .zip(probes)
        .filter_map(|(listener, probe)| {
            let probe = probe?;
            let framework = FRAMEWORKS
                .iter()
                .find(|(word, _)| listener.command.contains(word))
                .map(|(_, name)| (*name).to_owned());
            let html = probe.content_type.contains("text/html");
            Some(ListeningPort {
                port: listener.port,
                url: format!("{LOCAL_URL_PREFIX}{}/", listener.port),
                status: probe.status,
                html,
                likely_dev_server: html && (framework.is_some() || probe.title.is_some()),
                title: probe.title,
                server: probe.server,
                pid: listener.pid,
                command: listener.command.chars().take(MAX_COMMAND_CHARS).collect(),
                framework,
                cwd: listener.cwd,
            })
        })
        .collect()
}

async fn probe(port: u16) -> Option<Probe> {
    let attempt = async {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).await.ok()?;
        stream
            .write_all(format!("GET / HTTP/1.1\r\nHost: localhost:{port}\r\nAccept: text/html\r\nConnection: close\r\n\r\n").as_bytes())
            .await
            .ok()?;
        let mut buffer = vec![0; PROBE_BYTES];
        let mut filled = 0;
        while filled < buffer.len() {
            match stream.read(&mut buffer[filled..]).await {
                Ok(0) | Err(_) => break,
                Ok(read) => filled += read,
            }
        }
        parse(&String::from_utf8_lossy(&buffer[..filled]))
    };
    time::timeout(PROBE_TIMEOUT, attempt).await.ok().flatten()
}

fn parse(response: &str) -> Option<Probe> {
    let status = response.strip_prefix("HTTP/1.")?.get(2..5)?.parse().ok()?;
    let header = |name: &str| {
        response
            .lines()
            .take_while(|line| !line.is_empty())
            .find_map(|line| {
                let (key, value) = line.split_once(':')?;
                key.eq_ignore_ascii_case(name)
                    .then(|| value.trim().to_owned())
            })
    };
    let lower = response.to_ascii_lowercase();
    let title = lower.find("<title>").and_then(|start| {
        let end = lower[start..].find("</title>")? + start;
        Some(decode_entities(
            response[start + "<title>".len()..end].trim(),
        ))
    });
    Some(Probe {
        status,
        content_type: header("content-type").unwrap_or_default(),
        title,
        server: header("server"),
    })
}

/// `text` with its character references decoded, as a page's title reads: the five XML names,
/// `&nbsp;`, and numeric ones. Any other `&` stays as it is.
fn decode_entities(text: &str) -> String {
    let mut decoded = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('&') {
        decoded.push_str(&rest[..start]);
        rest = &rest[start..];
        let character = rest
            .char_indices()
            .take(MAX_ENTITY_CHARS + 1)
            .find(|&(_, character)| character == ';')
            .and_then(|(end, _)| Some((entity(&rest[1..end])?, end)));
        match character {
            Some((character, end)) => {
                decoded.push(character);
                rest = &rest[end + 1..];
            }
            None => {
                decoded.push('&');
                rest = &rest[1..];
            }
        }
    }
    decoded.push_str(rest);
    decoded
}

fn entity(name: &str) -> Option<char> {
    let numeric = |digits: &str, radix| {
        u32::from_str_radix(digits, radix)
            .ok()
            .and_then(char::from_u32)
    };
    match name {
        "amp" => Some('&'),
        "lt" => Some('<'),
        "gt" => Some('>'),
        "quot" => Some('"'),
        "apos" => Some('\''),
        "nbsp" => Some('\u{a0}'),
        _ => match name.strip_prefix('#')? {
            hex if hex.starts_with(['x', 'X']) => numeric(&hex[1..], 16),
            decimal => numeric(decimal, 10),
        },
    }
}

#[cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]
struct Listener {
    port: u16,
    pid: Option<u32>,
    command: String,
    cwd: Option<String>,
}

/// The process and port of each listener in `lsof -F pcn` output that loopback reaches, one per
/// port, by port.
#[cfg(any(test, target_os = "macos"))]
fn parse_lsof(output: &str) -> Vec<(u32, u16)> {
    let mut pid = None;
    let mut listeners = Vec::new();
    for line in output.lines() {
        let Some((field, value)) = line.split_at_checked(1) else {
            continue;
        };
        match field {
            "p" => pid = value.parse().ok(),
            "n" => {
                if let (Some(pid), Some(port)) = (pid, reachable_port(value)) {
                    listeners.push((pid, port));
                }
            }
            _ => {}
        }
    }
    listeners.sort_by_key(|&(_, port)| port);
    listeners.dedup_by_key(|&mut (_, port)| port);
    listeners
}

/// The port of an lsof address such as `*:5173`, `127.0.0.1:5173` or `[::1]:5173`, when it
/// listens on loopback or every address.
#[cfg(any(test, target_os = "macos"))]
fn reachable_port(address: &str) -> Option<u16> {
    let (host, port) = address.rsplit_once(':')?;
    let host = host.trim_start_matches('[').trim_end_matches(']');
    let reachable = host == "*"
        || host
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.is_loopback() || ip.is_unspecified());
    reachable.then(|| port.parse().ok()).flatten()
}

/// The command line of each process in `ps -o pid=,command=` output.
#[cfg(any(test, target_os = "macos"))]
fn parse_ps(output: &str) -> HashMap<u32, String> {
    output
        .lines()
        .filter_map(|line| {
            let (pid, command) = line.trim_start().split_once(char::is_whitespace)?;
            Some((pid.parse().ok()?, command.trim().to_owned()))
        })
        .collect()
}

#[cfg(target_os = "linux")]
mod listeners {
    use std::collections::HashMap;
    use std::fs;

    use super::Listener;

    const TABLES: &[&str] = &["/proc/net/tcp", "/proc/net/tcp6"];
    const LISTEN_STATE: &str = "0A";
    const LOOPBACK_V4: &str = "0100007F";
    const LOOPBACK_V6: &str = "00000000000000000000000001000000";
    const SOCKET_LINK_PREFIX: &str = "socket:[";

    pub(super) async fn own() -> Vec<Listener> {
        tokio::task::spawn_blocking(listening)
            .await
            .unwrap_or_default()
    }

    /// The listeners whose socket this process's user owns, by the uid column of `/proc/net/tcp`.
    pub(super) fn listening() -> Vec<Listener> {
        // SAFETY: getuid has no preconditions and cannot fail.
        let uid = unsafe { libc::getuid() };
        let mut ports: HashMap<u64, u16> = HashMap::new();
        for table in TABLES {
            let Ok(text) = fs::read_to_string(table) else {
                continue;
            };
            ports.extend(
                text.lines()
                    .skip(1)
                    .filter_map(|line| own_listener(line, uid)),
            );
        }
        let mut owners = owners(&ports);
        let mut listeners: Vec<Listener> = ports
            .into_values()
            .map(|port| {
                owners.remove(&port).unwrap_or(Listener {
                    port,
                    pid: None,
                    command: String::new(),
                    cwd: None,
                })
            })
            .collect();
        listeners.sort_by_key(|listener| listener.port);
        listeners.dedup_by_key(|listener| listener.port);
        listeners
    }

    /// The socket inode and port of a row of `/proc/net/tcp`, when `uid` listens on it on
    /// loopback or every address.
    pub(super) fn own_listener(line: &str, uid: u32) -> Option<(u64, u16)> {
        let fields: Vec<&str> = line.split_whitespace().collect();
        let [_, local, _, state, _, _, _, owner, _, inode, ..] = fields[..] else {
            return None;
        };
        let (address, port) = local.split_once(':')?;
        let reachable = address.bytes().all(|digit| digit == b'0')
            || address == LOOPBACK_V4
            || address == LOOPBACK_V6;
        (state == LISTEN_STATE && owner.parse() == Ok(uid) && reachable)
            .then(|| Some((inode.parse().ok()?, u16::from_str_radix(port, 16).ok()?)))
            .flatten()
    }

    fn owners(ports: &HashMap<u64, u16>) -> HashMap<u16, Listener> {
        let mut owners = HashMap::new();
        let Ok(processes) = fs::read_dir("/proc") else {
            return owners;
        };
        for process in processes.flatten() {
            let Ok(pid) = process.file_name().to_string_lossy().parse::<u32>() else {
                continue;
            };
            let Ok(descriptors) = fs::read_dir(process.path().join("fd")) else {
                continue;
            };
            for descriptor in descriptors.flatten() {
                let Ok(link) = fs::read_link(descriptor.path()) else {
                    continue;
                };
                let inode = link
                    .to_string_lossy()
                    .strip_prefix(SOCKET_LINK_PREFIX)
                    .and_then(|rest| rest.strip_suffix(']'))
                    .and_then(|inode| inode.parse::<u64>().ok());
                if let Some(&port) = inode.and_then(|inode| ports.get(&inode)) {
                    let command = fs::read(process.path().join("cmdline")).unwrap_or_default();
                    let command = String::from_utf8_lossy(&command).replace('\0', " ");
                    let cwd = fs::read_link(process.path().join("cwd"))
                        .ok()
                        .map(|cwd| cwd.to_string_lossy().into_owned());
                    owners.insert(
                        port,
                        Listener {
                            port,
                            pid: Some(pid),
                            command: command.trim().to_owned(),
                            cwd,
                        },
                    );
                }
            }
        }
        owners
    }
}

#[cfg(target_os = "macos")]
mod listeners {
    use std::collections::BTreeSet;
    use std::ffi::CStr;
    use std::io;
    use std::process::Stdio;
    use std::time::Duration;

    use tokio::process::Command;
    use tokio::time;

    use super::{Listener, parse_lsof, parse_ps};

    const LSOF: &str = "/usr/sbin/lsof";
    const PS: &str = "/bin/ps";
    /// Each TCP listener of the user whose id follows, as records of pid, command and address.
    const LSOF_ARGS: &[&str] = &["-nP", "-iTCP", "-sTCP:LISTEN", "-a", "-F", "pcn", "-u"];
    /// The whole command line of each process whose ids follow, comma-separated.
    const PS_ARGS: &[&str] = &["-ww", "-o", "pid=,command=", "-p"];
    const LISTENER_TIMEOUT: Duration = Duration::from_secs(2);

    /// The listeners this user's processes hold, as `lsof` lists them, or none when it fails or
    /// takes longer than [`LISTENER_TIMEOUT`].
    pub(super) async fn own() -> Vec<Listener> {
        match time::timeout(LISTENER_TIMEOUT, listening()).await {
            Ok(Ok(listeners)) => listeners,
            Ok(Err(error)) => {
                tracing::debug!(%error, "Caudra could not list the listening ports");
                Vec::new()
            }
            Err(_) => {
                tracing::debug!(
                    timeout_ms = LISTENER_TIMEOUT.as_millis(),
                    "listing the listening ports timed out"
                );
                Vec::new()
            }
        }
    }

    async fn listening() -> io::Result<Vec<Listener>> {
        // SAFETY: getuid has no preconditions and cannot fail.
        let uid = unsafe { libc::getuid() };
        let ports =
            parse_lsof(&output(Command::new(LSOF).args(LSOF_ARGS).arg(uid.to_string())).await?);
        if ports.is_empty() {
            return Ok(Vec::new());
        }
        let pids = ports
            .iter()
            .map(|(pid, _)| *pid)
            .collect::<BTreeSet<u32>>()
            .iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join(",");
        let commands = parse_ps(&output(Command::new(PS).args(PS_ARGS).arg(pids)).await?);
        Ok(ports
            .into_iter()
            .map(|(pid, port)| Listener {
                port,
                pid: Some(pid),
                command: commands.get(&pid).cloned().unwrap_or_default(),
                cwd: cwd(pid),
            })
            .collect())
    }

    /// What `command` printed. Its exit status is ignored: `lsof` exits 1 when it lists nothing,
    /// and `ps` when a process ended meanwhile.
    async fn output(command: &mut Command) -> io::Result<String> {
        let output = command
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .output()
            .await?;
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    fn cwd(pid: u32) -> Option<String> {
        let pid = libc::c_int::try_from(pid).ok()?;
        let size = libc::c_int::try_from(size_of::<libc::proc_vnodepathinfo>()).ok()?;
        // SAFETY: proc_vnodepathinfo is plain integers and characters, for which zero is valid.
        let mut info: libc::proc_vnodepathinfo = unsafe { std::mem::zeroed() };
        // SAFETY: the buffer is one proc_vnodepathinfo of `size` bytes.
        let read = unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDVNODEPATHINFO,
                0,
                std::ptr::from_mut(&mut info).cast(),
                size,
            )
        };
        if read != size {
            return None;
        }
        let path: Vec<u8> = info
            .pvi_cdir
            .vip_path
            .as_flattened()
            .iter()
            .map(|character| character.to_ne_bytes()[0])
            .collect();
        let path = CStr::from_bytes_until_nul(&path).ok()?.to_string_lossy();
        (!path.is_empty()).then(|| path.into_owned())
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
mod listeners {
    use super::Listener;

    pub(super) async fn own() -> Vec<Listener> {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    const RESPONSE: &str = "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nServer: vite\r\n\r\n<html><head><TITLE> Lab </TITLE>";

    #[test]
    fn a_response_reads_as_its_status_type_and_title() {
        let probe = parse(RESPONSE).unwrap();
        assert_eq!(probe.status, 200);
        assert_eq!(probe.content_type, "text/html");
        assert_eq!(probe.title.as_deref(), Some("Lab"));
        assert_eq!(probe.server.as_deref(), Some("vite"));
    }

    #[cfg(target_os = "linux")]
    #[test_case("   0: 0100007F:1F90 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 4242 1", 1000, Some((4242, 8080)) ; "own_loopback_listener")]
    #[test_case("   0: 0100007F:1F90 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1001        0 4242 1", 1000, None ; "another_users_listener")]
    #[test_case("   0: 0100007F:1F90 0100007F:9C40 01 00000000:00000000 00:00000000 00000000  1000        0 4242 1", 1000, None ; "a_connection")]
    #[test_case("   0: 0A00000A:1F90 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 4242 1", 1000, None ; "one_lan_address_only")]
    fn only_this_users_reachable_listeners_count(
        line: &str,
        uid: u32,
        expected: Option<(u64, u16)>,
    ) {
        assert_eq!(listeners::own_listener(line, uid), expected);
    }

    #[test_case("Files within caudra-apk&#47;", "Files within caudra-apk/" ; "decimal")]
    #[test_case("Data &amp; AI &#x2014; &lt;Home&gt;", "Data & AI \u{2014} <Home>" ; "named_and_hex")]
    #[test_case("Fish &chips; & &#xD800; &", "Fish &chips; & &#xD800; &" ; "unknown_kept")]
    fn a_title_reads_with_its_character_references_decoded(raw: &str, expected: &str) {
        assert_eq!(decode_entities(raw), expected);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_listener_names_its_process_and_working_directory() {
        let socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = socket.local_addr().unwrap().port();
        let listed = listeners::listening()
            .into_iter()
            .find(|listener| listener.port == port)
            .unwrap();
        assert_eq!(listed.pid, Some(std::process::id()));
        assert_eq!(
            listed.cwd.as_deref(),
            Some(std::env::current_dir().unwrap().to_str().unwrap())
        );
    }

    /// What `lsof -nP -iTCP -sTCP:LISTEN -a -u 501 -F pcn` printed on a Mac.
    const LSOF_OUTPUT: &str = "p665\ncrapportd\nf11\nn*:62810\nf12\nn*:62810\np703\ncControlCenter\nf9\nn*:7000\nf10\nn*:7000\nf11\nn*:5000\nf12\nn*:5000\np13237\ncPython\nf3\nn127.0.0.1:8765\np13238\ncPython\nf3\nn*:8766\np63445\ncBitwarden\nf73\nn127.0.0.1:52900\n";

    #[test_case(LSOF_OUTPUT, &[(703, 5000), (703, 7000), (13237, 8765), (13238, 8766), (63445, 52900), (665, 62810)] ; "listeners_of_a_mac")]
    #[test_case("p1\ncvite\nf3\nn[::1]:5173\n", &[(1, 5173)] ; "ipv6_loopback")]
    #[test_case("p1\ncvite\nf3\nn[::]:5173\n", &[(1, 5173)] ; "ipv6_every_address")]
    #[test_case("p1\ncvite\nf3\nn192.168.1.5:3000\n", &[] ; "one_lan_address_only")]
    #[test_case("", &[] ; "nothing_listed")]
    fn lsof_lists_each_reachable_port_once(output: &str, expected: &[(u32, u16)]) {
        assert_eq!(parse_lsof(output), expected);
    }

    #[test]
    fn ps_names_each_process_by_its_whole_command_line() {
        const PS_OUTPUT: &str = "  665 /usr/libexec/rapportd\n13238 /opt/homebrew/bin/Python -m http.server 8766 --bind ::\n";
        let commands = parse_ps(PS_OUTPUT);
        assert_eq!(commands[&665], "/usr/libexec/rapportd");
        assert_eq!(
            commands[&13238],
            "/opt/homebrew/bin/Python -m http.server 8766 --bind ::"
        );
    }
}
