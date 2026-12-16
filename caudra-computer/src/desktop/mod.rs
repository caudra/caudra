//! Computer desktops: one VNC session per running desktop computer, kept by the server, which
//! takes the screenshots agents point into and sends their pointer and keyboard input.

#[cfg(debug_assertions)]
pub mod fake;
pub mod input;
pub mod keys;
pub mod rfb;
pub mod screen;
pub mod secret;
pub mod shots;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

use async_trait::async_trait;
use caudra_storage::id::ComputerId;
use thiserror::Error;

use self::input::{Input, Point};
use self::keys::KeyError;
use self::rfb::RfbDesktop;
use self::screen::{Frame, Geometry};
use self::shots::{ShotError, Shots};

/// The first display a VNC server's port stands for, `:0` on 5900.
const VNC_BASE_PORT: u16 = 5900;

#[derive(Debug, Error)]
pub enum DesktopError {
    #[error("the desktop is not reachable: {0}")]
    Unreachable(String),
    #[error("the desktop sent a malformed update: {0}")]
    Malformed(String),
    #[error("the desktop's VNC connection failed: {0}")]
    Protocol(String),
    #[error("the desktop sent more than {0} updates a second")]
    Flooded(u32),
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
    /// The screen's size now, when it is known.
    fn geometry(&self) -> Option<Geometry>;
    async fn send(&self, inputs: Vec<Input>) -> Result<(), DesktopError>;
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
}

impl Desktops {
    pub fn new(connect: Connector) -> Self {
        Self {
            connect,
            sessions: Mutex::default(),
            shots: Mutex::default(),
        }
    }

    /// Desktops reached over VNC on the host's loopback.
    pub fn rfb() -> Self {
        Self::new(Arc::new(|target: &DesktopTarget| {
            Arc::new(RfbDesktop::spawn(target.clone())) as Arc<dyn Desktop>
        }))
    }

    /// The session with `target`, opened now or again when the computer's desktop moved.
    pub fn session(&self, target: &DesktopTarget) -> Arc<dyn Desktop> {
        let mut sessions = lock(&self.sessions);
        if let Some((known, desktop)) = sessions.get(&target.computer)
            && known == target
        {
            return Arc::clone(desktop);
        }
        let desktop = (self.connect)(target);
        sessions.insert(target.computer, (target.clone(), Arc::clone(&desktop)));
        desktop
    }

    /// Closes the sessions of the computers `running` leaves out and forgets their screenshots,
    /// once they stopped or are gone.
    pub fn retain(&self, running: impl Fn(ComputerId) -> bool) {
        let mut sessions = lock(&self.sessions);
        let gone: Vec<ComputerId> = sessions
            .keys()
            .copied()
            .filter(|computer| !running(*computer))
            .collect();
        let mut shots = lock(&self.shots);
        for computer in gone {
            sessions.remove(&computer);
            shots.forget(computer);
        }
    }

    /// Takes a screenshot whose longer edge is at most `max_dimension`.
    pub async fn screenshot(
        &self,
        target: &DesktopTarget,
        max_dimension: Option<u32>,
    ) -> Result<Screenshot, DesktopError> {
        let max = shots::max_dimension(max_dimension)?;
        let frame = self.session(target).frame().await?;
        let geometry = frame.geometry.clone();
        let encoded = tokio::task::spawn_blocking(move || shots::encode(&frame, max))
            .await
            .map_err(|error| ShotError::Encode(error.to_string()))??;
        let id = lock(&self.shots).record(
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

    /// The desktop pixel under (`x`, `y`) of screenshot `id`.
    pub fn point(
        &self,
        target: &DesktopTarget,
        id: &str,
        x: u32,
        y: u32,
    ) -> Result<Point, DesktopError> {
        let geometry = self.session(target).geometry().ok_or_else(|| {
            DesktopError::Unreachable("the desktop has not shown its screen yet".to_owned())
        })?;
        Ok(lock(&self.shots).point(target.computer, id, x, y, &geometry, Instant::now())?)
    }

    pub async fn send(
        &self,
        target: &DesktopTarget,
        inputs: Vec<Input>,
    ) -> Result<(), DesktopError> {
        self.session(target).send(inputs).await
    }

    /// The screen's size, waiting for the desktop to show it.
    pub async fn geometry(&self, target: &DesktopTarget) -> Result<Geometry, DesktopError> {
        Ok(self.session(target).frame().await?.geometry)
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}
