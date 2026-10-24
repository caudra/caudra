use std::fmt;
#[cfg(target_os = "linux")]
use std::fs;
#[cfg(target_os = "linux")]
use std::io::Read;
#[cfg(target_os = "linux")]
use std::net::IpAddr;
use std::net::SocketAddr;
#[cfg(target_os = "linux")]
use std::path::Path;
#[cfg(target_os = "linux")]
use std::process::{Child, Command, Stdio};
#[cfg(target_os = "linux")]
use std::sync::mpsc;
#[cfg(target_os = "linux")]
use std::thread;
#[cfg(target_os = "linux")]
use std::time::Duration;

#[cfg(target_os = "linux")]
const SS: &str = "ss";
/// `ss` answers in milliseconds, and its answer only adds a name to an error
/// message, so a slow or chatty one is not waited for.
#[cfg(target_os = "linux")]
const SS_DEADLINE: Duration = Duration::from_secs(1);
#[cfg(target_os = "linux")]
const MAX_SS_OUTPUT: u64 = 64 * 1024;
/// TCP listeners with their socket inodes, no header, filtered to one port.
/// Not `-p`: `ss` prints a process name unescaped, so a name could fake the
/// pid that follows it.
#[cfg(target_os = "linux")]
const SS_LISTENERS_ON: [&str; 3] = ["-Hltne", "sport", "="];
#[cfg(target_os = "linux")]
const PROC: &str = "/proc";
#[cfg(target_os = "linux")]
const FD_DIRECTORY: &str = "fd";
#[cfg(target_os = "linux")]
const COMM_FILE: &str = "comm";
#[cfg(target_os = "linux")]
const LOCAL_ADDRESS_COLUMN: usize = 3;
/// How `ss` shows an IPv6 socket that also takes IPv4, bound to every address.
#[cfg(target_os = "linux")]
const ANY_FAMILY: &str = "*";
#[cfg(target_os = "linux")]
const INODE_PREFIX: &str = "ino:";

#[derive(Debug)]
#[cfg_attr(test, derive(PartialEq))]
pub struct PortHolder {
    name: String,
    pid: u32,
}

impl fmt::Display for PortHolder {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{} (PID {})", self.name, self.pid)
    }
}

/// Asks `ss` for the listener's socket, then finds the process that holds
/// it. Only this user's processes show what they hold.
#[cfg(target_os = "linux")]
pub(crate) fn port_holder(wanted: SocketAddr) -> Option<PortHolder> {
    let output = bounded_output(
        Command::new(SS)
            .args(SS_LISTENERS_ON)
            .arg(format!(":{}", wanted.port())),
    )?;
    let inode = listener_inode(&String::from_utf8_lossy(&output), wanted)?;
    socket_holder(Path::new(PROC), inode)
}

/// Up to [`MAX_SS_OUTPUT`] bytes of what `command` prints, or `None` when
/// they take longer than [`SS_DEADLINE`]. The command is killed if it still
/// runs, and reaped, before this returns.
#[cfg(target_os = "linux")]
fn bounded_output(command: &mut Command) -> Option<Vec<u8>> {
    output_within_deadline(
        &mut command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?,
    )
}

#[cfg(target_os = "linux")]
fn output_within_deadline(child: &mut Child) -> Option<Vec<u8>> {
    let stdout = child.stdout.take()?;
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let mut output = Vec::new();
        let read = stdout.take(MAX_SS_OUTPUT).read_to_end(&mut output);
        sender.send(read.map(|_| output)).ok();
    });
    let output = receiver.recv_timeout(SS_DEADLINE);
    child.kill().ok();
    child.wait().ok();
    output.ok()?.ok()
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn port_holder(_wanted: SocketAddr) -> Option<PortHolder> {
    None
}

pub(crate) fn by_holder(holder: &Option<PortHolder>) -> String {
    holder
        .as_ref()
        .map(|holder| format!(" by {holder}"))
        .unwrap_or_default()
}

/// The socket inode of the listener that keeps `wanted` from binding: one on
/// the same address, or on every address of its family.
#[cfg(target_os = "linux")]
fn listener_inode(output: &str, wanted: SocketAddr) -> Option<u64> {
    output.lines().find_map(|line| {
        let mut fields = line.split_whitespace();
        let (host, port) = fields.nth(LOCAL_ADDRESS_COLUMN)?.rsplit_once(':')?;
        if port.parse() != Ok(wanted.port()) || !blocks(host, wanted.ip()) {
            return None;
        }
        fields
            .find_map(|field| field.strip_prefix(INODE_PREFIX))?
            .parse()
            .ok()
    })
}

#[cfg(target_os = "linux")]
fn blocks(host: &str, wanted: IpAddr) -> bool {
    let host = host
        .split_once('%')
        .map_or(host, |(address, _device)| address);
    if host == ANY_FAMILY {
        return true;
    }
    let Ok(listening) = host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .parse::<IpAddr>()
    else {
        return false;
    };
    let (listening, wanted) = (listening.to_canonical(), wanted.to_canonical());
    listening == wanted || (listening.is_unspecified() && listening.is_ipv4() == wanted.is_ipv4())
}

