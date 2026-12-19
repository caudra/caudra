//! Computer desktops: one VNC session per running desktop computer, kept by the server, which
//! takes the screenshots agents point into and sends their pointer and keyboard input.

pub mod a11y;
pub mod budget;
pub mod changes;
pub mod control;
#[cfg(debug_assertions)]
pub mod fake;
pub mod input;
pub mod keys;
pub mod listener;
pub mod patch;
pub mod rfb;
pub mod screen;
pub mod secret;
pub mod shots;
pub mod stream;
pub mod windows;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use caudra_config::computers::MAX_SCREENSHOT_PNG_BYTES;
use caudra_storage::id::ComputerId;
use thiserror::Error;
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard, OwnedSemaphorePermit, Semaphore};
use tokio::task::spawn_blocking;
use tokio::time::sleep;

use self::a11y::{A11yError, Made, Observation, Observations, Shown, Tree};
use self::changes::{Baselines, Look};
use self::control::{AgentCursor, Controls, Fence, HoldError, Refusal, Writer};
use self::input::{Input, Point};
use self::keys::KeyError;
use self::patch::{Animated, Change, TargetCheck};
use self::rfb::RfbDesktop;
use self::screen::{Cursor, Frame, Geometry, MAX_DIMENSION, MIN_REQUESTED_EDGE, Rect};
use self::shots::{Aim, ShotError, Shots, Taken, Unfelt};
use self::windows::{DesktopContext, Read, View, WindowsError};
use crate::registry::Readiness;

/// The first display a VNC server's port stands for, `:0` on 5900.
const VNC_BASE_PORT: u16 = 5900;
/// How many screenshots are encoded at once across every desktop.
const CONCURRENT_ENCODES: usize = 2;
pub const NO_SESSION: &str = "the desktop has no session open. Take a screenshot first.";
const NOT_SERIALIZED: &str = "the call holds another desktop's input than the one it sends to";
pub const CARET_SIZED: &str =
    "Only a caret-sized area changed. Take a screenshot to see the effect.";
/// How often, and how many times, the screen around a target that changed since its screenshot
/// is looked at again before the call is refused, so a caret blinking once a second shows itself.
const ANIMATION_SAMPLE: Duration = Duration::from_millis(100);
const ANIMATION_SAMPLES: usize = 13;

