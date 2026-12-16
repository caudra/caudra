//! Computer desktops: one VNC session per running desktop computer, kept by the server, which
//! takes the screenshots agents point into and sends their pointer and keyboard input.

pub mod budget;
#[cfg(debug_assertions)]
pub mod fake;
pub mod input;
pub mod keys;
pub mod listener;
pub mod rfb;
pub mod screen;
pub mod secret;
pub mod shots;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use caudra_storage::id::ComputerId;
use thiserror::Error;
use tokio::sync::Semaphore;

use self::input::Input;
use self::keys::KeyError;
use self::rfb::RfbDesktop;
use self::screen::{Frame, Geometry};
use self::shots::{Aim, ShotError, Shots};

/// The first display a VNC server's port stands for, `:0` on 5900.
const VNC_BASE_PORT: u16 = 5900;
/// How many screenshots are encoded at once across every desktop.
const CONCURRENT_ENCODES: usize = 2;

#[derive(Debug, Error)]
pub enum DesktopError {
    #[error("the desktop is not reachable: {0}")]
    Unreachable(String),
    #[error("the desktop sent a malformed update: {0}")]
    Malformed(String),
    #[error("the desktop's VNC connection failed: {0}")]
    Protocol(String),
    #[error("the desktop drew more than {0} pixels a second, so its session ended")]
    Flooded(u64),
    #[error("the desktop took no input for {0:?}, so its session restarts")]
    Stalled(Duration),
    #[error("the desktop did not take the input within {0:?}")]
    Expired(Duration),
    #[error(
        "the screen changed size or the desktop reconnected before the input was sent. Take a new screenshot."
    )]
    ScreenChanged,
    #[error(
        "another user's process listens on the desktop's port {0}, so Caudra does not connect to it"
    )]
    Squatted(u16),
    #[error(transparent)]
    Shot(#[from] ShotError),
    #[error(transparent)]
    Key(#[from] KeyError),
}

/// Where a running computer's desktop listens and the file holding its password.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesktopTarget {
    pub computer: ComputerId,
    /// The host's loopback port that reaches the guest's VNC server.
    pub port: u16,
    /// The guest's VNC port, which names its X display.
    pub guest_port: u16,
    pub password_file: PathBuf,
    /// The home of the image's user, whose X authority the desktop's server reads.
    pub home: Option<String>,
}

impl DesktopTarget {
    /// The X display the guest's VNC server shows, like `:1`.
    pub fn display(&self) -> String {
        format!(":{}", self.guest_port.saturating_sub(VNC_BASE_PORT))
    }
}

/// A desktop the server can look at and send input to.
#[async_trait]
pub trait Desktop: Send + Sync {
    /// The screen once the guest has caught up with the input sent so far.
    async fn frame(&self) -> Result<Frame, DesktopError>;
    /// The screen shown now, when the guest drew on it since the session connected.
    fn geometry(&self) -> Option<Geometry>;
    /// Sends `inputs`, refused when the screen shown is no longer `aimed`, the one their
    /// coordinates point into.
    async fn send(&self, inputs: Vec<Input>, aimed: Option<Geometry>) -> Result<(), DesktopError>;
}

pub type Connector = Arc<dyn Fn(&DesktopTarget) -> Arc<dyn Desktop> + Send + Sync>;
/// A desktop session and the target it was opened for.
type Session = (DesktopTarget, Arc<dyn Desktop>);

/// A screenshot as the agent receives it.
pub struct Screenshot {
    pub id: String,
    pub png: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

/// The desktops the server holds a session with, one per computer, and the screenshots taken of
/// them.
pub struct Desktops {
    connect: Connector,
    sessions: Mutex<HashMap<ComputerId, Session>>,
    shots: Mutex<Shots>,
    encodes: Semaphore,
}

impl Desktops {
    pub fn new(connect: Connector) -> Self {
        Self {
            connect,
            sessions: Mutex::default(),
            shots: Mutex::default(),
            encodes: Semaphore::new(CONCURRENT_ENCODES),
        }
    }

    /// Desktops reached over VNC on the host's loopback.
    pub fn rfb() -> Self {
        Self::new(Arc::new(|target: &DesktopTarget| {
            Arc::new(RfbDesktop::spawn(target.clone())) as Arc<dyn Desktop>
        }))
    }

