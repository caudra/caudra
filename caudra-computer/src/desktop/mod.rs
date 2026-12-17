//! Computer desktops: one VNC session per running desktop computer, kept by the server, which
//! takes the screenshots agents point into and sends their pointer and keyboard input.

pub mod budget;
pub mod control;
#[cfg(debug_assertions)]
pub mod fake;
pub mod input;
pub mod keys;
pub mod listener;
pub mod rfb;
pub mod screen;
pub mod secret;
pub mod shots;
pub mod stream;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use caudra_config::computers::MAX_SCREENSHOT_PNG_BYTES;
use caudra_storage::id::ComputerId;
use thiserror::Error;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use self::control::{AgentCursor, Controls, Fence, HoldError, Refusal};
use self::input::Input;
use self::keys::KeyError;
use self::rfb::RfbDesktop;
use self::screen::{Frame, Geometry};
use self::shots::{Aim, ShotError, Shots};
use crate::registry::Readiness;

/// The first display a VNC server's port stands for, `:0` on 5900.
const VNC_BASE_PORT: u16 = 5900;
/// How many screenshots are encoded at once across every desktop.
const CONCURRENT_ENCODES: usize = 2;
pub const NO_SESSION: &str = "the desktop has no session open. Take a screenshot first.";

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
    #[error(transparent)]
    Hold(#[from] HoldError),
    #[error(transparent)]
    Shot(#[from] ShotError),
    #[error(transparent)]
    Key(#[from] KeyError),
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
    /// The screen once the guest has caught up with the input sent so far.
    async fn frame(&self) -> Result<Frame, DesktopError>;
    /// The screen shown now, when the guest drew on it since the session connected.
    fn geometry(&self) -> Option<Geometry>;
    /// The screen drawn so far, without waiting for it to settle. None while not connected.
    async fn picture(&self) -> Option<Frame>;
    /// Sends `inputs`, refused when the screen shown is no longer `aimed`, the one their
    /// coordinates point into, and cut short the moment `fence` falls: none of them is written
    /// after it.
    async fn send(
        &self,
        inputs: Vec<Input>,
        aimed: Option<Geometry>,
        fence: Option<Fence>,
    ) -> Result<(), DesktopError>;
    /// Ends the session at once, whoever still holds it.
    fn close(&self);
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
    encodes: Arc<Semaphore>,
    controls: Controls,
}

impl Desktops {
    pub fn new(connect: Connector) -> Self {
        Self {
            connect,
            sessions: Mutex::default(),
            shots: Mutex::default(),
            encodes: Arc::new(Semaphore::new(CONCURRENT_ENCODES)),
            controls: Controls::default(),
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
        let desktop = (self.connect)(target);
        let replaced = sessions.insert(target.computer, (target.clone(), Arc::clone(&desktop)));
        lock(&self.shots).forget(target.computer);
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
        drop(sessions);
        self.controls.close(computer);
        if let Some((_, closed)) = closed {
            closed.close();
        }
    }

    /// Takes a screenshot whose longer edge is at most `max_dimension`.
    pub async fn screenshot(
        &self,
        target: &DesktopTarget,
        max_dimension: Option<u32>,
    ) -> Result<Screenshot, DesktopError> {
        let max = shots::max_dimension(max_dimension)?;
        let session = self.session(target);
        let control = self.controls.generation(target.computer);
        let encoding = Arc::clone(&self.encodes)
            .acquire_owned()
            .await
            .map_err(|error| ShotError::Encode(error.to_string()))?;
        let frame = session.frame().await?;
        let geometry = frame.geometry.clone();
        let encoded = tokio::task::spawn_blocking(move || {
            let _encoding = encoding;
            shots::encode(&frame, max, MAX_SCREENSHOT_PNG_BYTES)
        })
        .await
        .map_err(|error| ShotError::Encode(error.to_string()))??;
        let sessions = lock(&self.sessions);
        let current = sessions
            .get(&target.computer)
            .is_some_and(|(known, open)| known == target && Arc::ptr_eq(open, &session));
        if !current || session.geometry().as_ref() != Some(&geometry) {
            return Err(DesktopError::ShotOutdated);
        }
        let id = lock(&self.shots).record(
            target.computer,
            geometry,
            (encoded.width, encoded.height),
            control,
            Instant::now(),
        );
        drop(sessions);
        Ok(Screenshot {
            id,
            png: encoded.png,
            width: encoded.width,
            height: encoded.height,
        })
    }

    /// Screenshot `id` to point into, while the screen shown is still the one it shows and the
    /// user has not taken the desktop since.
    pub fn aim(&self, target: &DesktopTarget, id: &str) -> Result<Aim, DesktopError> {
        let shown = self.open(target).and_then(|session| session.geometry());
        let aim = lock(&self.shots).aim(target.computer, id, shown.as_ref(), Instant::now())?;
        if aim.control() != self.controls.generation(target.computer) {
            return Err(DesktopError::TookControl);
        }
        Ok(aim)
    }

    /// Sends the agent's `inputs`, refused when the screen shown is no longer `aimed`, when the
    /// user holds the desktop or took it since `ticket`, and when no session is open to send them
    /// through. Once they are sent, the viewer shows the agent's pointer at `cursor`.
    pub async fn send(
        &self,
        target: &DesktopTarget,
        inputs: Vec<Input>,
        aimed: Option<Geometry>,
        ticket: Option<u64>,
        cursor: Option<AgentCursor>,
    ) -> Result<(), DesktopError> {
        let desktop = self
            .open(target)
            .ok_or_else(|| DesktopError::Unreachable(NO_SESSION.to_owned()))?;
        let claim = self.controls.claim(target.computer, ticket)?;
        desktop.send(inputs, aimed, Some(claim.fence())).await?;
        if let Some(cursor) = cursor {
            claim.point(cursor);
        }
        Ok(())
    }

    /// Sends the user's `inputs` from the viewer behind `fence`, the one
    /// [`Controls::user_input`] let them through with. The agent's clipboard writes into the
    /// guest end first, and the keys and buttons its written input left down come up.
    pub async fn send_user(
        &self,
        target: &DesktopTarget,
        inputs: Vec<Input>,
        fence: Fence,
    ) -> Result<(), DesktopError> {
        let session = self
            .viewed(target)
            .ok_or_else(|| DesktopError::Unreachable(NO_SESSION.to_owned()))?;
        self.controls.settle(target.computer).await;
        let mut batch = self.controls.release_before(target.computer, &inputs);
        batch.extend(inputs);
        if batch.is_empty() {
            return Ok(());
        }
        session.send(batch, None, Some(fence)).await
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

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    use caudra_config::computers::screenshot_id;
    use caudra_storage::id::ComputerId;
    use test_case::test_case;

    use super::fake::FakeDesktop;
    use super::input::{self, Button, Input};
    use super::keys;
    use super::shots::ShotError;
    use super::{Desktop, DesktopError, DesktopTarget, Desktops, NO_SESSION, lock};

    const PORT: u16 = 41000;
    const GUEST_PORT: u16 = 5901;
    const PASSWORD_FILE: &str = "/nonexistent/password";
    const KEYSYM: u32 = 0x61;
    const CONTROL: u32 = 0xffe3;
    const FROM: (u16, u16) = (10, 10);
    const TO: (u16, u16) = (200, 120);
    const TYPED: &str = "hello world";
    const FIRST_INPUTS: usize = 2;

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
            readiness: None,
        }
    }

    #[tokio::test]
    async fn a_moved_desktop_forgets_the_screenshots_of_its_old_session_and_closes_it() {
        let (desktops, opened) = desktops();
        let target = target();
        let shot = desktops.screenshot(&target, None).await.unwrap();
        let moved = DesktopTarget {
            port: PORT + 1,
            ..target
        };

        desktops.session(&moved);
        let aimed = desktops.aim(&moved, &shot.id);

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

        let aimed = desktops.aim(&target, &screenshot_id(1, 1));
        let sent = desktops
            .send(
                &target,
                vec![Input::Key {
                    keysym: KEYSYM,
                    down: true,
                }],
                None,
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
                input::click(FROM, Button::Left, 1),
                None,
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
        let shot = desktops.screenshot(&target, None).await.unwrap();

        desktops.controls().take_over(target.computer);
        let shown = desktops.controls().generation(target.computer);
        desktops.controls().hand_back(target.computer, shown, None);

        assert!(matches!(
            desktops.aim(&target, &shot.id),
            Err(DesktopError::TookControl)
        ));
    }

    #[tokio::test]
    async fn the_agent_sends_nothing_while_the_user_holds_the_desktop() {
        let (desktops, target, fake) = opened();
        desktops.controls().take_over(target.computer);

        let sent = desktops
            .send(&target, input::moved(FROM), None, None, None)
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

        let sending = desktops.send(&target, inputs, None, None, None);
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
    ) -> (Result<(), DesktopError>, Vec<Input>) {
        let (desktops, target, fake) = opened();
        let pause = fake.pause_after(written);
        let sending = desktops.send(&target, inputs, None, None, None);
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
            desktops.send_user(&target, batch, fence).await.unwrap();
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
        let (desktops, target) = (&desktops, &target);
        let user = move |batch: Vec<Input>| {
            let fence = desktops
                .controls()
                .user_input(target.computer, true)
                .unwrap();
            desktops.send_user(target, batch, fence)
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
}
