//! Points in the memory sync, the mail hub and the spaces where a debug build's
//! test runs its own work: another writer racing the step, a step failing
//! there, or a process dying there. Release builds pass every point by.

#[cfg(debug_assertions)]
use std::cell::RefCell;
use std::io;

/// A point a test may stop at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    /// A Forget committed its intent and has not erased anything yet.
    ForgetIntended,
    /// A memory group wrote its files and has not recorded them yet.
    GroupWritten,
    /// The node's sync read a note it is about to queue for its hub.
    CollectRead,
    /// The hub's sync read a note it is about to record as a version.
    RefreshRead,
    /// The note editor read the file but has not rechecked its revision.
    EditorRead,
    /// One reviewed bulk item committed; the next has not started its transfer.
    ReviewedMoveTransferred,
    MoveCaptured,
    MovePublished,
    /// A reconcile read the notes it is about to record in the journal.
    ReconcileRead,
    /// A step read the spaces and has not used them yet.
    SpacesRead,
    /// What spaces spent in one period was read, and the next not yet.
    SpendRead,
}

#[cfg(debug_assertions)]
type Hook = Box<dyn FnOnce() -> io::Result<()>>;

#[cfg(debug_assertions)]
thread_local! {
    static HOOKS: RefCell<Vec<(Fault, Hook)>> = const { RefCell::new(Vec::new()) };
}

/// Runs `hook` the next time this thread reaches `fault`. The step fails
/// with the error the hook returns.
#[cfg(debug_assertions)]
pub fn at(fault: Fault, hook: impl FnOnce() -> io::Result<()> + 'static) {
    HOOKS.with_borrow_mut(|hooks| hooks.push((fault, Box::new(hook))));
}

/// Runs the hook a test set for `fault` on this thread, once.
pub fn reached(fault: Fault) -> io::Result<()> {
    #[cfg(debug_assertions)]
    {
        let hook = HOOKS.with_borrow_mut(|hooks| {
            let index = hooks.iter().position(|(at, _)| *at == fault)?;
            Some(hooks.remove(index).1)
        });
        if let Some(hook) = hook {
            return hook();
        }
    }
    #[cfg(not(debug_assertions))]
    let _ = fault;
    Ok(())
}
