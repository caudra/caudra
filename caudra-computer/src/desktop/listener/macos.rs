//! Darwin can restrict tcp.pcblist64 to this process's sockets. Instead, require one process
//! to hold both the listener and the established server fd. libproc's socket stat does not
//! report a useful uid, so bracket its fd list with the process's credentials and birth time.

use std::io;
use std::net::Ipv4Addr;
use std::time::{Duration, Instant};

use libc::proc_fdinfo;

use super::Holder;

const MAX_PROCESSES: usize = 32_768;
const MAX_FDS: usize = 16_384;
const PROBE_LIMIT: Duration = Duration::from_secs(1);
const SCANS: usize = 3;
const INCOMPLETE: &str = "the desktop socket owner could not be verified from libproc";

/// A completed TCP handshake can precede the runtime's accept(2). Only an actual fd counts.
pub fn peer(local: u16, port: u16) -> io::Result<Holder> {
    let me = rustix::process::geteuid().as_raw();
    let deadline = Instant::now() + PROBE_LIMIT;
    let check_time = || {
        if Instant::now() >= deadline {
            return Err(io::Error::new(io::ErrorKind::TimedOut, INCOMPLETE));
        }
        Ok(())
    };
    let mut processes = vec![0; MAX_PROCESSES];
    let mut fds = vec![
        proc_fdinfo {
            proc_fd: 0,
            proc_fdtype: 0
        };
        MAX_FDS
    ];
    for _ in 0..SCANS {
        let mut candidate = None;
        for &pid in kernel::processes(&mut processes)? {
            check_time()?;
            let Some(before) = kernel::owner(pid)? else {
                continue;
            };
            let mut evidence = Evidence::default();
            for fd in kernel::sockets(pid, &mut fds)? {
                check_time()?;
                if let Some(socket) = kernel::socket(pid, fd)? {
                    evidence.observe(&socket, local, port);
                }
            }
            if !evidence.listening && !evidence.accepted {
                continue;
            }
            if candidate.is_some() || Some(&before) != kernel::owner(pid)?.as_ref() {
                return Err(io::Error::other(INCOMPLETE));
            }
            candidate = Some(evidence.holder(before.uid, me));
        }
        check_time()?;
        if candidate != Some(Holder::Nobody) {
            return Ok(candidate.unwrap_or(Holder::Nobody));
        }
    }
    Ok(Holder::Nobody)
}

#[derive(Default)]
struct Evidence {
    listening: bool,
    accepted: bool,
}

impl Evidence {
    fn observe(&mut self, socket: &kernel::Socket, local: u16, port: u16) {
        if !socket.tcp() || socket.local_port != i32::from(port.to_be()) {
            return;
        }
        let address = socket.address(socket.local);
        match socket.state {
            kernel::LISTEN => {
                self.listening |= socket.remote_port == 0
                    && socket.remote == [0; 16]
                    && matches!(address, Some(Ipv4Addr::LOCALHOST | Ipv4Addr::UNSPECIFIED));
            }
            kernel::ESTABLISHED => {
                self.accepted |= socket.remote_port == i32::from(local.to_be())
                    && address == Some(Ipv4Addr::LOCALHOST)
                    && socket.address(socket.remote) == Some(Ipv4Addr::LOCALHOST);
            }
            _ => {}
        }
    }

    fn holder(&self, uid: u32, me: u32) -> Holder {
        if uid != me {
            Holder::AnotherUser
        } else if self.listening && self.accepted {
            Holder::ThisUser
        } else {
            Holder::Nobody
        }
    }
}

#[allow(unsafe_code)]
mod kernel {
    use std::io;
    use std::mem::{size_of, size_of_val, zeroed};
    use std::net::{Ipv4Addr, Ipv6Addr};
    use std::ptr;

    use libc::{proc_bsdinfo, proc_fdinfo};

    use super::INCOMPLETE;

    // Darwin <sys/proc_info.h>, not exposed by libc.
    const PROC_PIDFDSOCKETINFO: i32 = 3;
    const SOCKINFO_TCP: i32 = 2;
    const INI_IPV4: u8 = 1;
    const INI_IPV6: u8 = 2;
    const DUAL_STACK: u8 = INI_IPV4 | INI_IPV6;
    pub(super) const LISTEN: i32 = 1;
    pub(super) const ESTABLISHED: i32 = 4;

    #[derive(PartialEq, Eq)]
    pub(super) struct Owner {
        pub uid: u32,
        start: (u64, u64),
    }

    /// socket_fdinfo.psi and its soi_proto.pri_tcp union arm, including the unused tail.
    /// in_sockinfo stores the network-order port in an int, IPv4 in the last four octets.
    #[repr(C, align(8))]
    pub(super) struct Socket {
        _file_and_stat: [u8; 176],
        socket_type: i32,
        protocol: i32,
        family: i32,
        _buffers: [u8; 68],
        kind: i32,
        _reserved: u32,
        pub remote_port: i32,
        pub local_port: i32,
        _generation_and_flags: [u8; 16],
        version: u8,
        _ttl: [u8; 7],
        pub remote: [u8; 16],
        pub local: [u8; 16],
        _options: [u8; 16],
        pub state: i32,
        _tail: [u8; 444],
    }