/// The process under `proc` with a descriptor for socket `inode`, named by
/// its command without the control characters a terminal would act on, bidi
/// controls included.
#[cfg(target_os = "linux")]
fn socket_holder(proc: &Path, inode: u64) -> Option<PortHolder> {
    let socket = socket_link(inode);
    fs::read_dir(proc).ok()?.flatten().find_map(|process| {
        let pid = process.file_name().to_str()?.parse().ok()?;
        let holds = fs::read_dir(process.path().join(FD_DIRECTORY))
            .ok()?
            .flatten()
            .any(|fd| {
                fs::read_link(fd.path()).is_ok_and(|target| target.as_os_str() == socket.as_str())
            });
        if !holds {
            return None;
        }
        let name = fs::read(process.path().join(COMM_FILE)).ok()?;
        Some(PortHolder {
            name: String::from_utf8_lossy(&name)
                .chars()
                .filter(|&character| !character.is_control() && !is_bidi_control(character))
                .collect(),
            pid,
        })
    })
}

/// The marks, embeddings, overrides, and isolates that reorder the text
/// around them, so a name could make the message read otherwise.
#[cfg(target_os = "linux")]
fn is_bidi_control(character: char) -> bool {
    matches!(
        character,
        '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
    )
}

/// Where a descriptor for socket `inode` links under `/proc/<pid>/fd`.
#[cfg(target_os = "linux")]
fn socket_link(inode: u64) -> String {
    format!("socket:[{inode}]")
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::io::{self, BufRead, BufReader, PipeReader};
    use std::net::{Ipv4Addr, Ipv6Addr};
    use std::os::unix::fs::symlink;

    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;

    const PORT: u16 = 22837;
    const LOOPBACK_V4: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), PORT);
    const LOOPBACK_V6: SocketAddr = SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), PORT);
    const INODE: u64 = 333942067;
    const OTHER_INODE: u64 = 7;
    const OTHER_LOOPBACK: &str = "LISTEN 0 5 127.0.0.2:22837 0.0.0.0:* uid:1000 ino:7 sk:1 <->\n";
    const WITHOUT_INODE: &str = "LISTEN 0 4096 127.0.0.1:22837 0.0.0.0:*\n";
    const HOLDER_PID: u32 = 4242;
    const OTHER_PID: u32 = 7;
    const OTHER_NAME: &str = "other\n";
    const NOT_A_PROCESS: &str = "self";
    const DESCRIPTOR: &str = "3";
    const ENDLESS_OUTPUT: &str = "yes";
    const SHELL: &str = "sh";
    /// Far longer than any test runs.
    const NEVER_SECONDS: &str = "3600";
    const READY: &str = "ready";
    /// How long the command may take to say it is ready.
    const READY_DEADLINE: Duration = Duration::from_secs(10);
    const NOT_READY: &str = "the command did not say it ignores stray signals";
    /// How long a command that never says it is ready is waited for here.
    const SILENCE: Duration = Duration::from_millis(50);
    const SILENT_UNTIL_KILLED: [&str; 4] = ["-c", "exec sleep \"$1\"", SHELL, NEVER_SECONDS];
    const ENDING_UNREADY: [&str; 2] = ["-c", "exit 0"];
    const NOT_REAPED: &str = "the command outlived its test";
    /// A command that never finishes: once it says it is ready on stderr, it
    /// ignores what a stray `kill` or `pkill` on this machine sends, so only
    /// the `SIGKILL` that giving up sends ends it.
    const WAIT_THROUGH_SIGNALS: [&str; 5] = [
        "-c",
        "trap '' HUP INT QUIT TERM USR1 USR2; echo \"$2\" >&2; exec sleep \"$1\"",
        SHELL,
        NEVER_SECONDS,
        READY,
    ];

    /// Kills and reaps the child it holds once dropped, however the test ends.
    struct Reaped(Child);

    impl Drop for Reaped {
        fn drop(&mut self) {
            self.0.kill().ok();
            self.0.wait().ok();
        }
    }

    /// The first line `reader` gives within `deadline`, if it gives one
    /// before it ends.
    fn line_within_deadline(reader: PipeReader, deadline: Duration) -> Option<String> {
        let (sender, receiver) = mpsc::channel();
        thread::spawn(move || {
            let mut line = String::new();
            let read = BufReader::new(reader).read_line(&mut line);
            sender.send(read.map(|_| line)).ok();
        });
        receiver
            .recv_timeout(deadline)
            .ok()?
            .ok()
            .filter(|line| !line.is_empty())
    }

    /// Runs the shell with `args`, its stderr the pipe it returns the end of.
    fn announcing(args: &[&str]) -> (Reaped, PipeReader) {
        let (ready, says_ready) = io::pipe().unwrap();
        let child = Command::new(SHELL)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(says_ready)
            .spawn()
            .unwrap();
        (Reaped(child), ready)
    }

    fn listener(local: &str) -> String {
        format!("LISTEN 0 5 {local} 0.0.0.0:* uid:1000 ino:{INODE} sk:900b cgroup:/ <->\n")
    }

    fn process(proc: &Path, pid: u32, inode: u64, comm: &str) {
        let process = proc.join(pid.to_string());
        fs::create_dir_all(process.join(FD_DIRECTORY)).unwrap();
        symlink(
            socket_link(inode),
            process.join(FD_DIRECTORY).join(DESCRIPTOR),
        )
        .unwrap();
        fs::write(process.join(COMM_FILE), comm).unwrap();
    }

    #[test_case("127.0.0.1:22837", LOOPBACK_V4, true ; "same_address")]
    #[test_case("127.0.0.1%lo:22837", LOOPBACK_V4, true ; "same_address_on_a_device")]
    #[test_case("0.0.0.0:22837", LOOPBACK_V4, true ; "every_ipv4_address")]
    #[test_case("*:22837", LOOPBACK_V4, true ; "every_address_of_both_families")]
    #[test_case("[::ffff:127.0.0.1]:22837", LOOPBACK_V4, true ; "ipv4_mapped_address")]
    #[test_case("[::]:22837", LOOPBACK_V4, false ; "every_ipv6_address_only")]
    #[test_case("127.0.0.2:22837", LOOPBACK_V4, false ; "another_loopback_address")]
    #[test_case("127.0.0.1:22838", LOOPBACK_V4, false ; "another_port")]
    #[test_case("[::1]:22837", LOOPBACK_V6, true ; "same_ipv6_address")]
    #[test_case("[::]:22837", LOOPBACK_V6, true ; "every_ipv6_address")]
    #[test_case("0.0.0.0:22837", LOOPBACK_V6, false ; "every_ipv4_address_only")]
    fn finds_only_a_listener_that_blocks_the_address(local: &str, wanted: SocketAddr, found: bool) {
        let output = format!("{OTHER_LOOPBACK}{}", listener(local));

        assert_eq!(listener_inode(&output, wanted), found.then_some(INODE));
    }

    #[test]
    fn listener_without_an_inode_is_not_found() {
        assert_eq!(listener_inode(WITHOUT_INODE, LOOPBACK_V4), None);
    }

    #[test_case("python3\n", "python3" ; "plain_name")]
    #[test_case("a\",pid=1,fd=3)\n", "a\",pid=1,fd=3)" ; "name_that_looks_like_ss_fields")]
    #[test_case("evil\u{1b}[2J\u{7}\n", "evil[2J" ; "name_with_escape_sequences")]
    #[test_case("two\nlines\n", "twolines" ; "name_with_a_newline")]
    #[test_case(
        "a\u{061C}b\u{200E}c\u{200F}d\u{202A}e\u{202E}f\u{2066}g\u{2069}h\n",
        "abcdefgh" ;
        "name_with_bidi_controls"
    )]
    fn names_the_process_that_holds_the_socket(comm: &str, name: &str) {
        let proc = TempDir::new().unwrap();
        fs::create_dir(proc.path().join(NOT_A_PROCESS)).unwrap();
        process(proc.path(), OTHER_PID, OTHER_INODE, OTHER_NAME);
        process(proc.path(), HOLDER_PID, INODE, comm);

        let expected = PortHolder {
            name: name.to_owned(),
            pid: HOLDER_PID,
        };
        assert_eq!(socket_holder(proc.path(), INODE), Some(expected));
    }

    #[test]
    fn socket_no_readable_process_holds_is_not_named() {
        let proc = TempDir::new().unwrap();
        process(proc.path(), OTHER_PID, OTHER_INODE, OTHER_NAME);

        assert_eq!(socket_holder(proc.path(), INODE), None);
    }

    #[test]
    fn endless_output_is_cut_at_the_cap() {
        let output = bounded_output(&mut Command::new(ENDLESS_OUTPUT)).unwrap();

        assert_eq!(output.len() as u64, MAX_SS_OUTPUT);
    }

    #[test_case(&SILENT_UNTIL_KILLED; "silent_until_killed")]
    #[test_case(&ENDING_UNREADY; "ending_before_it_says_so")]
    fn command_that_never_says_it_is_ready_is_given_up_on_and_reaped(args: &[&str]) {
        let (child, ready) = announcing(args);
        let process = Path::new(PROC).join(child.0.id().to_string());

        let said = line_within_deadline(ready, SILENCE);
        drop(child);

        assert_eq!(said, None);
        assert!(!process.exists(), "{NOT_REAPED}");
    }

    #[test]
    fn command_that_never_finishes_is_given_up_on() {
        let (mut child, ready) = announcing(&WAIT_THROUGH_SIGNALS);

        let said = line_within_deadline(ready, READY_DEADLINE);
        assert_eq!(
            said.as_deref().map(str::trim_end),
            Some(READY),
            "{NOT_READY}"
        );
        assert_eq!(output_within_deadline(&mut child.0), None);
    }
}
