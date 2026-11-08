//! The TCP ports this user's processes listen on, each probed over HTTP, so a dev server opens in
//! one click. Other users' listeners never show.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time;

const PROBE_TIMEOUT: Duration = Duration::from_millis(400);
const PROBE_BYTES: usize = 16 * 1024;
const MAX_COMMAND_CHARS: usize = 160;
const LOCAL_URL_PREFIX: &str = "http://localhost:";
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
    let listeners = tokio::task::spawn_blocking(listeners::own)
        .await
        .unwrap_or_default();
    let listeners: Vec<_> = listeners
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
        Some(response[start + "<title>".len()..end].trim().to_owned())
    });
    Some(Probe {
        status,
        content_type: header("content-type").unwrap_or_default(),
        title,
        server: header("server"),
    })
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
struct Listener {
    port: u16,
    pid: Option<u32>,
    command: String,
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

    /// The listeners whose socket this process's user owns, by the uid column of `/proc/net/tcp`.
    pub(super) fn own() -> Vec<Listener> {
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
                let (pid, command) = owners.remove(&port).unzip();
                Listener {
                    port,
                    pid,
                    command: command.unwrap_or_default(),
                }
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

    fn owners(ports: &HashMap<u64, u16>) -> HashMap<u16, (u32, String)> {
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
                if let Some(port) = inode.and_then(|inode| ports.get(&inode)) {
                    let command = fs::read(process.path().join("cmdline")).unwrap_or_default();
                    let command = String::from_utf8_lossy(&command).replace('\0', " ");
                    owners.insert(*port, (pid, command.trim().to_owned()));
                }
            }
        }
        owners
    }
}

#[cfg(not(target_os = "linux"))]
mod listeners {
    use super::Listener;

    pub(super) fn own() -> Vec<Listener> {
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
}
