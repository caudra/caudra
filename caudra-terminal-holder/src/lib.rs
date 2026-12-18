//! Terminals that outlive `caudra serve`. Each terminal runs inside a holder
//! process that owns its pseudo terminal, its shell, and a ring of its
//! output, and listens on `<dir>/<id>.sock`. Serve attaches over that socket
//! and attaches again after a restart. A zygote forks the holders, so each
//! costs little memory. Unix only, but for [`vt`], which `caudra serve`
//! follows every terminal's output with.

pub mod vt;

#[cfg(unix)]
mod client;
#[cfg(unix)]
mod dir;
#[cfg(unix)]
mod error;
#[cfg(unix)]
mod holder;
#[cfg(unix)]
mod input;
#[cfg(unix)]
mod launch;
#[cfg(unix)]
pub mod protocol;
#[cfg(unix)]
mod ring;
#[cfg(unix)]
mod scope;
#[cfg(unix)]
pub mod session;
#[cfg(unix)]
mod spec;
#[cfg(unix)]
#[allow(unsafe_code)]
mod sys;
#[cfg(unix)]
mod zygote;

#[cfg(unix)]
pub use client::{Attached, Event, Reader, Writer, close, connect, query, reconnect};
#[cfg(unix)]
pub use dir::{
    DirLock, Identity, close_all, close_these, holders, lock_dir, log_path, remove_stale_logs,
    secure_dir, socket_path, sockets,
};
#[cfg(unix)]
pub use error::{Error, ProtocolError, SpecError};
#[cfg(unix)]
pub use launch::{HOLD_COMMAND, hold_main, spawn};
#[cfg(unix)]
pub use protocol::{Info, InputMark, Size, VERSION};
#[cfg(unix)]
pub use scope::{Manager, Scope};
#[cfg(unix)]
pub use spec::Spec;
#[cfg(unix)]
pub fn same_user(stream: &std::os::unix::net::UnixStream) -> std::io::Result<bool> {
    Ok(sys::peer_uid(stream)? == sys::effective_uid())
}
#[cfg(unix)]
pub use zygote::{ZYGOTE_COMMAND, Zygote, zygote_main};

#[cfg(all(unix, debug_assertions))]
pub use holder::EXIT_TTL_ENV;
#[cfg(all(unix, debug_assertions))]
pub use zygote::UNANSWERED_ENV;
