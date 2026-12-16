//! Who holds the other end of a loopback connection, read from the kernel's socket tables, so the
//! desktop's password and input go only to a socket this user's own process accepted: the
//! computer's runtime. The kernel gives an accepted socket the owner of the listener it came from.

use std::fs;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::str;

const SOCKET_TABLES: [&str; 2] = ["/proc/net/tcp", "/proc/net/tcp6"];
const LISTENING: &str = "0A";
const ESTABLISHED: &str = "01";
const PORT_SEPARATOR: char = ':';
const HEX: u32 = 16;
/// The tables print an address as 32-bit words in the host's byte order, eight hex digits each.
const WORD_DIGITS: usize = 8;
const WORD_BYTES: usize = 4;
const IPV4_WORDS: usize = 1;
const IPV6_WORDS: usize = 4;
/// The address the desktop's connection runs between on both ends.
const LOOPBACK: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Holder {
    /// No socket of the connection's other end is listed, so its owner is unknown.
    Nobody,
    ThisUser,
    AnotherUser,
}

/// Who accepted the connection from the host's loopback port `local` to its loopback port `port`:
/// this user only when the accepted socket and every listener on `port` are theirs.
pub fn peer(local: u16, port: u16) -> io::Result<Holder> {
    let me = rustix::process::geteuid().as_raw();
    let mut accepted = None;
    for table in SOCKET_TABLES {
        let listed = match fs::read_to_string(table) {
            Ok(listed) => listed,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        for row in rows(&listed) {
            if row.state == LISTENING && row.local.1 == port && row.uid != me {
                return Ok(Holder::AnotherUser);
            }
            if row.state == ESTABLISHED
                && row.local == (LOOPBACK, port)
                && row.remote == (LOOPBACK, local)
            {
                accepted = Some(row.uid);
            }
        }
    }
    Ok(match accepted {
        None => Holder::Nobody,
        Some(uid) if uid == me => Holder::ThisUser,
        Some(_) => Holder::AnotherUser,
    })
}

struct Row<'a> {
    local: (IpAddr, u16),
    remote: (IpAddr, u16),
    state: &'a str,
    uid: u32,
}

/// The rows of a `/proc/net/tcp` style `table` whose addresses parse, with IPv4-mapped IPv6
/// addresses read as IPv4.
fn rows(table: &str) -> impl Iterator<Item = Row<'_>> {
    table.lines().skip(1).filter_map(|line| {
        let mut fields = line.split_whitespace();
        let local = address(fields.nth(1)?)?;
        let remote = address(fields.next()?)?;
        let state = fields.next()?;
        let uid = fields.nth(3)?.parse().ok()?;
        Some(Row {
            local,
            remote,
            state,
            uid,
        })
    })
}

fn address(field: &str) -> Option<(IpAddr, u16)> {
    let (hex, port) = field.split_once(PORT_SEPARATOR)?;
    let mut bytes = [0; IPV6_WORDS * WORD_BYTES];
    let words = hex.len() / WORD_DIGITS;
    if hex.len() % WORD_DIGITS != 0 || !matches!(words, IPV4_WORDS | IPV6_WORDS) {
        return None;
    }
    let (slots, _) = bytes.as_chunks_mut::<WORD_BYTES>();
    let (digit_groups, _) = hex.as_bytes().as_chunks::<WORD_DIGITS>();
    for (word, digits) in slots.iter_mut().zip(digit_groups) {
        let value = u32::from_str_radix(str::from_utf8(digits).ok()?, HEX).ok()?;
        *word = value.to_ne_bytes();
    }
    let ip = match words {
        IPV4_WORDS => {
            let [a, b, c, d, ..] = bytes;
            IpAddr::V4(Ipv4Addr::new(a, b, c, d))
        }
        _ => {
            let ip = Ipv6Addr::from(bytes);
            ip.to_ipv4_mapped().map_or(IpAddr::V6(ip), IpAddr::V4)
        }
    };
    Some((ip, u16::from_str_radix(port, HEX).ok()?))
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, TcpListener, TcpStream};

    use test_case::test_case;

    use super::{Holder, WORD_BYTES, address, peer};

    const PORT: u16 = 0x1F90;

    fn word(ip: Ipv4Addr) -> String {
        format!("{:08X}", u32::from_ne_bytes(ip.octets()))
    }

    fn mapped(ip: Ipv4Addr) -> String {
        ip.to_ipv6_mapped()
            .octets()
            .as_chunks::<WORD_BYTES>()
            .0
            .iter()
            .map(|chunk| format!("{:08X}", u32::from_ne_bytes(*chunk)))
            .collect()
    }

    #[test_case(format!("{}:1F90", word(Ipv4Addr::LOCALHOST)), Some((IpAddr::V4(Ipv4Addr::LOCALHOST), PORT)) ; "loopback")]
    #[test_case(format!("{}:1F90", mapped(Ipv4Addr::LOCALHOST)), Some((IpAddr::V4(Ipv4Addr::LOCALHOST), PORT)) ; "ipv4_mapped_loopback")]
    #[test_case(format!("{}:1F90", "0".repeat(32)), Some((IpAddr::V6(Ipv6Addr::UNSPECIFIED), PORT)) ; "any_ipv6_address")]
    #[test_case("0100007F".to_owned(), None ; "no_port")]
    #[test_case("0100007:1F90".to_owned(), None ; "a_short_word")]
    #[test_case("0100007F0100007F:1F90".to_owned(), None ; "two_words")]
    fn addresses_parse_in_the_hosts_byte_order(field: String, expected: Option<(IpAddr, u16)>) {
        assert_eq!(address(&field), expected);
    }

    #[test]
    fn a_connection_this_process_accepts_is_held_by_this_user() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();

        let held = peer(stream.local_addr().unwrap().port(), port).unwrap();

        assert_eq!(held, Holder::ThisUser);
    }

    #[test]
    fn a_connection_nobody_accepted_has_no_known_holder() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let elsewhere = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let stream = TcpStream::connect(elsewhere.local_addr().unwrap()).unwrap();

        let held = peer(stream.local_addr().unwrap().port(), port).unwrap();

        assert_eq!(held, Holder::Nobody);
    }
}
