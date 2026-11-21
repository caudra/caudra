use async_io::Timer;
use futures::future::BoxFuture;
use std::{sync::Mutex, time::Instant};

use crate::{
    CloseCode, LinkError, Result,
    control::{Control, Heartbeat, PING_INTERVAL},
    handshake::{CLOSE_DEADLINE, HANDSHAKE_DEADLINE},
};

pub(crate) trait Clock: Send + Sync {
    fn now(&self) -> Instant;
    fn until(&self, deadline: Instant) -> BoxFuture<'_, ()>;
}

pub(crate) struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }
    fn until(&self, deadline: Instant) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            Timer::at(deadline).await;
        })
    }
}

pub(crate) struct Liveness {
    clock: Box<dyn Clock>,
    heartbeat: Mutex<Heartbeat>,
}

impl Liveness {
    pub(crate) fn new(clock: Box<dyn Clock>) -> Self {
        Self {
            heartbeat: Mutex::new(Heartbeat::new(clock.now())),
            clock,
        }
    }

    pub(crate) fn progress(&self) -> Result<()> {
        self.heartbeat
            .lock()
            .map_err(|_| LinkError::Closed(CloseCode::ProtocolError))?
            .progress(self.clock.now());
        Ok(())
    }

    pub(crate) async fn run(&self, control: &Control) -> Result<()> {
        loop {
            let next = self.clock.now() + PING_INTERVAL;
            self.clock.until(next).await;
            if let Some(message) = self
                .heartbeat
                .lock()
                .map_err(|_| LinkError::Closed(CloseCode::ProtocolError))?
                .tick(self.clock.now())?
            {
                control.outgoing.push(message)?;
            }
        }
    }

    pub(crate) async fn close_deadline(&self) {
        self.clock
            .until(self.clock.now() + HANDSHAKE_DEADLINE)
            .await;
    }

    /// Resolves once a link closing now has had [`CLOSE_DEADLINE`] to close
    /// its transport.
    pub(crate) async fn closing_deadline(&self) {
        self.clock.until(self.clock.now() + CLOSE_DEADLINE).await;
    }
}
