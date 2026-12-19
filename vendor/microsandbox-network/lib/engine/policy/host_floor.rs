#![doc = "Added by Caudra to refuse host dials to destinations the host delivers locally."]

use std::net::IpAddr;

use super::destination::matches_group;
use crate::netstack::shared::SharedState;
use crate::policy::DestinationGroup;

pub(crate) fn admits(destination: IpAddr, shared: &SharedState) -> bool {
    floor(destination.to_canonical(), shared, route::remote)
}

fn floor(destination: IpAddr, shared: &SharedState, remote: impl FnOnce(IpAddr) -> bool) -> bool {
    matches_group(DestinationGroup::Public, destination, shared) && remote(destination)
}

#[cfg(target_os = "linux")]
mod route {
    use std::io::{self, Read};
    use std::net::IpAddr;

    use socket2::{Domain, Protocol, Socket, Type};

    const HEADER_LEN: usize = 16;
    const ROUTE_LEN: usize = 12;
    const ATTRIBUTE_LEN: usize = 4;
    const ROUTE_TYPE: usize = HEADER_LEN + 7;
    const REPLY_LEN: usize = 4096;

    pub(super) fn remote(destination: IpAddr) -> bool {
        lookup(destination).unwrap_or_else(|error| {
            tracing::warn!(%destination, %error, "host route lookup failed; refusing the connection");
            false
        })
    }

    fn lookup(destination: IpAddr) -> io::Result<bool> {
        let socket = Socket::new(
            Domain::from(libc::AF_NETLINK),
            Type::DGRAM,
            Some(Protocol::from(libc::NETLINK_ROUTE)),
        )?;
        socket.set_nonblocking(true)?;
        socket.send(&request(destination))?;
        let mut reply = [0; REPLY_LEN];
        let len = (&socket).read(&mut reply)?;
        Ok(unicast(&reply[..len]))
    }

    fn request(destination: IpAddr) -> Vec<u8> {
        let (family, address) = match destination {
            IpAddr::V4(address) => (libc::AF_INET, address.octets().to_vec()),
            IpAddr::V6(address) => (libc::AF_INET6, address.octets().to_vec()),
        };
        let attribute_len = ATTRIBUTE_LEN + address.len();
        let message_len = HEADER_LEN + ROUTE_LEN + attribute_len;
        let mut message = Vec::with_capacity(message_len);
        message.extend_from_slice(&(message_len as u32).to_ne_bytes());
        message.extend_from_slice(&libc::RTM_GETROUTE.to_ne_bytes());
        message.extend_from_slice(&(libc::NLM_F_REQUEST as u16).to_ne_bytes());
        message.resize(HEADER_LEN, 0);
        message.push(family as u8);
        message.push((address.len() * u8::BITS as usize) as u8);
        message.resize(HEADER_LEN + ROUTE_LEN, 0);
        message.extend_from_slice(&(attribute_len as u16).to_ne_bytes());
        message.extend_from_slice(&libc::RTA_DST.to_ne_bytes());
        message.extend_from_slice(&address);
        message
    }

    fn unicast(reply: &[u8]) -> bool {
        let len = reply
            .first_chunk::<4>()
            .map(|bytes| u32::from_ne_bytes(*bytes) as usize);
        let kind = reply
            .get(4..6)
            .and_then(|bytes| <[u8; 2]>::try_from(bytes).ok())
            .map(u16::from_ne_bytes);
        kind == Some(libc::RTM_NEWROUTE)
            && len.is_some_and(|len| (HEADER_LEN + ROUTE_LEN..=reply.len()).contains(&len))
            && reply[ROUTE_TYPE] == libc::RTN_UNICAST
    }

    #[cfg(test)]
    mod tests {
        use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

        use super::{HEADER_LEN, ROUTE_LEN, ROUTE_TYPE, remote, request, unicast};

        const NLMSG_ERROR: u16 = libc::NLMSG_ERROR as u16;

        fn reply(kind: u16, route_type: u8) -> Vec<u8> {
            let mut reply = vec![0; HEADER_LEN + ROUTE_LEN];
            reply[..4].copy_from_slice(&((HEADER_LEN + ROUTE_LEN) as u32).to_ne_bytes());
            reply[4..6].copy_from_slice(&kind.to_ne_bytes());
            reply[ROUTE_TYPE] = route_type;
            reply
        }