    const _: () = assert!(size_of::<Socket>() == 792);

    impl Socket {
        pub(super) fn tcp(&self) -> bool {
            self.kind == SOCKINFO_TCP
                && self.socket_type == libc::SOCK_STREAM
                && self.protocol == libc::IPPROTO_TCP
                && matches!(self.family, libc::AF_INET | libc::AF_INET6)
        }

        pub(super) fn address(&self, bytes: [u8; 16]) -> Option<Ipv4Addr> {
            let ip = Ipv6Addr::from(bytes);
            match (self.family, self.version) {
                (libc::AF_INET | libc::AF_INET6, INI_IPV4) => ip.to_ipv4(),
                (libc::AF_INET6, DUAL_STACK) if self.state == LISTEN => ip.to_ipv4(),
                (libc::AF_INET6, INI_IPV6) => ip.to_ipv4_mapped(),
                _ => None,
            }
        }
    }

    pub(super) fn processes(buffer: &mut [i32]) -> io::Result<&[i32]> {
        // SAFETY: libproc writes at most the byte length of this initialized pid array.
        let count = unsafe {
            libc::proc_listallpids(buffer.as_mut_ptr().cast(), size_of_val(buffer) as i32)
        };
        if count <= 0 || count as usize >= buffer.len() {
            return Err(io::Error::other(INCOMPLETE));
        }
        Ok(&buffer[..count as usize])
    }

    // Processes and fds can disappear or be inaccessible. They supply no evidence; a
    // partial record instead signals an unexpected ABI, invalidating the entire scan.
    pub(super) fn owner(pid: i32) -> io::Result<Option<Owner>> {
        // SAFETY: proc_bsdinfo contains only integers and character arrays.
        let mut info: proc_bsdinfo = unsafe { zeroed() };
        let size = size_of_val(&info) as i32;
        // SAFETY: the caller supplies exactly one writable proc_bsdinfo of the advertised size.
        let n = unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDTBSDINFO,
                0,
                ptr::from_mut(&mut info).cast(),
                size,
            )
        };
        if n == 0 {
            return Ok(None);
        }
        if n != size || info.pbi_pid != pid as u32 {
            return Err(io::Error::other(INCOMPLETE));
        }
        Ok(Some(Owner {
            uid: info.pbi_uid,
            start: (info.pbi_start_tvsec, info.pbi_start_tvusec),
        }))
    }

    pub(super) fn sockets(
        pid: i32,
        buffer: &mut [proc_fdinfo],
    ) -> io::Result<impl Iterator<Item = i32>> {
        let size = size_of_val(buffer) as i32;
        // SAFETY: the initialized array has `size` writable bytes of proc_fdinfo records.
        let n = unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDLISTFDS,
                0,
                buffer.as_mut_ptr().cast(),
                size,
            )
        };
        if n < 0 || n >= size || n % libc::PROC_PIDLISTFD_SIZE != 0 {
            return Err(io::Error::other(INCOMPLETE));
        }
        Ok(buffer[..(n / libc::PROC_PIDLISTFD_SIZE) as usize]
            .iter()
            .filter(|fd| fd.proc_fdtype == libc::PROX_FDTYPE_SOCKET as u32)
            .map(|fd| fd.proc_fd))
    }

    pub(super) fn socket(pid: i32, fd: i32) -> io::Result<Option<Socket>> {
        // SAFETY: every bit pattern of the integer-only socket record is valid.
        let mut info: Socket = unsafe { zeroed() };
        let size = size_of_val(&info) as i32;
        // SAFETY: libproc has exactly `size` writable bytes. Never interpret a short record.
        let n = unsafe {
            libc::proc_pidfdinfo(
                pid,
                fd,
                PROC_PIDFDSOCKETINFO,
                ptr::from_mut(&mut info).cast(),
                size,
            )
        };
        if n != 0 && n != size {
            return Err(io::Error::other(INCOMPLETE));
        }
        Ok((n == size).then_some(info))
    }
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, TcpListener, TcpStream};
    use std::os::fd::AsRawFd;
    use std::process;

    use super::{Evidence, Holder, kernel};

    #[test]
    fn mapped_sockets_must_both_be_held_by_this_user() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST.to_ipv6_mapped(), 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let client = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        let local = client.local_addr().unwrap().port();
        let (accepted, _) = listener.accept().unwrap();
        let pid = process::id() as i32;
        let me = rustix::process::geteuid().as_raw();
        let foreign = me.wrapping_add(1);
        let listen = kernel::socket(pid, listener.as_raw_fd()).unwrap().unwrap();
        let server = kernel::socket(pid, accepted.as_raw_fd()).unwrap().unwrap();

        let mut evidence = Evidence::default();
        evidence.observe(&server, local, port);
        assert_eq!(evidence.holder(me, me), Holder::Nobody);
        assert_eq!(evidence.holder(foreign, me), Holder::AnotherUser);
        evidence.observe(&listen, local, port);
        assert_eq!(evidence.holder(foreign, me), Holder::AnotherUser);
        assert_eq!(evidence.holder(me, me), Holder::ThisUser);
    }
}