    /// The session with `target`, opened now or again when the computer's desktop moved, which
    /// forgets the screenshots of the session it replaces.
    pub fn session(&self, target: &DesktopTarget) -> Arc<dyn Desktop> {
        let mut sessions = lock(&self.sessions);
        if let Some((known, desktop)) = sessions.get(&target.computer)
            && known == target
        {
            return Arc::clone(desktop);
        }
        let desktop = (self.connect)(target);
        let replaced = sessions.insert(target.computer, (target.clone(), Arc::clone(&desktop)));
        drop(sessions);
        if replaced.is_some() {
            lock(&self.shots).forget(target.computer);
        }
        desktop
    }

    /// Closes the sessions of the computers `running` leaves out and forgets their screenshots,
    /// once they stopped or are gone.
    pub fn retain(&self, running: impl Fn(ComputerId) -> bool) {
        let gone: Vec<ComputerId> = lock(&self.sessions)
            .keys()
            .copied()
            .filter(|computer| !running(*computer))
            .collect();
        for computer in gone {
            self.close(computer);
        }
    }

    /// Closes `computer`'s session and forgets its screenshots.
    pub fn close(&self, computer: ComputerId) {
        let closed = lock(&self.sessions).remove(&computer);
        lock(&self.shots).forget(computer);
        drop(closed);
    }

    /// Takes a screenshot whose longer edge is at most `max_dimension`.
    pub async fn screenshot(
        &self,
        target: &DesktopTarget,
        max_dimension: Option<u32>,
    ) -> Result<Screenshot, DesktopError> {
        let max = shots::max_dimension(max_dimension)?;
        let session = self.session(target);
        let frame = session.frame().await?;
        let geometry = frame.geometry.clone();
        let _encoding = self
            .encodes
            .acquire()
            .await
            .map_err(|error| ShotError::Encode(error.to_string()))?;
        let encoded =
            tokio::task::spawn_blocking(move || shots::encode(&frame, max, shots::MAX_PNG_BYTES))
                .await
                .map_err(|error| ShotError::Encode(error.to_string()))??;
        let mut shots = lock(&self.shots);
        if !self.holds(target, &session) {
            return Err(DesktopError::Unreachable(
                "the computer stopped while the screenshot was taken".to_owned(),
            ));
        }
        let id = shots.record(
            target.computer,
            geometry,
            encoded.width,
            encoded.height,
            Instant::now(),
        );
        Ok(Screenshot {
            id,
            png: encoded.png,
            width: encoded.width,
            height: encoded.height,
        })
    }

    /// Screenshot `id` to point into, while the screen shown is still the one it shows.
    pub fn aim(&self, target: &DesktopTarget, id: &str) -> Result<Aim, DesktopError> {
        let shown = self.session(target).geometry();
        Ok(lock(&self.shots).aim(target.computer, id, shown.as_ref(), Instant::now())?)
    }

    /// Sends `inputs`, refused when the screen shown is no longer `aimed`.
    pub async fn send(
        &self,
        target: &DesktopTarget,
        inputs: Vec<Input>,
        aimed: Option<Geometry>,
    ) -> Result<(), DesktopError> {
        self.session(target).send(inputs, aimed).await
    }

    /// The screen's size, waiting for the desktop to show it.
    pub async fn geometry(&self, target: &DesktopTarget) -> Result<Geometry, DesktopError> {
        Ok(self.session(target).frame().await?.geometry)
    }

    /// Whether `session` is still the one open with `target`.
    fn holds(&self, target: &DesktopTarget, session: &Arc<dyn Desktop>) -> bool {
        lock(&self.sessions)
            .get(&target.computer)
            .is_some_and(|(known, open)| known == target && Arc::ptr_eq(open, session))
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;

    use caudra_storage::id::ComputerId;

    use super::fake::FakeDesktop;
    use super::shots::ShotError;
    use super::{Desktop, DesktopError, DesktopTarget, Desktops};

    const PORT: u16 = 41000;
    const GUEST_PORT: u16 = 5901;
    const PASSWORD_FILE: &str = "/nonexistent/password";

    #[tokio::test]
    async fn a_moved_desktop_forgets_the_screenshots_of_its_old_session() {
        let desktops = Desktops::new(Arc::new(|_: &DesktopTarget| {
            Arc::new(FakeDesktop::default()) as Arc<dyn Desktop>
        }));
        let target = DesktopTarget {
            computer: ComputerId::generate(),
            port: PORT,
            guest_port: GUEST_PORT,
            password_file: PathBuf::from(PASSWORD_FILE),
            home: None,
        };
        let shot = desktops.screenshot(&target, None).await.unwrap();
        let moved = DesktopTarget {
            port: PORT + 1,
            ..target
        };

        let aimed = desktops.aim(&moved, &shot.id);

        assert!(matches!(
            aimed,
            Err(DesktopError::Shot(ShotError::Unknown(id))) if id == shot.id
        ));
    }
}