        #[test]
        fn only_a_unicast_route_reply_counts_as_remote() {
            assert!(unicast(&reply(libc::RTM_NEWROUTE, libc::RTN_UNICAST)));
            for route_type in [
                libc::RTN_LOCAL,
                libc::RTN_BROADCAST,
                libc::RTN_ANYCAST,
                libc::RTN_MULTICAST,
                libc::RTN_BLACKHOLE,
                libc::RTN_UNREACHABLE,
                libc::RTN_PROHIBIT,
            ] {
                assert!(!unicast(&reply(libc::RTM_NEWROUTE, route_type)));
            }
            assert!(!unicast(&reply(NLMSG_ERROR, libc::RTN_UNICAST)));
            let complete = reply(libc::RTM_NEWROUTE, libc::RTN_UNICAST);
            assert!(!unicast(&complete[..ROUTE_TYPE]));
            assert!(!unicast(&[]));
            let mut overstated = complete.clone();
            overstated[..4].copy_from_slice(&(complete.len() as u32 + 1).to_ne_bytes());
            assert!(!unicast(&overstated));
        }

        #[test]
        fn requests_name_one_destination_in_its_family() {
            for (destination, family, address) in [
                (
                    IpAddr::V4(Ipv4Addr::new(192, 0, 2, 7)),
                    libc::AF_INET,
                    vec![192, 0, 2, 7],
                ),
                (
                    IpAddr::V6(Ipv6Addr::LOCALHOST),
                    libc::AF_INET6,
                    Ipv6Addr::LOCALHOST.octets().to_vec(),
                ),
            ] {
                let message = request(destination);
                let attribute = HEADER_LEN + ROUTE_LEN;
                assert_eq!(message.len(), attribute + 4 + address.len());
                assert_eq!(message[..4], (message.len() as u32).to_ne_bytes());
                assert_eq!(message[4..6], libc::RTM_GETROUTE.to_ne_bytes());
                assert_eq!(message[HEADER_LEN], family as u8);
                assert_eq!(
                    usize::from(message[HEADER_LEN + 1]),
                    address.len() * u8::BITS as usize
                );
                assert_eq!(
                    message[attribute + 2..attribute + 4],
                    libc::RTA_DST.to_ne_bytes()
                );
                assert_eq!(message[attribute + 4..], address[..]);
            }
        }

        #[test]
        fn the_kernel_reports_loopback_destinations_as_local() {
            for destination in [
                IpAddr::V4(Ipv4Addr::LOCALHOST),
                IpAddr::V4(Ipv4Addr::new(127, 3, 2, 1)),
                IpAddr::V6(Ipv6Addr::LOCALHOST),
            ] {
                assert!(!remote(destination), "{destination}");
            }
        }
    }
}

#[cfg(not(target_os = "linux"))]
mod route {
    use std::net::IpAddr;

    pub(super) fn remote(destination: IpAddr) -> bool {
        if_addrs::get_if_addrs().is_ok_and(|interfaces| {
            interfaces
                .iter()
                .all(|interface| interface.ip().to_canonical() != destination)
        })
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::net::{IpAddr, Ipv4Addr};

    use super::floor;
    use crate::netstack::shared::SharedState;

    const GATEWAY: Ipv4Addr = Ipv4Addr::new(100, 96, 0, 1);
    const PUBLIC: [&str; 3] = ["1.1.1.1", "2606:4700:4700::1111", "::ffff:1.1.1.1"];
    const PROTECTED: [&str; 14] = [
        "100.96.0.1",
        "127.0.0.1",
        "::1",
        "::ffff:127.0.0.1",
        "0.0.0.0",
        "::",
        "10.0.0.1",
        "172.16.0.1",
        "192.168.1.1",
        "169.254.169.254",
        "fe80::1",
        "fd42:6d73:62::1",
        "224.0.0.1",
        "ff02::1",
    ];

    fn shared() -> SharedState {
        let shared = SharedState::new(4);
        shared.set_gateway_ips(Some(GATEWAY), None);
        shared
    }

    fn admitted(address: &str, shared: &SharedState, remote: bool) -> (bool, bool) {
        let consulted = Cell::new(false);
        let destination = address.parse::<IpAddr>().unwrap().to_canonical();
        let admitted = floor(destination, shared, |_| {
            consulted.set(true);
            remote
        });
        (admitted, consulted.get())
    }

    #[test]
    fn a_public_destination_passes_only_while_the_host_routes_it_away() {
        let shared = shared();
        for address in PUBLIC {
            assert_eq!(admitted(address, &shared, true), (true, true), "{address}");
            assert_eq!(
                admitted(address, &shared, false),
                (false, true),
                "{address}"
            );
        }
    }

    #[test]
    fn gateway_and_protected_destinations_are_refused_without_a_route_lookup() {
        let shared = shared();
        for address in PROTECTED {
            assert_eq!(
                admitted(address, &shared, true),
                (false, false),
                "{address}"
            );
        }
    }
}