#[derive(Debug, Error)]
pub enum DesktopError {
    #[error("the desktop is not reachable: {0}")]
    Unreachable(String),
    #[error("the desktop sent a malformed update: {0}")]
    Malformed(String),
    #[error("the desktop's VNC connection failed: {0}")]
    Protocol(&'static str),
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
        "the screen changed size, the desktop reconnected, or the computer stopped while the screenshot was taken. Take a new one."
    )]
    ShotOutdated,
    #[error(
        "another user's process listens on the desktop's port {0}, so Caudra does not connect to it"
    )]
    Squatted(u16),
    #[error(
        "the user took control of the desktop since this call was checked or its screenshot taken, so no input was sent. Take a new screenshot once they hand it back."
    )]
    TookControl,
    #[error(
        "the user controls the desktop, so no input was sent. Ask for it with handoff, which waits until they hand it back."
    )]
    UserHolds,
    #[error(
        "the screen around the target no longer looks as screenshot `{0}` showed it, so no input was sent. Take a new screenshot."
    )]
    TargetChanged(String),
    #[error(
        "the screen around the target keeps changing on its own, so it cannot be told whether it still looks as screenshot `{0}` showed it, and no input was sent. Take a new screenshot once it is still."
    )]
    Animating(String),
    #[error(
        "the desktop did not redraw its screen in time, so the screen could not be read. Take a new screenshot."
    )]
    Unsettled,
    #[error(
        "the same call on the same spot changed nothing larger than a caret last time, and the screen has not changed since, so it was not sent again. Take a new screenshot and try something else."
    )]
    Repeated,
    #[error(
        "a desktop takes a size with even sides of {min} to {max} pixels, and at most 3840×2160 in all, so {0}×{1} was not asked for",
        min = MIN_REQUESTED_EDGE,
        max = MAX_DIMENSION
    )]
    Size(u16, u16),
    #[error("the desktop did not change size: {0}")]
    NotResized(String),
    #[error(transparent)]
    Hold(#[from] HoldError),
    #[error(transparent)]
    Shot(#[from] ShotError),
    #[error(transparent)]
    Key(#[from] KeyError),
    #[error(transparent)]
    A11y(#[from] A11yError),
}

impl From<Refusal> for DesktopError {
    fn from(refusal: Refusal) -> Self {
        match refusal {
            Refusal::TookControl => Self::TookControl,
            Refusal::UserHolds => Self::UserHolds,
        }
    }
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
    /// The image's accessibility helper, which reads the active window's elements.
    pub a11y: Option<String>,
    /// Whether that helper also lists the desktop's windows.
    pub windows: bool,
    /// The boot of the desktop, which a session that fails marks not ready.
    pub readiness: Option<Readiness>,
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
    /// The screen as the guest drew all of it again after this call asked, once it then sent
    /// nothing for a moment. [`DesktopError::Unsettled`] when it did not redraw in time.
    async fn frame(&self) -> Result<Frame, DesktopError>;
    /// The screen shown now, when the guest drew on it since the session connected.
    fn geometry(&self) -> Option<Geometry>;
    /// The screen drawn so far, without waiting for it to settle. None while not connected.
    async fn picture(&self) -> Option<Frame>;
    /// The pointer's image as the guest gives it, which screenshots leave out.
    fn cursor(&self) -> Option<Arc<Cursor>> {
        None
    }
    /// Sends `inputs`, refused when the screen shown is no longer the one `check` aims into, or
    /// no longer looks as it showed it around the targets, checked right before the first goes
    /// out, and cut short the moment `fence` falls: none of them is written after it.
    async fn send(
        &self,
        inputs: Vec<Input>,
        check: Option<TargetCheck>,
        fence: Option<Fence>,
    ) -> Result<(), DesktopError>;
    /// Asks the guest for a `width` by `height` screen, refused once `fence` falls, which the
    /// session then asks for again whenever it connects.
    async fn resize(
        &self,
        width: u16,
        height: u16,
        fence: Option<Fence>,
    ) -> Result<(), DesktopError>;
    /// Asks for a `width` by `height` screen whenever the session connects, as a session asked
    /// for one before this one opened.
    fn keep_size(&self, width: u16, height: u16);
    /// The size the session asks for whenever it connects: the one it was last given, or the
    /// one the guest changed to on its own since.
    fn kept_size(&self) -> Option<(u16, u16)> {
        None
    }
    /// Ends the session at once, whoever still holds it.
    fn close(&self);
}

pub type Connector = Arc<dyn Fn(&DesktopTarget) -> Arc<dyn Desktop> + Send + Sync>;
/// A desktop session and the target it was opened for.
type Session = (DesktopTarget, Arc<dyn Desktop>);

/// A screenshot as the agent receives it: a PNG, or none when the screen looked as it did in
/// screenshot `unchanged_since`, whose PNG the agent already has.
#[derive(Debug)]
pub struct Screenshot {
    pub id: String,
    pub png: Option<Vec<u8>>,
    pub unchanged_since: Option<String>,
    pub width: u32,
    pub height: u32,
    /// The screen it shows.
    pub geometry: Geometry,
}

/// Who is shown the windows beside a screenshot, and how: agent `session` and its `run`,
/// whether this answer becomes the caller's baseline for what changed, the compact form an
/// input's screenshot carries, and the processes whose window titles it may show, when not all.
pub struct Viewing<'a> {
    pub session: &'a str,
    pub run: Option<&'a str>,
    pub advance: bool,
    pub compact: bool,
    pub titled: Option<&'a [u32]>,
}

/// An observation of a desktop's active window: its elements as the agent is shown them, and the
/// screenshot their centers count in.
#[derive(Debug)]
pub struct Observed {
    pub id: String,
    pub screenshot: Screenshot,
    pub elements: Vec<Shown>,
}

/// Input the agent sends, and for a pointer call, the screenshot it aims into and the desktop
/// pixels it targets there.
pub struct Act {
    pub inputs: Vec<Input>,
    pub aim: Option<Aim>,
    pub targets: Vec<Point>,
    pub cursor: Option<AgentCursor>,
}

impl Act {
    /// Input that targets no point on the screen, like keys.
    pub fn untargeted(inputs: Vec<Input>) -> Self {
        Self {
            inputs,
            aim: None,
            targets: Vec::new(),
            cursor: None,
        }
    }
}

/// One agent call's hold on a desktop's input, from checking its target to reading what it did,
/// which [`Desktops::serialize`] gives.
pub struct Serial {
    computer: ComputerId,
    _held: OwnedMutexGuard<()>,
}

/// Why [`Desktops::send_serialized`] sent nothing, or stopped once some of its input may have
/// gone out.
#[derive(Debug, Error)]
#[error("{error}")]
pub struct SendFailure {
    pub error: DesktopError,
    pub maybe_sent: bool,
}

impl SendFailure {
    /// A failure of the desktop's send, which refuses a screen that changed before any input
    /// and may have written some of it when anything else stops it.
    fn sending(error: DesktopError) -> Self {
        let maybe_sent = !matches!(
            error,
            DesktopError::ScreenChanged | DesktopError::TargetChanged(_)
        );
        Self { error, maybe_sent }
    }
}

impl From<DesktopError> for SendFailure {
    fn from(error: DesktopError) -> Self {
        Self {
            error,
            maybe_sent: false,
        }
    }
}

impl From<Refusal> for SendFailure {
    fn from(refusal: Refusal) -> Self {
        DesktopError::from(refusal).into()
    }
}

/// What the agent's input did to the screen, unknown where the screen after it could not be read,
/// the user took the desktop before it was, or only a caret-sized area changed.
#[derive(Debug)]
pub struct Effect {
    /// Whether anything on the screen changed.
    pub changed: Option<bool>,
    /// Whether the screen around a pointer call's targets changed.
    pub changed_near: Option<bool>,
    /// Why `changed` is unknown on a screen that settled: [`CARET_SIZED`].
    pub note: Option<&'static str>,
    /// False when the desktop did not redraw its screen after the input in time.
    pub settled: bool,
    pub screenshot: Option<Screenshot>,
    /// Why the screenshot the call asked for was not taken.
    pub screenshot_error: Option<String>,
}

impl Effect {
    fn unknown(settled: bool, screenshot: bool, reason: &DesktopError) -> Self {
        Self {
            changed: None,
            changed_near: None,
            note: None,
            settled,
            screenshot: None,
            screenshot_error: screenshot.then(|| reason.to_string()),
        }
    }
}

/// The screenshot an input asks for once it is sent: its longer edge at most `max`, and what
/// `settled` starts as soon as the screen after the input was read, before it is encoded.
pub struct AfterShot {
    pub max: u32,
    pub settled: Option<Box<dyn FnOnce() + Send>>,
}

impl AfterShot {
    pub fn of(max: Option<u32>) -> Option<Self> {
        max.map(|max| Self { max, settled: None })
    }
}

/// What a screenshot is taken for: the agent session that asked, the longest edge it asked for,
/// the control generation it was taken at, and whether it must be a PNG even when the screen
/// looks as in that session's newest.
struct Shoot<'a> {
    session: &'a str,
    max: u32,
    control: u64,
    fresh: bool,
}

/// The desktops the server holds a session with, one per computer, and the screenshots taken of
/// them.
pub struct Desktops {
    connect: Connector,
    sessions: Mutex<HashMap<ComputerId, Session>>,
    shots: Mutex<Shots>,
    observations: Mutex<Observations>,
    windows: Mutex<Baselines>,
    encodes: Arc<Semaphore>,
    controls: Controls,
    /// One agent call's input at a time per desktop, from checking its target to reading what it
    /// did.
    serial: Mutex<HashMap<ComputerId, Arc<AsyncMutex<()>>>>,
    /// The screen size each computer's desktop was last given, which it takes again whenever it
    /// connects, a restart of the computer included.
    sizes: Mutex<HashMap<ComputerId, (u16, u16)>>,
}

impl Desktops {
    pub fn new(connect: Connector) -> Self {
        Self {
            connect,
            sessions: Mutex::default(),
            shots: Mutex::default(),
            observations: Mutex::default(),
            windows: Mutex::default(),
            encodes: Arc::new(Semaphore::new(CONCURRENT_ENCODES)),
            controls: Controls::default(),
            serial: Mutex::default(),
            sizes: Mutex::default(),
        }
    }

    /// Leave to encode one picture, which screenshots and viewers share across every desktop.
    pub async fn encoding(&self) -> Option<OwnedSemaphorePermit> {
        Arc::clone(&self.encodes).acquire_owned().await.ok()
    }

    pub fn controls(&self) -> &Controls {
        &self.controls
    }

    /// Desktops reached over VNC on the host's loopback.
    pub fn rfb() -> Self {
        Self::new(Arc::new(|target: &DesktopTarget| {
            Arc::new(RfbDesktop::spawn(target.clone())) as Arc<dyn Desktop>
        }))
    }

    /// The session with `target`, opened now or again when the computer's desktop moved or booted
    /// again. Replacing a session forgets its screenshots as the new one is published, and closes
    /// it.
    pub fn session(&self, target: &DesktopTarget) -> Arc<dyn Desktop> {
        let mut sessions = lock(&self.sessions);
        if let Some((known, desktop)) = sessions.get(&target.computer)
            && known == target
        {
            return Arc::clone(desktop);
        }
        if let Some((_, open)) = sessions.get(&target.computer) {
            self.remember_size(target.computer, open.as_ref());
        }
        let desktop = (self.connect)(target);
        if let Some(&(width, height)) = lock(&self.sizes).get(&target.computer) {
            desktop.keep_size(width, height);
        }
        let replaced = sessions.insert(target.computer, (target.clone(), Arc::clone(&desktop)));
        lock(&self.shots).forget(target.computer);
        lock(&self.observations).forget(target.computer);
        lock(&self.windows).forget(target.computer);
        drop(sessions);
        if let Some((_, replaced)) = replaced {
            replaced.close();
        }
        desktop
    }

    /// The session a viewer of `target` uses: the one open with it, or a new one when the
    /// computer has none. None when the computer's session is with another target, which the
    /// viewer resolves again rather than replace a session the agent may be using.
    pub fn viewed(&self, target: &DesktopTarget) -> Option<Arc<dyn Desktop>> {
        let known = lock(&self.sessions)
            .get(&target.computer)
            .map(|(known, desktop)| (known == target).then(|| Arc::clone(desktop)));
        match known {
            Some(open) => open,
            None => Some(self.session(target)),
        }
    }

    /// The session open with `target`, without opening one.
    fn open(&self, target: &DesktopTarget) -> Option<Arc<dyn Desktop>> {
        lock(&self.sessions)
            .get(&target.computer)
            .filter(|(known, _)| known == target)
            .map(|(_, desktop)| Arc::clone(desktop))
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

    /// Closes `computer`'s session, forgets its screenshots and frees its control.
    pub fn close(&self, computer: ComputerId) {
        let mut sessions = lock(&self.sessions);
        let closed = sessions.remove(&computer);
        lock(&self.shots).forget(computer);
        lock(&self.observations).forget(computer);
        lock(&self.windows).forget(computer);
        drop(sessions);
        lock(&self.serial).remove(&computer);
        self.controls.close(computer);
        if let Some((_, closed)) = closed {
            self.remember_size(computer, closed.as_ref());
            closed.close();
        }
    }

    /// Closes the session of `computer`, which is gone, and forgets the size it was given.
    pub fn remove(&self, computer: ComputerId) {
        self.close(computer);
        lock(&self.sizes).remove(&computer);
    }

    /// Keeps the size `desktop` asks for whenever it connects for `computer`'s next session.
    fn remember_size(&self, computer: ComputerId, desktop: &dyn Desktop) {
        if let Some(size) = desktop.kept_size() {
            lock(&self.sizes).insert(computer, size);
        }
    }

    /// Takes a screenshot for agent `session` whose longer edge is at most `max_dimension`: a
    /// note naming that session's newest one when the screen looks exactly the same, unless
    /// `fresh` asks for a PNG regardless.
    pub async fn screenshot(
        &self,
        target: &DesktopTarget,
        session: &str,
        max_dimension: Option<u32>,
        fresh: bool,
    ) -> Result<Screenshot, DesktopError> {
        let max = shots::max_dimension(max_dimension)?;
        let desktop = self.session(target);
        let control = self.controls.generation(target.computer);
        let frame = desktop.frame().await?;
        let shoot = Shoot {
            session,
            max,
            control,
            fresh,
        };
        self.shoot(target, &desktop, frame, shoot).await
    }

    /// Records `frame` of `desktop` as a screenshot: a PNG, or a note naming the newest
    /// screenshot of the same session when it looks exactly the same.
    async fn shoot(
        &self,
        target: &DesktopTarget,
        desktop: &Arc<dyn Desktop>,
        frame: Frame,
        shoot: Shoot<'_>,
    ) -> Result<Screenshot, DesktopError> {
        let Shoot {
            session,
            max,
            control,
            fresh,
        } = shoot;
        let newest = match fresh {
            true => None,
            false => lock(&self.shots).newest(target.computer, session, max),
        };
        let newest = newest
            .filter(|newest| !patch::differs(&newest.frame, &frame, None, &Animated::default()));
        let (png, size, shown) = match newest {
            Some(newest) => (None, (newest.width, newest.height), Some(newest.shown)),
            None => {
                let encoding = Arc::clone(&self.encodes)
                    .acquire_owned()
                    .await
                    .map_err(|error| ShotError::Encode(error.to_string()))?;
                let shown = frame.clone();
                let encoded = spawn_blocking(move || {
                    let _encoding = encoding;
                    shots::encode(&shown, max, MAX_SCREENSHOT_PNG_BYTES)
                })
                .await
                .map_err(|error| ShotError::Encode(error.to_string()))??;
                (Some(encoded.png), (encoded.width, encoded.height), None)
            }
        };
        let sessions = lock(&self.sessions);
        let current = sessions
            .get(&target.computer)
            .is_some_and(|(known, open)| known == target && Arc::ptr_eq(open, desktop));
        if !current || desktop.geometry().as_ref() != Some(&frame.geometry) {
            return Err(DesktopError::ShotOutdated);
        }
        let geometry = frame.geometry.clone();
        let taken = Taken {
            frame,
            session: session.to_owned(),
            max,
            size,
            control,
            shown: shown.clone(),
        };
        let id = lock(&self.shots).record(target.computer, taken, Instant::now())?;
        drop(sessions);
        Ok(Screenshot {
            id,
            png,
            unchanged_since: shown,
            width: size.0,
            height: size.1,
            geometry,
        })
    }

    /// The windows `read` listed, beside screenshot `shot` of `target`, as `viewing` shows them,
    /// with what changed since its caller's last look. Refused when they were read on a screen
    /// of another size than the screenshot shows.
    pub fn context(
        &self,
        target: &DesktopTarget,
        shot: &Screenshot,
        read: &Read,
        viewing: Viewing<'_>,
    ) -> Result<DesktopContext, WindowsError> {
        let shown = (shot.geometry.width, shot.geometry.height);
        if read.sample.size != shown {
            return Err(WindowsError::Size {
                listed: read.sample.size,
                shown,
            });
        }
        let look = Look {
            session: viewing.session,
            run: viewing.run,
            screenshot: &shot.id,
            advance: viewing.advance,
        };
        let (ids, tracked) = lock(&self.windows).look(target.computer, look, &read.sample, read.at);
        let view = View {
            geometry: &shot.geometry,
            shot: (shot.width, shot.height),
            compact: viewing.compact,
            titled: viewing.titled,
        };
        Ok(windows::project(&read.sample, &ids, tracked, view))
    }

    /// Screenshot `id`, which agent `session` took, to point into, while the screen shown is
    /// still the one it shows and the user has not taken the desktop since.
    pub fn aim(
        &self,
        target: &DesktopTarget,
        session: &str,
        id: &str,
    ) -> Result<Aim, DesktopError> {
        let shown = self.open(target).and_then(|desktop| desktop.geometry());
        let aim =
            lock(&self.shots).aim(target.computer, session, id, shown.as_ref(), Instant::now())?;
        if aim.control() != self.controls.generation(target.computer) {
            return Err(DesktopError::TookControl);
        }
        Ok(aim)
    }

    /// Observes `target`'s active window for agent `session`: the elements of `tree`, which the
    /// helper read just before, and a screenshot they point into, as [`Self::screenshot`] takes
    /// one, remembered so an `act` can resolve one of its elements again.
    pub async fn observe(
        &self,
        target: &DesktopTarget,
        session: &str,
        max_dimension: Option<u32>,
        fresh: bool,
        tree: &Tree,
    ) -> Result<Observed, DesktopError> {
        let screenshot = self
            .screenshot(target, session, max_dimension, fresh)
            .await?;
        let aim = self.aim(target, session, &screenshot.id)?;
        let (elements, guards) =
            a11y::project(tree, aim.geometry(), (screenshot.width, screenshot.height));
        let made = Made {
            session: session.to_owned(),
            screenshot: screenshot.id.clone(),
            control: aim.control(),
            window: tree.window.as_ref().map(|window| window.xid),
            guards,
        };
        let id = lock(&self.observations).record(target.computer, made, Instant::now())?;
        Ok(Observed {
            id,
            screenshot,
            elements,
        })
    }

    /// Observation `id` that agent `session` made of `target`, while the user has not taken the
    /// desktop since.
    pub fn observation(
        &self,
        target: &DesktopTarget,
        session: &str,
        id: &str,
    ) -> Result<Arc<Observation>, DesktopError> {
        let observation =
            lock(&self.observations).find(target.computer, session, id, Instant::now())?;
        if observation.control != self.controls.generation(target.computer) {
            return Err(DesktopError::TookControl);
        }
        Ok(observation)
    }

    /// The screen `aim` shows around `targets`, with a marker on each, as a PNG for the approval
    /// card.
    pub async fn preview(&self, aim: &Aim, targets: Vec<Point>) -> Result<Vec<u8>, DesktopError> {
        let encoding = Arc::clone(&self.encodes)
            .acquire_owned()
            .await
            .map_err(|error| ShotError::Encode(error.to_string()))?;
        let frame = aim.frame().clone();
        let encoded = spawn_blocking(move || {
            let _encoding = encoding;
            patch::preview(&frame, &targets)
        })
        .await
        .map_err(|error| ShotError::Encode(error.to_string()))??;
        Ok(encoded.png)
    }

    /// Holds `target`'s input for one agent call, until the [`Serial`] drops.
    pub async fn serialize(&self, target: &DesktopTarget) -> Serial {
        let serial = Arc::clone(lock(&self.serial).entry(target.computer).or_default());
        Serial {
            computer: target.computer,
            _held: serial.lock_owned().await,
        }
    }

    /// Sends `act` for agent `session`, one call at a time per desktop, as
    /// [`Self::send_serialized`] does.
    pub async fn send(
        &self,
        target: &DesktopTarget,
        session: &str,
        act: Act,
        ticket: Option<u64>,
        screenshot: Option<u32>,
    ) -> Result<Effect, DesktopError> {
        let serial = self.serialize(target).await;
        let screenshot = AfterShot::of(screenshot);
        self.send_serialized(&serial, target, session, act, ticket, screenshot)
            .await
            .map_err(|failure| failure.error)
    }

    /// Sends `act` for agent `session` while `serial` holds the desktop's input, refused when no
    /// session is open to send it through, when the user holds the desktop or took it since
    /// `ticket`, when the screen around its targets no longer looks as its screenshot showed it,
    /// and when it repeats a pointer call of the same session that changed nothing on a screen
    /// that has not changed since, apart from what animates on its own. Once it is sent, the
    /// viewer shows the agent's pointer at its cursor, and the screen the guest draws again
    /// afterwards tells what it changed. `screenshot` asks for a screenshot of that screen. A
    /// failure says whether any input may have gone out.
    pub async fn send_serialized(
        &self,
        serial: &Serial,
        target: &DesktopTarget,
        session: &str,
        act: Act,
        ticket: Option<u64>,
        screenshot: Option<AfterShot>,
    ) -> Result<Effect, SendFailure> {
        if serial.computer != target.computer {
            return Err(DesktopError::Unreachable(NOT_SERIALIZED.to_owned()).into());
        }
        let desktop = self
            .open(target)
            .ok_or_else(|| DesktopError::Unreachable(NO_SESSION.to_owned()))?;
        let before = desktop.frame().await?;
        let Act {
            inputs,
            aim,
            targets,
            cursor,
        } = act;
        let check = match &aim {
            Some(aim) => Some(self.target_check(&desktop, aim, &before, &targets).await?),
            None => None,
        };
        let mut animated = check
            .as_ref()
            .map(|check| check.animated.clone())
            .unwrap_or_default();
        if check.is_some() {
            let repeated = lock(&self.shots).repeated(target.computer, session, &inputs);
            if let Some(unfelt) = repeated {
                animated.merge(&unfelt.animated);
                if still(&desktop, &unfelt.after, &before, &mut animated).await {
                    return Err(DesktopError::Repeated.into());
                }
            }
        }
        let claim = self.controls.claim(target.computer, ticket)?;
        let regions = check.as_ref().map(|check| check.regions.clone());
        let sent = check.as_ref().map(|_| inputs.clone());
        desktop
            .send(inputs, check, Some(claim.fence()))
            .await
            .map_err(SendFailure::sending)?;
        if let Some(cursor) = cursor {
            claim.point(cursor);
        }
        let control = self.controls.generation(target.computer);
        drop(claim);
        let asked = screenshot.is_some();
        let after = match desktop.frame().await {
            Ok(after) => after,
            Err(error) => return Ok(Effect::unknown(false, asked, &error)),
        };
        if self.controls.generation(target.computer) != control {
            return Ok(Effect::unknown(true, asked, &DesktopError::TookControl));
        }
        let screenshot = screenshot.map(|AfterShot { max, settled }| {
            if let Some(settled) = settled {
                settled();
            }
            max
        });
        let change = patch::change(&before, &after, &animated);
        let changed = match change {
            Change::Nothing => Some(false),
            Change::CaretSized => None,
            Change::Larger => Some(true),
        };
        let changed_near =
            regions
                .filter(|_| change != Change::CaretSized)
                .map(|regions: Vec<Rect>| {
                    regions
                        .iter()
                        .any(|region| patch::differs(&before, &after, Some(region), &animated))
                });
        let (screenshot, screenshot_error) = match screenshot {
            Some(max) => {
                let shoot = Shoot {
                    session,
                    max,
                    control,
                    fresh: false,
                };
                match self.shoot(target, &desktop, after.clone(), shoot).await {
                    Ok(screenshot) => (Some(screenshot), None),
                    Err(error) => (None, Some(error.to_string())),
                }
            }
            None => (None, None),
        };
        if let Some(inputs) = sent {
            let unfelt = (change != Change::Larger).then_some(Unfelt {
                inputs,
                after,
                animated,
            });
            lock(&self.shots).felt(target.computer, session, unfelt);
        }
        Ok(Effect {
            changed,
            changed_near,
            note: (change == Change::CaretSized).then_some(CARET_SIZED),
            settled: true,
            screenshot,
            screenshot_error,
        })
    }

    /// What the screen around `targets` must still look like as the call aimed through `aim`
    /// goes out, the screen being `before` now. When it changed since the screenshot, the screen
    /// is looked at again a few times, and what changes between the looks on its own, like a
    /// blinking caret, is left out: refused when the change remains, or when most of the patch
    /// around a target animates.
    async fn target_check(
        &self,
        desktop: &Arc<dyn Desktop>,
        aim: &Aim,
        before: &Frame,
        targets: &[Point],
    ) -> Result<TargetCheck, DesktopError> {
        if *aim.geometry() != before.geometry {
            return Err(DesktopError::ScreenChanged);
        }
        let mut check = TargetCheck {
            id: aim.id().to_owned(),
            reference: aim.frame().clone(),
            regions: targets
                .iter()
                .map(|point| patch::patch_around(&before.geometry, *point))
                .collect(),
            animated: Animated::default(),
        };
        if !check.changed(before) {
            return Ok(check);
        }
        if patch::mostly_changed(aim.frame(), before, &check.regions) {
            return Err(DesktopError::TargetChanged(check.id));
        }
        let mut last = before.clone();
        for _ in 0..ANIMATION_SAMPLES {
            sleep(ANIMATION_SAMPLE).await;
            let next = desktop.picture().await.ok_or(DesktopError::Unsettled)?;
            check.animated.add(&last, &next, &check.regions);
            if check
                .animated
                .exceeds(before.geometry.width, &check.regions)
            {
                return Err(DesktopError::Animating(check.id));
            }
            if !check.changed(&next) {
                return Ok(check);
            }
            last = next;
        }
        Err(DesktopError::TargetChanged(check.id))
    }

    /// Sends the user's `inputs` from the viewer behind `fence`, the one
    /// [`Controls::user_input`] let them through with, refused as [`DesktopError::ScreenChanged`]
    /// once the screen is no longer the `aimed` one their coordinates count in, when they count
    /// in one. The agent's
    /// clipboard writes into the guest end first, and the keys and buttons its written input left
    /// down come up.
    pub async fn send_user(
        &self,
        target: &DesktopTarget,
        inputs: Vec<Input>,
        fence: Fence,
        aimed: Option<Geometry>,
    ) -> Result<(), DesktopError> {
        let session = self
            .viewed(target)
            .ok_or_else(|| DesktopError::Unreachable(NO_SESSION.to_owned()))?;
        self.controls.settle(target.computer, Writer::Agent).await;
        let mut batch = self.controls.release_before(target.computer, &inputs);
        batch.extend(inputs);
        if batch.is_empty() {
            return Ok(());
        }
        let check = aimed.map(|geometry| TargetCheck {
            id: String::new(),
            reference: Frame {
                geometry,
                pixels: Arc::default(),
            },
            regions: Vec::new(),
            animated: Animated::default(),
        });
        session.send(batch, check, Some(fence)).await
    }

    /// Gives `target`'s desktop a `width` by `height` screen behind `fence` while `serial` holds
    /// its input, so no agent call's input lands mid-resize, and it takes that size again
    /// whenever it connects. Its screenshots from before then are refused as stale.
    pub async fn resize(
        &self,
        serial: &Serial,
        target: &DesktopTarget,
        width: u16,
        height: u16,
        fence: Fence,
    ) -> Result<(), DesktopError> {
        if serial.computer != target.computer {
            return Err(DesktopError::Unreachable(NOT_SERIALIZED.to_owned()));
        }
        screen::requestable(width, height)?;
        self.session(target)
            .resize(width, height, Some(fence))
            .await?;
        lock(&self.sizes).insert(target.computer, (width, height));
        Ok(())
    }

    /// The screen's size, waiting for the desktop to show it.
    pub async fn geometry(&self, target: &DesktopTarget) -> Result<Geometry, DesktopError> {
        Ok(self.session(target).frame().await?.geometry)
    }
}

/// Whether the screen `now` still looks as `then` did, apart from what `animated` holds and a
/// caret-sized change. When it does not, the screen is looked at again a few times and what
/// changes between the looks joins `animated`, so something animating on its own gives the same
/// answer whatever its phase.
async fn still(
    desktop: &Arc<dyn Desktop>,
    then: &Frame,
    now: &Frame,
    animated: &mut Animated,
) -> bool {
    if patch::change(then, now, animated) != Change::Larger {
        return true;
    }
    if then.geometry != now.geometry {
        return false;
    }
    let mut last = now.clone();
    for _ in 0..ANIMATION_SAMPLES {
        sleep(ANIMATION_SAMPLE).await;
        let Some(next) = desktop.picture().await else {
            return false;
        };
        animated.add(&last, &next, &[patch::whole(&last)]);
        if patch::change(then, &next, animated) != Change::Larger {
            return true;
        }
        last = next;
    }
    false
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Instant;

    use caudra_config::computers::screenshot_id;
    use caudra_storage::id::ComputerId;
    use serde_json::json;
    use test_case::test_case;

    use super::a11y::HELPER_VERSION;
    use super::fake::{FAKE_HEIGHT, FAKE_WIDTH, FakeDesktop};
    use super::input::{self, Button, Input};
    use super::keys;
    use super::screen::Rect;
    use super::shots::{DEFAULT_MAX_DIMENSION, ShotError};
    use super::windows::{self, Read, WindowsError};
    use super::{
        Act, AfterShot, CARET_SIZED, Desktop, DesktopError, DesktopTarget, Desktops, Effect,
        NO_SESSION, NOT_SERIALIZED, Viewing, lock,
    };

    const PORT: u16 = 41000;
    const GUEST_PORT: u16 = 5901;
    const PASSWORD_FILE: &str = "/nonexistent/password";
    const KEYSYM: u32 = 0x61;
    const CONTROL: u32 = 0xffe3;
    const FROM: (u16, u16) = (10, 10);
    const TO: (u16, u16) = (200, 120);
    const TYPED: &str = "hello world";
    const FIRST_INPUTS: usize = 2;
    const SESSION: &str = "session";
    const OTHER_SESSION: &str = "other-session";
    /// How far right of a target a block is drawn, inside the patch around it.
    const BESIDE: u16 = 12;
    const CURSOR_WIDTH: u16 = 8;
    const CURSOR_HEIGHT: u16 = 16;
    /// The block cursor xfce4-terminal draws.
    const CARET: (u16, u16) = (10, 19);
    const CHECKBOX: (u16, u16) = (16, 16);
    const LABEL: (u16, u16) = (40, 20);
    const X_SESSION: &str = "0123456789abcdef";
    const RESIZED: (u16, u16) = (1920, 1080);
    const ODD_SIZE: (u16, u16) = (1921, 1080);
    const GUEST_SIZE: (u16, u16) = (1440, 900);

    /// Desktops whose every session is a new fake, kept in the order they opened.
    fn desktops() -> (Desktops, Arc<Mutex<Vec<Arc<FakeDesktop>>>>) {
        let opened = Arc::new(Mutex::new(Vec::new()));
        let record = Arc::clone(&opened);
        let desktops = Desktops::new(Arc::new(move |_: &DesktopTarget| {
            let desktop = Arc::new(FakeDesktop::default());
            lock(&record).push(Arc::clone(&desktop));
            desktop as Arc<dyn Desktop>
        }));
        (desktops, opened)
    }

    fn target() -> DesktopTarget {
        DesktopTarget {
            computer: ComputerId::generate(),
            port: PORT,
            guest_port: GUEST_PORT,
            password_file: PathBuf::from(PASSWORD_FILE),
            home: None,
            a11y: None,
            windows: false,
            readiness: None,
        }
    }

    #[tokio::test]
    async fn a_moved_desktop_forgets_the_screenshots_of_its_old_session_and_closes_it() {
        let (desktops, opened) = desktops();
        let target = target();
        let shot = desktops
            .screenshot(&target, SESSION, None, false)
            .await
            .unwrap();
        let moved = DesktopTarget {
            port: PORT + 1,
            ..target
        };

        desktops.session(&moved);
        let aimed = desktops.aim(&moved, SESSION, &shot.id);

        assert!(matches!(
            aimed,
            Err(DesktopError::Shot(ShotError::Unknown(id))) if id == shot.id
        ));
        let opened = lock(&opened);
        assert_eq!(
            opened
                .iter()
                .map(|desktop| desktop.closed())
                .collect::<Vec<_>>(),
            [true, false]
        );
    }

    #[tokio::test]
    async fn aiming_and_sending_never_open_a_session() {
        let (desktops, opened) = desktops();
        let target = target();

        let aimed = desktops.aim(&target, SESSION, &screenshot_id(1));
        let sent = desktops
            .send(
                &target,
                SESSION,
                Act::untargeted(vec![Input::Key {
                    keysym: KEYSYM,
                    down: true,
                }]),
                None,
                None,
            )
            .await;

        assert!(matches!(aimed, Err(DesktopError::Shot(_))));
        assert_eq!(
            sent.unwrap_err().to_string(),
            DesktopError::Unreachable(NO_SESSION.to_owned()).to_string()
        );
        assert!(lock(&opened).is_empty());
    }

    #[tokio::test]
    async fn a_resize_refuses_older_screenshots_and_holds_in_the_next_session() {
        let (desktops, opened) = desktops();
        let target = target();
        let shot = desktops
            .screenshot(&target, SESSION, None, false)
            .await
            .unwrap();
        let claim = desktops.controls().claim(target.computer, None).unwrap();
        let serial = desktops.serialize(&target).await;

        desktops
            .resize(&serial, &target, RESIZED.0, RESIZED.1, claim.fence())
            .await
            .unwrap();
        let aimed = desktops.aim(&target, SESSION, &shot.id);
        let restarted = DesktopTarget {
            port: PORT + 1,
            ..target
        };
        desktops.session(&restarted);

        assert!(matches!(
            aimed,
            Err(DesktopError::Shot(ShotError::Stale(id))) if id == shot.id
        ));
        let sizes: Vec<_> = lock(&opened)
            .iter()
            .map(|desktop| {
                let geometry = desktop.geometry().unwrap();
                (geometry.width, geometry.height)
            })
            .collect();
        assert_eq!(sizes, [RESIZED, RESIZED]);
    }

    #[test_case(ODD_SIZE, false ; "a_size_out_of_bounds")]
    #[test_case(RESIZED, true ; "a_desktop_the_user_took")]
    #[tokio::test]
    async fn a_refused_resize_leaves_the_screen_as_it_was(size: (u16, u16), taken: bool) {
        let (desktops, target, fake) = opened();
        let claim = desktops.controls().claim(target.computer, None).unwrap();
        if taken {
            desktops.controls().take_over(target.computer);
        }

        let serial = desktops.serialize(&target).await;
        let resized = desktops
            .resize(&serial, &target, size.0, size.1, claim.fence())
            .await;

        let expected = match taken {
            true => DesktopError::TookControl,
            false => DesktopError::Size(size.0, size.1),
        };
        assert_eq!(resized.unwrap_err().to_string(), expected.to_string());
        let geometry = fake.geometry().unwrap();
        assert_eq!((geometry.width, geometry.height), (FAKE_WIDTH, FAKE_HEIGHT));
        assert!(lock(&desktops.sizes).is_empty());
    }

    #[tokio::test]
    async fn a_resize_while_another_desktops_input_is_held_is_refused() {
        let (desktops, target, fake) = opened();
        let claim = desktops.controls().claim(target.computer, None).unwrap();
        let elsewhere = DesktopTarget {
            computer: ComputerId::generate(),
            ..target.clone()
        };
        let other = desktops.serialize(&elsewhere).await;

        let resized = desktops
            .resize(&other, &target, RESIZED.0, RESIZED.1, claim.fence())
            .await;

        assert_eq!(
            resized.unwrap_err().to_string(),
            DesktopError::Unreachable(NOT_SERIALIZED.to_owned()).to_string()
        );
        assert_eq!(fake.geometry().unwrap().width, FAKE_WIDTH);
    }

    #[test_case(false, GUEST_SIZE ; "a_size_the_guest_changed_to_holds_in_the_next_session")]
    #[test_case(true, (FAKE_WIDTH, FAKE_HEIGHT) ; "a_removed_computer_forgets_its_size")]
    #[tokio::test]
    async fn the_next_session_asks_for_the_size_last_shown(removed: bool, expected: (u16, u16)) {
        let (desktops, opened) = desktops();
        let target = target();
        desktops.session(&target);
        let claim = desktops.controls().claim(target.computer, None).unwrap();
        let serial = desktops.serialize(&target).await;
        desktops
            .resize(&serial, &target, RESIZED.0, RESIZED.1, claim.fence())
            .await
            .unwrap();
        drop((claim, serial));
        FakeDesktop::resize(&lock(&opened)[0], GUEST_SIZE.0, GUEST_SIZE.1);

        match removed {
            true => desktops.remove(target.computer),
            false => desktops.close(target.computer),
        }
        desktops.session(&target);

        let next = lock(&opened)[1].geometry().unwrap();
        assert_eq!((next.width, next.height), expected);
    }

    #[tokio::test]
    async fn the_users_input_aimed_at_the_screen_before_a_resize_is_refused() {
        let (desktops, target, fake) = opened();
        let aimed = fake.geometry().unwrap();
        FakeDesktop::resize(&fake, RESIZED.0, RESIZED.1);
        desktops.controls().take_over(target.computer);
        let fence = desktops
            .controls()
            .user_input(target.computer, true)
            .unwrap();

        let sent = desktops
            .send_user(&target, vec![pointer(FROM, 1)], fence, Some(aimed))
            .await;

        assert!(matches!(sent, Err(DesktopError::ScreenChanged)));
        assert!(fake.inputs().is_empty());
    }

    /// Desktops with a session open on one fake.
    fn opened() -> (Desktops, DesktopTarget, Arc<FakeDesktop>) {
        let (desktops, opened) = desktops();
        let target = target();
        desktops.session(&target);
        let fake = Arc::clone(&lock(&opened)[0]);
        (desktops, target, fake)
    }

    #[tokio::test]
    async fn a_takeover_during_an_approval_wait_refuses_the_approved_input() {
        let (desktops, target, fake) = opened();
        let ticket = desktops.controls().generation(target.computer);

        desktops.controls().take_over(target.computer);
        let shown = desktops.controls().generation(target.computer);
        desktops.controls().hand_back(target.computer, shown, None);
        let sent = desktops
            .send(
                &target,
                SESSION,
                Act::untargeted(input::click(FROM, Button::Left, 1)),
                Some(ticket),
                None,
            )
            .await;

        assert!(matches!(sent, Err(DesktopError::TookControl)));
        assert!(fake.inputs().is_empty());
    }

    #[tokio::test]
    async fn a_takeover_refuses_the_screenshots_taken_before_it() {
        let (desktops, target, _fake) = opened();
        let shot = desktops
            .screenshot(&target, SESSION, None, false)
            .await
            .unwrap();

        desktops.controls().take_over(target.computer);
        let shown = desktops.controls().generation(target.computer);
        desktops.controls().hand_back(target.computer, shown, None);

        assert!(matches!(
            desktops.aim(&target, SESSION, &shot.id),
            Err(DesktopError::TookControl)
        ));
    }

    #[tokio::test]
    async fn the_agent_sends_nothing_while_the_user_holds_the_desktop() {
        let (desktops, target, fake) = opened();
        desktops.controls().take_over(target.computer);

        let sent = desktops
            .send(
                &target,
                SESSION,
                Act::untargeted(input::moved(FROM)),
                None,
                None,
            )
            .await;

        assert!(matches!(sent, Err(DesktopError::UserHolds)));
        assert!(fake.inputs().is_empty());
    }

    #[test_case(input::drag(FROM, TO, Button::Left) ; "a_drag")]
    #[test_case(keys::typed(TYPED).unwrap() ; "typing")]
    #[tokio::test]
    async fn a_takeover_mid_batch_stops_the_agents_input(inputs: Vec<Input>) {
        let (desktops, target, fake) = opened();
        let pause = fake.pause_after(FIRST_INPUTS);
        let total = inputs.len();

        let sending = desktops.send(&target, SESSION, Act::untargeted(inputs), None, None);
        let taking = async {
            pause.reached().await;
            desktops.controls().take_over(target.computer);
            pause.resume();
        };
        let (sent, ()) = tokio::join!(sending, taking);

        assert!(matches!(sent, Err(DesktopError::TookControl)));
        assert!(total > FIRST_INPUTS);
        assert_eq!(fake.inputs().len(), FIRST_INPUTS);
    }

    #[tokio::test]
    async fn a_batch_queued_before_a_takeover_sends_nothing() {
        let (desktops, target, fake) = opened();
        let claim = desktops.controls().claim(target.computer, None).unwrap();
        let session = desktops.open(&target).unwrap();

        desktops.controls().take_over(target.computer);
        let sent = session
            .send(
                input::click(FROM, Button::Left, 1),
                None,
                Some(claim.fence()),
            )
            .await;

        assert!(matches!(sent, Err(DesktopError::TookControl)));
        assert!(fake.inputs().is_empty());
    }

    fn pointer((x, y): (u16, u16), buttons: u8) -> Input {
        Input::Pointer { x, y, buttons }
    }

    fn key(keysym: u32, down: bool) -> Input {
        Input::Key { keysym, down }
    }

    /// Sends the agent's `inputs` and takes the desktop over once `written` of them reached it,
    /// then sends the user's `batches`, and returns the agent's answer and what reached the desktop
    /// after the takeover.
    async fn taken_over_after(
        inputs: Vec<Input>,
        written: usize,
        batches: Vec<Vec<Input>>,
    ) -> (Result<Effect, DesktopError>, Vec<Input>) {
        let (desktops, target, fake) = opened();
        let pause = fake.pause_after(written);
        let sending = desktops.send(&target, SESSION, Act::untargeted(inputs), None, None);
        let taking = async {
            pause.reached().await;
            desktops.controls().take_over(target.computer);
            pause.resume();
        };
        let (sent, ()) = tokio::join!(sending, taking);
        for batch in batches {
            let fence = desktops
                .controls()
                .user_input(target.computer, true)
                .unwrap();
            let aimed = fake.geometry().unwrap();
            desktops
                .send_user(&target, batch, fence, Some(aimed))
                .await
                .unwrap();
        }
        (sent, fake.inputs()[written..].to_vec())
    }

    #[test_case(input::drag(FROM, TO, Button::Left), FIRST_INPUTS, vec![pointer(FROM, 1)], &[pointer(FROM, 0), pointer(FROM, 1)] ; "a_drag_cut_after_its_press_lets_go_where_the_user_presses")]
    #[test_case(input::drag(FROM, TO, Button::Left), FIRST_INPUTS, vec![pointer(FROM, 0)], &[pointer(FROM, 0)] ; "a_drag_cut_after_its_press_lets_go_where_the_user_moves")]
    #[test_case(input::click(FROM, Button::Left, 1), FIRST_INPUTS, vec![pointer(TO, 0)], &[pointer(TO, 0)] ; "a_click_cut_after_its_press_lets_go_where_the_user_moves")]
    #[test_case(vec![key(KEYSYM, true), key(KEYSYM, false)], 1, Vec::new(), &[key(KEYSYM, false)] ; "a_takeover_alone_lets_go_of_the_keys")]
    #[tokio::test]
    async fn a_takeover_lets_go_of_what_the_agent_pressed_never_at_its_target(
        inputs: Vec<Input>,
        written: usize,
        batch: Vec<Input>,
        expected: &[Input],
    ) {
        let (sent, after) = taken_over_after(inputs, written, vec![batch]).await;

        assert!(matches!(sent, Err(DesktopError::TookControl)));
        assert_eq!(after, expected);
    }

    #[tokio::test]
    async fn the_agents_keys_come_up_once_before_the_users_own() {
        let combo = vec![
            key(CONTROL, true),
            key(KEYSYM, true),
            key(KEYSYM, false),
            key(CONTROL, false),
        ];
        let batches = vec![vec![key(CONTROL, true)], vec![key(KEYSYM, true)]];

        let (_, after) = taken_over_after(combo, 1, batches).await;

        assert_eq!(
            after,
            [key(CONTROL, false), key(CONTROL, true), key(KEYSYM, true)]
        );
    }

    #[tokio::test]
    async fn keys_the_agent_queued_but_never_wrote_never_come_up_under_the_user() {
        let (desktops, target, fake) = opened();
        let claim = desktops.controls().claim(target.computer, None).unwrap();
        let session = desktops.open(&target).unwrap();
        desktops.controls().take_over(target.computer);
        let (desktops, target, aimed) = (&desktops, &target, fake.geometry().unwrap());
        let user = move |batch: Vec<Input>| {
            let fence = desktops
                .controls()
                .user_input(target.computer, true)
                .unwrap();
            desktops.send_user(target, batch, fence, Some(aimed.clone()))
        };

        user(vec![key(CONTROL, true)]).await.unwrap();
        let refused = session
            .send(
                vec![key(CONTROL, true), key(CONTROL, false)],
                None,
                Some(claim.fence()),
            )
            .await;
        drop(claim);
        user(vec![key(KEYSYM, true)]).await.unwrap();

        assert!(matches!(refused, Err(DesktopError::TookControl)));
        assert_eq!(fake.inputs(), [key(CONTROL, true), key(KEYSYM, true)]);
    }

    /// A left click on `FROM` of screenshot `id`.
    fn click_on(desktops: &Desktops, target: &DesktopTarget, id: &str) -> Act {
        click_on_as(desktops, target, SESSION, id)
    }

    /// A left click on `FROM` of screenshot `id` that `session` took.
    fn click_on_as(desktops: &Desktops, target: &DesktopTarget, session: &str, id: &str) -> Act {
        let aim = desktops.aim(target, session, id).unwrap();
        let point = aim.point(u32::from(FROM.0), u32::from(FROM.1)).unwrap();
        Act {
            inputs: input::click(point, Button::Left, 1),
            aim: Some(aim),
            targets: vec![point],
            cursor: None,
        }
    }

    #[tokio::test]
    async fn a_click_whose_target_changed_since_its_screenshot_is_refused() {
        let (desktops, target, fake) = opened();
        let shot = desktops
            .screenshot(&target, SESSION, None, false)
            .await
            .unwrap();
        let click = click_on(&desktops, &target, &shot.id);

        fake.repaint();
        let sent = desktops.send(&target, SESSION, click, None, None).await;

        assert!(matches!(sent, Err(DesktopError::TargetChanged(id)) if id == shot.id));
        assert!(fake.inputs().is_empty());
    }

    #[test_case(false, true ; "a_screen_the_click_draws_on")]
    #[test_case(true, false ; "a_screen_that_stays_still")]
    #[tokio::test]
    async fn a_click_tells_whether_the_screen_changed(still: bool, changed: bool) {
        let (desktops, target, fake) = opened();
        if still {
            fake.still();
        }
        let shot = desktops
            .screenshot(&target, SESSION, None, false)
            .await
            .unwrap();

        let click = click_on(&desktops, &target, &shot.id);
        let effect = desktops
            .send(&target, SESSION, click, None, None)
            .await
            .unwrap();

        assert_eq!(effect.changed, Some(changed));
        assert_eq!(effect.changed_near, Some(changed));
    }

    #[tokio::test]
    async fn a_click_that_changed_nothing_is_refused_again_until_a_new_screenshot() {
        let (desktops, target, fake) = opened();
        fake.still();
        let shot = desktops
            .screenshot(&target, SESSION, None, false)
            .await
            .unwrap();
        let click = || click_on(&desktops, &target, &shot.id);
        desktops
            .send(&target, SESSION, click(), None, None)
            .await
            .unwrap();
        let clicked = fake.inputs().len();

        let again = desktops.send(&target, SESSION, click(), None, None).await;
        let looked = desktops
            .screenshot(&target, SESSION, None, false)
            .await
            .unwrap();
        let after_looking = desktops
            .send(
                &target,
                SESSION,
                click_on(&desktops, &target, &looked.id),
                None,
                None,
            )
            .await;

        assert!(matches!(again, Err(DesktopError::Repeated)));
        assert!(after_looking.is_ok());
        assert_eq!(fake.inputs().len(), 2 * clicked);
    }

    #[tokio::test]
    async fn a_screenshot_of_an_unchanged_screen_is_a_note_naming_the_one_that_shows_it() {
        let (desktops, target, fake) = opened();
        let first = desktops
            .screenshot(&target, SESSION, None, false)
            .await
            .unwrap();

        let same = desktops
            .screenshot(&target, SESSION, None, false)
            .await
            .unwrap();
        let again = desktops
            .screenshot(&target, SESSION, None, false)
            .await
            .unwrap();
        fake.repaint();
        let changed = desktops
            .screenshot(&target, SESSION, None, false)
            .await
            .unwrap();

        assert!(first.png.is_some());
        assert_eq!(same.png, None);
        assert_eq!(same.unchanged_since.as_ref(), Some(&first.id));
        assert_eq!(again.unchanged_since.as_ref(), Some(&first.id));
        assert!(desktops.aim(&target, SESSION, &same.id).is_ok());
        assert!(changed.png.is_some() && changed.unchanged_since.is_none());
    }

    #[tokio::test]
    async fn a_click_asked_for_a_screenshot_answers_one_to_aim_into() {
        let (desktops, target, _fake) = opened();
        let shot = desktops
            .screenshot(&target, SESSION, None, false)
            .await
            .unwrap();

        let click = click_on(&desktops, &target, &shot.id);
        let effect = desktops
            .send(&target, SESSION, click, None, Some(DEFAULT_MAX_DIMENSION))
            .await
            .unwrap();
        let after = effect.screenshot.unwrap();

        assert!(after.png.is_some());
        assert!(desktops.aim(&target, SESSION, &after.id).is_ok());
    }

    #[tokio::test]
    async fn a_click_after_the_screen_changed_size_is_refused_unsent() {
        let (desktops, target, fake) = opened();
        let shot = desktops
            .screenshot(&target, SESSION, None, false)
            .await
            .unwrap();
        let click = click_on(&desktops, &target, &shot.id);

        fake.resize(FAKE_WIDTH / 2, FAKE_HEIGHT / 2);
        let sent = desktops.send(&target, SESSION, click, None, None).await;

        assert!(matches!(sent, Err(DesktopError::ScreenChanged)));
        assert!(fake.inputs().is_empty());
    }

    #[tokio::test]
    async fn another_sessions_screenshots_are_its_own() {
        let (desktops, target, _fake) = opened();
        let first = desktops
            .screenshot(&target, SESSION, None, false)
            .await
            .unwrap();

        let other = desktops
            .screenshot(&target, OTHER_SESSION, None, false)
            .await
            .unwrap();
        let aimed = desktops.aim(&target, OTHER_SESSION, &first.id);

        assert!(other.png.is_some() && other.unchanged_since.is_none());
        assert!(matches!(
            aimed,
            Err(DesktopError::Shot(ShotError::Unknown(id))) if id == first.id
        ));
    }

    #[tokio::test]
    async fn a_fresh_screenshot_is_a_png_even_of_an_unchanged_screen() {
        let (desktops, target, _fake) = opened();
        desktops
            .screenshot(&target, SESSION, None, false)
            .await
            .unwrap();

        let fresh = desktops
            .screenshot(&target, SESSION, None, true)
            .await
            .unwrap();

        assert!(fresh.png.is_some() && fresh.unchanged_since.is_none());
    }

    #[tokio::test]
    async fn the_screenshot_a_click_asked_for_leaves_the_repeat_guard_armed() {
        let (desktops, target, fake) = opened();
        fake.still();
        let shot = desktops
            .screenshot(&target, SESSION, None, false)
            .await
            .unwrap();
        let click = || click_on(&desktops, &target, &shot.id);

        let first = desktops
            .send(&target, SESSION, click(), None, Some(DEFAULT_MAX_DIMENSION))
            .await
            .unwrap();
        let clicked = fake.inputs().len();
        let again = desktops.send(&target, SESSION, click(), None, None).await;

        assert_eq!(first.changed, Some(false));
        assert_eq!(
            first.screenshot.and_then(|after| after.unchanged_since),
            Some(shot.id.clone())
        );
        assert!(matches!(again, Err(DesktopError::Repeated)));
        assert_eq!(fake.inputs().len(), clicked);
    }

    #[tokio::test]
    async fn another_sessions_unfelt_click_does_not_refuse_this_ones() {
        let (desktops, target, fake) = opened();
        fake.still();
        let mine = desktops
            .screenshot(&target, SESSION, None, false)
            .await
            .unwrap();
        let theirs = desktops
            .screenshot(&target, OTHER_SESSION, None, false)
            .await
            .unwrap();
        desktops
            .send(
                &target,
                OTHER_SESSION,
                click_on_as(&desktops, &target, OTHER_SESSION, &theirs.id),
                None,
                None,
            )
            .await
            .unwrap();

        let sent = desktops
            .send(
                &target,
                SESSION,
                click_on(&desktops, &target, &mine.id),
                None,
                None,
            )
            .await;

        assert!(sent.is_ok());
    }

    #[tokio::test]
    async fn two_identical_clicks_at_once_on_a_still_screen_are_never_both_sent() {
        let (desktops, target, fake) = opened();
        fake.still();
        let shot = desktops
            .screenshot(&target, SESSION, None, false)
            .await
            .unwrap();
        let click = || click_on(&desktops, &target, &shot.id);

        let (one, other) = tokio::join!(
            desktops.send(&target, SESSION, click(), None, None),
            desktops.send(&target, SESSION, click(), None, None),
        );

        let repeated = [&one, &other]
            .iter()
            .filter(|sent| matches!(sent, Err(DesktopError::Repeated)))
            .count();
        assert_eq!(repeated, 1);
        assert_eq!(fake.inputs(), input::click(FROM, Button::Left, 1));
    }

    #[tokio::test]
    async fn a_screen_not_redrawn_after_a_click_leaves_what_changed_unknown_and_unguarded() {
        let (desktops, target, fake) = opened();
        fake.still();
        let shot = desktops
            .screenshot(&target, SESSION, None, false)
            .await
            .unwrap();
        let click = || click_on(&desktops, &target, &shot.id);

        fake.unsettle_after_input();
        let unsettled = desktops
            .send(&target, SESSION, click(), None, None)
            .await
            .unwrap();
        let again = desktops.send(&target, SESSION, click(), None, None).await;

        assert_eq!((unsettled.changed, unsettled.settled), (None, false));
        assert!(again.is_ok());
    }

    /// Paints a cursor-sized block beside the target of a click on `FROM`.
    fn beside_the_target(fake: &FakeDesktop, blinking: bool) {
        fake.paint(
            Rect {
                x: FROM.0 + BESIDE,
                y: FROM.1,
                width: CURSOR_WIDTH,
                height: CURSOR_HEIGHT,
            },
            blinking,
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_cursor_blinking_beside_the_target_does_not_refuse_the_click() {
        let (desktops, target, fake) = opened();
        fake.still();
        beside_the_target(&fake, true);
        let shot = desktops
            .screenshot(&target, SESSION, None, false)
            .await
            .unwrap();

        let click = click_on(&desktops, &target, &shot.id);
        let sent = desktops.send(&target, SESSION, click, None, None).await;

        assert!(sent.is_ok());
        assert_eq!(fake.inputs(), input::click(FROM, Button::Left, 1));
    }

    #[test_case(false ; "same_phase")]
    #[test_case(true ; "other_phase")]
    #[tokio::test(start_paused = true)]
    async fn a_cursor_blinking_beside_a_click_that_changed_nothing_refuses_it_again(flip: bool) {
        let (desktops, target, fake) = opened();
        fake.still();
        beside_the_target(&fake, true);
        let shot = desktops
            .screenshot(&target, SESSION, None, false)
            .await
            .unwrap();
        let click = || click_on(&desktops, &target, &shot.id);
        let first = desktops
            .send(&target, SESSION, click(), None, None)
            .await
            .unwrap();

        if flip {
            fake.picture().await;
        }
        let again = desktops.send(&target, SESSION, click(), None, None).await;

        assert_eq!(first.changed, Some(false));
        assert!(matches!(again, Err(DesktopError::Repeated)));
        assert_eq!(fake.inputs(), input::click(FROM, Button::Left, 1));
    }

    /// Opens a still desktop where a click on `FROM` makes a `width` by `height` block appear
    /// blinking beside it, and clicks once, answering the click's screenshot and what it did.
    async fn clicked_drawing(
        (width, height): (u16, u16),
    ) -> (Desktops, DesktopTarget, Arc<FakeDesktop>, String, Effect) {
        let (desktops, target, fake) = opened();
        fake.still();
        let shot = desktops
            .screenshot(&target, SESSION, None, false)
            .await
            .unwrap();
        fake.blink_after_input(Rect {
            x: FROM.0 + BESIDE,
            y: FROM.1,
            width,
            height,
        });
        let click = click_on(&desktops, &target, &shot.id);
        let effect = desktops
            .send(&target, SESSION, click, None, None)
            .await
            .unwrap();
        (desktops, target, fake, shot.id, effect)
    }

    #[test_case(CARET ; "a_caret_that_appeared")]
    #[test_case(CHECKBOX ; "a_ticked_checkbox_too_as_an_accepted_trade_off")]
    #[tokio::test(start_paused = true)]
    async fn a_click_that_changed_only_a_caret_sized_area_leaves_it_unknown_and_refuses_a_repeat(
        size: (u16, u16),
    ) {
        let (desktops, target, fake, shot, first) = clicked_drawing(size).await;

        let again = desktops
            .send(
                &target,
                SESSION,
                click_on(&desktops, &target, &shot),
                None,
                None,
            )
            .await;

        assert_eq!((first.changed, first.changed_near), (None, None));
        assert_eq!(first.note, Some(CARET_SIZED));
        assert!(matches!(again, Err(DesktopError::Repeated)), "{again:?}");
        assert_eq!(fake.inputs(), input::click(FROM, Button::Left, 1));
    }

    #[tokio::test(start_paused = true)]
    async fn a_click_that_changed_more_than_a_caret_counts_as_changed_and_arms_no_guard() {
        let (desktops, target, fake, _, first) = clicked_drawing(LABEL).await;

        let armed = lock(&desktops.shots)
            .repeated(target.computer, SESSION, &fake.inputs())
            .is_some();

        assert_eq!(
            (first.changed, first.changed_near),
            (Some(true), Some(true))
        );
        assert_eq!(first.note, None);
        assert!(!armed);
    }

    #[tokio::test]
    async fn a_takeover_mid_batch_may_have_sent_some_of_it() {
        let (desktops, target, fake) = opened();
        let pause = fake.pause_after(FIRST_INPUTS);
        let serial = desktops.serialize(&target).await;
        let typed = Act::untargeted(keys::typed(TYPED).unwrap());

        let sending = desktops.send_serialized(&serial, &target, SESSION, typed, None, None);
        let taking = async {
            pause.reached().await;
            desktops.controls().take_over(target.computer);
            pause.resume();
        };
        let (sent, ()) = tokio::join!(sending, taking);

        let failure = sent.unwrap_err();
        assert!(matches!(failure.error, DesktopError::TookControl));
        assert!(failure.maybe_sent);
    }

    #[tokio::test]
    async fn a_refusal_before_any_input_says_nothing_was_sent() {
        let (desktops, target, fake) = opened();
        desktops.controls().take_over(target.computer);
        let serial = desktops.serialize(&target).await;
        let typed = Act::untargeted(keys::typed(TYPED).unwrap());

        let sent = desktops
            .send_serialized(&serial, &target, SESSION, typed, None, None)
            .await;

        let failure = sent.unwrap_err();
        assert!(matches!(failure.error, DesktopError::UserHolds));
        assert!(!failure.maybe_sent);
        assert!(fake.inputs().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn a_block_that_appeared_beside_the_target_refuses_the_click_unsent() {
        let (desktops, target, fake) = opened();
        fake.still();
        let shot = desktops
            .screenshot(&target, SESSION, None, false)
            .await
            .unwrap();
        let click = click_on(&desktops, &target, &shot.id);

        beside_the_target(&fake, false);
        let sent = desktops.send(&target, SESSION, click, None, None).await;

        assert!(matches!(sent, Err(DesktopError::TargetChanged(id)) if id == shot.id));
        assert!(fake.inputs().is_empty());
    }

    fn read(size: (u16, u16)) -> Read {
        let output = json!({
            "version": HELPER_VERSION,
            "screen": {
                "session": X_SESSION, "size": [size.0, size.1], "pointer": null, "desktop": 0,
                "desktops": 1, "names": [], "active": null, "truncated": false, "moving": false,
                "clients": [{
                    "xid": 1, "pid": 1, "title": "Terminal", "class": "xfce4-terminal",
                    "type": "normal", "states": [], "urgent": false, "transient_for": null,
                    "desktop": 0, "bounds": [0, 0, 100, 100], "managed": true,
                }],
            },
        });
        let sample = windows::parse(&serde_json::to_vec(&output).unwrap()).unwrap();
        Read {
            sample,
            at: Instant::now(),
        }
    }

    fn viewing(session: &str) -> Viewing<'_> {
        Viewing {
            session,
            run: None,
            advance: true,
            compact: false,
            titled: None,
        }
    }

    #[tokio::test]
    async fn windows_read_on_a_screen_of_another_size_are_left_out() {
        let (desktops, target, _fake) = opened();
        let shot = desktops
            .screenshot(&target, SESSION, None, false)
            .await
            .unwrap();
        let listed = (FAKE_WIDTH / 2, FAKE_HEIGHT);

        let context = desktops.context(&target, &shot, &read(listed), viewing(SESSION));

        assert_eq!(
            context,
            Err(WindowsError::Size {
                listed,
                shown: (FAKE_WIDTH, FAKE_HEIGHT)
            })
        );
    }

    #[tokio::test]
    async fn a_moved_desktop_forgets_what_each_caller_saw() {
        let (desktops, opened) = desktops();
        let target = target();
        let size = (FAKE_WIDTH, FAKE_HEIGHT);
        let shot = desktops
            .screenshot(&target, SESSION, None, true)
            .await
            .unwrap();
        desktops
            .context(&target, &shot, &read(size), viewing(SESSION))
            .unwrap();
        let moved = DesktopTarget {
            port: PORT + 1,
            ..target
        };
        let shot = desktops
            .screenshot(&moved, SESSION, None, true)
            .await
            .unwrap();

        let context = desktops
            .context(&moved, &shot, &read(size), viewing(SESSION))
            .unwrap();

        assert_eq!(lock(&opened).len(), 2);
        assert_eq!(context.tracked.unwrap().since, None);
    }

    #[tokio::test]
    async fn an_input_starts_what_it_asked_once_the_screen_after_it_was_read() {
        let (desktops, target, fake) = opened();
        let started = Arc::new(AtomicBool::new(false));
        let starts = Arc::clone(&started);
        let screenshot = AfterShot {
            max: DEFAULT_MAX_DIMENSION,
            settled: Some(Box::new(move || starts.store(true, Ordering::SeqCst))),
        };
        let serial = desktops.serialize(&target).await;

        let effect = desktops
            .send_serialized(
                &serial,
                &target,
                SESSION,
                Act::untargeted(input::click(FROM, Button::Left, 1)),
                None,
                Some(screenshot),
            )
            .await
            .unwrap();

        assert!(started.load(Ordering::SeqCst));
        assert!(effect.screenshot.is_some());
        assert!(!fake.inputs().is_empty());
    }
}
