//! Work that is a transaction of its own, or a part of the one already open,
//! so stores of one database can change together.

use std::ops::Deref;

use rusqlite::{Connection, Error, Transaction, TransactionBehavior};

pub(crate) enum Scope<'a> {
    Own(Transaction<'a>),
    Joined(&'a Connection),
}

impl<'a> Scope<'a> {
    pub(crate) fn open(
        connection: &'a Connection,
        behavior: TransactionBehavior,
    ) -> Result<Self, Error> {
        if !connection.is_autocommit() {
            return Ok(Self::Joined(connection));
        }
        Transaction::new_unchecked(connection, behavior).map(Self::Own)
    }

    /// Commits a transaction of its own; a joined one commits with its owner.
    pub(crate) fn commit(self) -> Result<(), Error> {
        match self {
            Self::Own(transaction) => transaction.commit(),
            Self::Joined(_) => Ok(()),
        }
    }
}

impl Deref for Scope<'_> {
    type Target = Connection;

    fn deref(&self) -> &Connection {
        match self {
            Self::Own(transaction) => transaction,
            Self::Joined(connection) => connection,
        }
    }
}
