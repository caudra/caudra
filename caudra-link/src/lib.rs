mod channel;
mod clock;
pub mod control;
mod error;
mod handshake;
mod hybrid;
pub mod identity;
pub mod invitation;
mod link;
mod secure;
#[cfg(debug_assertions)]
pub mod testing;
pub mod transport;
pub mod trust;

pub use caudra_terminal_host::todos;
pub use channel::Channel;
pub use error::{CloseCode, LinkError, Result};
pub use handshake::{
    Acceptor, CLOSE_DEADLINE, HANDSHAKE_DEADLINE, HubAuthenticator, MAX_HANDSHAKES, MAX_LINKS,
    Mode, Session,
};
pub use identity::{NodeId, NodeIdentity, PublicIdentity, PublicKey};
pub use invitation::{ComputerInvitation, Invitation};
pub use link::{
    Acting, ChannelKind, ChannelPolicy, Driver, Link, LinkOptions, MAX_DATA_STREAMS, MAX_STREAMS,
    Negotiated, OpenHeader, Responder,
};
pub use secure::REKEY_BYTES;
pub use trust::{
    AddressKind, ComputerHub, Enrollment, HubAddress, HubPin, HubPins, HubTrust, Management,
    TrustState,
};

pub const WIRE_VERSION: u16 = 12;
/// The messages between a hub, a machine that forwards to its computers, and Caudra inside a
/// computer. Their builds may differ while this matches.
pub const COMPUTER_PROTOCOL_VERSION: u16 = 1;
pub const MAX_RECORD: usize = 65_535;
pub const MAX_PLAINTEXT: usize = 16 * 1024;
pub const MAX_HANDSHAKE: usize = 4096;
pub const MAX_PENDING_OUTPUT: usize = 128 * 1024;
pub const PIPE_CAPACITY: usize = 256 * 1024;

#[cfg(test)]
mod conformance;
