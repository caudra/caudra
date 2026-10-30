/// Lets go of `lease` on a thread of its own, since letting go of the last
/// share of a session's lease takes the lock every lease shares, which
/// another process may hold.
pub(crate) fn let_go_off_loop<Lease: Send + 'static>(lease: Lease) {
    smol::unblock(move || drop(lease)).detach();
}

/// Holds `Lease` for whatever owns this guard, an async task above all, and
/// lets go of it through [`let_go_off_loop`] however that owner ends, so a
/// finished or cancelled task never blocks an executor thread on it.
pub(crate) struct LetGoOffLoop<Lease: Send + 'static>(Option<Lease>);

impl<Lease: Send + 'static> LetGoOffLoop<Lease> {
    pub(crate) fn new(lease: Lease) -> Self {
        Self(Some(lease))
    }
}

impl<Lease: Send + 'static> Drop for LetGoOffLoop<Lease> {
    fn drop(&mut self) {
        if let Some(lease) = self.0.take() {
            let_go_off_loop(lease);
        }
    }
}
