use std::sync::{Arc, Weak};

use flume::{SendError, Sender, TrySendError, WeakSender};

use crate::Envelope;

use super::SessionEvents;

#[derive(Debug, Clone)]
pub struct EnvelopeSender(Destination);

#[derive(Debug, Clone)]
enum Destination {
    Channel(Sender<Envelope>),
    Session(Arc<Publisher>),
    /// The events of a session someone else publishes for, which outlive this sender.
    Beside(SessionEvents),
}

#[derive(Debug)]
struct Publisher(SessionEvents);

impl Drop for Publisher {
    fn drop(&mut self) {
        self.0.close();
    }
}

#[derive(Clone)]
pub struct WeakEnvelopeSender(WeakDestination);

#[derive(Clone)]
enum WeakDestination {
    Channel(WeakSender<Envelope>),
    Session(Weak<Publisher>),
    /// Holding it never keeps the events open, so it always upgrades; a send after the session
    /// closed them fails.
    Beside(SessionEvents),
}

impl EnvelopeSender {
    pub(super) fn session(events: SessionEvents) -> Self {
        Self(Destination::Session(Arc::new(Publisher(events))))
    }

    pub(super) fn beside(events: SessionEvents) -> Self {
        Self(Destination::Beside(events))
    }

    pub fn send(&self, envelope: Envelope) -> Result<(), Box<SendError<Envelope>>> {
        match &self.0 {
            Destination::Channel(sender) => sender.send(envelope).map_err(Box::new),
            Destination::Session(publisher) => publisher.0.publish(envelope),
            Destination::Beside(events) => events.publish(envelope),
        }
    }

    pub fn try_send(&self, envelope: Envelope) -> Result<(), Box<TrySendError<Envelope>>> {
        match &self.0 {
            Destination::Channel(sender) => sender.try_send(envelope).map_err(Box::new),
            Destination::Session(_) | Destination::Beside(_) => self
                .send(envelope)
                .map_err(|error| Box::new(TrySendError::Disconnected(error.0))),
        }
    }

    pub async fn send_async(&self, envelope: Envelope) -> Result<(), Box<SendError<Envelope>>> {
        match &self.0 {
            Destination::Channel(sender) => sender.send_async(envelope).await.map_err(Box::new),
            Destination::Session(_) | Destination::Beside(_) => self.send(envelope),
        }
    }

    pub fn downgrade(&self) -> WeakEnvelopeSender {
        WeakEnvelopeSender(match &self.0 {
            Destination::Channel(sender) => WeakDestination::Channel(sender.downgrade()),
            Destination::Session(publisher) => WeakDestination::Session(Arc::downgrade(publisher)),
            Destination::Beside(events) => WeakDestination::Beside(events.clone()),
        })
    }
}

impl From<Sender<Envelope>> for EnvelopeSender {
    fn from(sender: Sender<Envelope>) -> Self {
        Self(Destination::Channel(sender))
    }
}

impl WeakEnvelopeSender {
    pub fn upgrade(&self) -> Option<EnvelopeSender> {
        Some(EnvelopeSender(match &self.0 {
            WeakDestination::Channel(sender) => Destination::Channel(sender.upgrade()?),
            WeakDestination::Session(publisher) => Destination::Session(publisher.upgrade()?),
            WeakDestination::Beside(events) => Destination::Beside(events.clone()),
        }))
    }
}
