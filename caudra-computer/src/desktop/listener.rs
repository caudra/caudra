//! Verify the other end of a loopback connection from kernel records before sending the
//! desktop password or input. The listening port alone does not identify a connection.

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;

#[cfg(target_os = "linux")]
pub use linux::peer;
#[cfg(target_os = "macos")]
pub use macos::peer;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Holder {
    /// The kernel did not provide enough evidence to identify the peer.
    Nobody,
    ThisUser,
    AnotherUser,
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, TcpListener, TcpStream};

    use super::{Holder, peer};

    #[test]
    fn a_connection_this_process_accepts_is_held_by_this_user() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        let _accepted = listener.accept().unwrap();

        let held = peer(stream.local_addr().unwrap().port(), port).unwrap();

        assert_eq!(held, Holder::ThisUser);
    }

    #[test]
    fn a_connection_nobody_accepted_has_no_known_holder() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let elsewhere = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let stream = TcpStream::connect(elsewhere.local_addr().unwrap()).unwrap();
        let _accepted = elsewhere.accept().unwrap();

        let held = peer(stream.local_addr().unwrap().port(), port).unwrap();

        assert_eq!(held, Holder::Nobody);
    }
}
