//! Desktops that draw generated frames and record the input sent to them, so the server's desktop
//! calls run in tests without a VM.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use caudra_storage::id::ComputerId;
use tokio::sync::Notify;

use super::control::Fence;
use super::input::Input;
use super::screen::{Frame, Geometry};
use super::{Connector, Desktop, DesktopError, DesktopTarget, lock};

pub const FAKE_WIDTH: u16 = 1280;
pub const FAKE_HEIGHT: u16 = 800;

/// A desktop whose picture changes with every input it receives, unless it was told to stay
/// still.
pub struct FakeDesktop {
    geometry: Mutex<Geometry>,
    inputs: Mutex<Vec<Input>>,
    shade: AtomicU8,
    still: AtomicBool,
    closed: AtomicBool,
    pause: Mutex<Option<(usize, Arc<Pause>)>>,
}

/// Where a fake stops mid-batch until the test lets it go on.
#[derive(Default)]
pub struct Pause {
    reached: Notify,
    resume: Notify,
}

impl Pause {
    pub async fn reached(&self) {
        self.reached.notified().await;
    }

    pub fn resume(&self) {
        self.resume.notify_one();
    }
}

impl Default for FakeDesktop {
    fn default() -> Self {
        Self {
            geometry: Mutex::new(Geometry {
                width: FAKE_WIDTH,
                height: FAKE_HEIGHT,
                generation: 0,
                epoch: 1,
            }),
            inputs: Mutex::default(),
            shade: AtomicU8::default(),
            still: AtomicBool::default(),
            closed: AtomicBool::default(),
            pause: Mutex::default(),
        }
    }
}

impl FakeDesktop {
    /// Gives the screen a new size, as a guest changing resolution does.
    pub fn resize(&self, width: u16, height: u16) {
        let mut geometry = lock(&self.geometry);
        *geometry = Geometry {
            width,
            height,
            generation: geometry.generation + 1,
            epoch: geometry.epoch,
        };
    }

    /// Connects again, as after the guest dropped the session.
    pub fn reconnect(&self) {
        lock(&self.geometry).epoch += 1;
    }

    /// Keeps the picture as it is whatever input arrives, as a screen the input has no effect on.
    pub fn still(&self) {
        self.still.store(true, Ordering::Relaxed);
    }

    /// Draws a new picture without any input, as an application changing on its own.
    pub fn repaint(&self) {
        self.shade.fetch_add(1, Ordering::Relaxed);
    }

    pub fn inputs(&self) -> Vec<Input> {
        lock(&self.inputs).clone()
    }

    pub fn closed(&self) -> bool {
        self.closed.load(Ordering::Relaxed)
    }

    /// Stops the batch that records the `inputs`th input until the pause is resumed.
    pub fn pause_after(&self, inputs: usize) -> Arc<Pause> {
        let pause = Arc::new(Pause::default());
        *lock(&self.pause) = Some((inputs, Arc::clone(&pause)));
        pause
    }
}

#[async_trait]
impl Desktop for FakeDesktop {
    async fn frame(&self) -> Result<Frame, DesktopError> {
        let geometry = lock(&self.geometry).clone();
        let shade = self.shade.load(Ordering::Relaxed);
        let pixels = (0..usize::from(geometry.height))
            .flat_map(|y| {
                (0..usize::from(geometry.width)).map(move |x| [x as u8, y as u8, shade, 0])
            })
            .flatten()
            .collect::<Vec<u8>>();
        Ok(Frame {
            geometry,
            pixels: Arc::new(pixels),
        })
    }

    fn geometry(&self) -> Option<Geometry> {
        Some(lock(&self.geometry).clone())
    }

    async fn picture(&self) -> Option<Frame> {
        self.frame().await.ok()
    }

    async fn send(
        &self,
        inputs: Vec<Input>,
        aimed: Option<Geometry>,
        fence: Option<Fence>,
    ) -> Result<(), DesktopError> {
        if aimed.is_some_and(|aimed| aimed != *lock(&self.geometry)) {
            return Err(DesktopError::ScreenChanged);
        }
        for input in inputs {
            let recorded = {
                let _standing = match &fence {
                    Some(fence) => {
                        let standing = fence.standing().ok_or(DesktopError::TookControl)?;
                        fence.wrote(&input);
                        Some(standing)
                    }
                    None => None,
                };
                if !self.still.load(Ordering::Relaxed) {
                    self.repaint();
                }
                let mut recorded = lock(&self.inputs);
                recorded.push(input);
                recorded.len()
            };
            let pause = lock(&self.pause)
                .take_if(|(after, _)| *after == recorded)
                .map(|(_, pause)| pause);
            if let Some(pause) = pause {
                pause.reached.notify_one();
                pause.resume.notified().await;
            }
        }
        Ok(())
    }

    fn close(&self) {
        self.closed.store(true, Ordering::Relaxed);
    }
}

/// The fake desktops of every computer a test reached, one each.
#[derive(Default)]
pub struct FakeDesktops {
    desktops: Mutex<HashMap<ComputerId, Arc<FakeDesktop>>>,
}

impl FakeDesktops {
    pub fn desktop(&self, computer: ComputerId) -> Arc<FakeDesktop> {
        Arc::clone(lock(&self.desktops).entry(computer).or_default())
    }

    pub fn connector(self: &Arc<Self>) -> Connector {
        let desktops = Arc::clone(self);
        Arc::new(move |target: &DesktopTarget| {
            desktops.desktop(target.computer) as Arc<dyn Desktop>
        })
    }
}
