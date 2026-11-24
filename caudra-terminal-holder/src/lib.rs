//! Terminals that outlive `caudra serve`. Each terminal runs inside a holder
//! process that owns its pseudo terminal, its shell, and a ring of its
//! output, and listens on `<dir>/<id>.sock`. Serve attaches over that socket
//! and attaches again after a restart. A zygote forks the holders, so each
//! costs little memory. Unix only.
#![cfg(unix)]

mod client;
mod dir;
mod error;
mod holder;
mod input;
mod launch;
pub mod protocol;
mod ring;
mod scope;
pub mod session;
mod spec;
mod sys;
mod zygote;

pub use client::{Attached, Event, Reader, Writer, close, connect, query, reconnect};
pub use dir::{
    DirLock, Identity, close_all, close_these, holders, lock_dir, log_path, remove_stale_logs,
    secure_dir, socket_path, sockets,
};
pub use error::{Error, ProtocolError, SpecError};
pub use launch::{HOLD_COMMAND, hold_main, spawn};
pub use protocol::{Info, InputMark, Size, VERSION};
pub use scope::{Manager, Scope};
pub use spec::Spec;
pub use zygote::{ZYGOTE_COMMAND, Zygote, zygote_main};

#[cfg(debug_assertions)]
pub use holder::EXIT_TTL_ENV;
#[cfg(debug_assertions)]
pub use zygote::UNANSWERED_ENV;
