//! Who listens on a loopback port, read from the kernel's socket tables, so the desktop's password
//! and input go only to a listener this user's own process holds: the computer's runtime.

use std::fs;
use std::io;

const SOCKET_TABLES: [&str; 2] = ["/proc/net/tcp", "/proc/net/tcp6"];
const LISTENING: &str = "0A";
const PORT_SEPARATOR: char = ':';
const HEX: u32 = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Holder {
    Nobody,
    ThisUser,
    AnotherUser,
}

/// Who holds the sockets listening on `port`: this user only when every one is theirs.
pub fn holder(port: u16) -> io::Result<Holder> {
    let me = rustix::process::geteuid().as_raw();
    let mut holder = Holder::Nobody;
    for table in SOCKET_TABLES {
        let listed = match fs::read_to_string(table) {
            Ok(listed) => listed,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        for owner in owners(&listed, port) {
            if owner != me {
                return Ok(Holder::AnotherUser);
            }
            holder = Holder::ThisUser;
        }
    }
    Ok(holder)
}

/// The users owning the sockets a `/proc/net/tcp` style `table` lists as listening on `port`.
fn owners(table: &str, port: u16) -> impl Iterator<Item = u32> + '_ {
    table.lines().skip(1).filter_map(move |line| {
        let mut fields = line.split_whitespace();
        let local = fields.nth(1)?;
        let state = fields.nth(1)?;
        let uid = fields.nth(3)?;
        let (_, listening_on) = local.rsplit_once(PORT_SEPARATOR)?;
        let listens = state == LISTENING && u16::from_str_radix(listening_on, HEX).ok()? == port;
        listens.then(|| uid.parse().ok()).flatten()
    })
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, TcpListener};

    use test_case::test_case;

    use super::{Holder, holder, owners};

    const TABLE: &str = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 0100007F:1F90 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 1 1 0 100 0 0 10 0
   1: 00000000:1F90 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1001        0 2 1 0 100 0 0 10 0
   2: 0100007F:1F91 0100007F:9C40 01 00000000:00000000 00:00000000 00000000  1002        0 3 1 0 100 0 0 10 0
";
    const BOTH_OWNERS: [u32; 2] = [1000, 1001];

    #[test_case(0x1F90, &BOTH_OWNERS ; "every_listener_on_the_port")]
    #[test_case(0x1F91, &[] ; "a_connection_is_not_a_listener")]
    #[test_case(0x1F92, &[] ; "another_port")]
    fn the_owners_of_a_port_are_its_listeners(port: u16, expected: &[u32]) {
        assert_eq!(owners(TABLE, port).collect::<Vec<_>>(), expected);
    }

    #[test]
    fn a_port_this_process_listens_on_is_held_by_this_user() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();

        let held = holder(listener.local_addr().unwrap().port()).unwrap();

        assert_eq!(held, Holder::ThisUser);
    }
}
