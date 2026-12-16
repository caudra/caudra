//! Desktops that draw generated frames and record the input sent to them, so the server's desktop
//! calls run in tests without a VM.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use caudra_storage::id::ComputerId;

use super::input::Input;
use super::screen::{Frame, Geometry};
use super::{Connector, Desktop, DesktopError, DesktopTarget, lock};

pub const FAKE_WIDTH: u16 = 1280;
pub const FAKE_HEIGHT: u16 = 800;

/// A desktop whose picture changes with every input it receives.
pub struct FakeDesktop {
    geometry: Mutex<Geometry>,
    inputs: Mutex<Vec<Input>>,
    closed: AtomicBool,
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
            closed: AtomicBool::default(),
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

    pub fn inputs(&self) -> Vec<Input> {
        lock(&self.inputs).clone()
    }

    pub fn closed(&self) -> bool {
        self.closed.load(Ordering::Relaxed)
    }
}

#[async_trait]
impl Desktop for FakeDesktop {
    async fn frame(&self) -> Result<Frame, DesktopError> {
        let geometry = lock(&self.geometry).clone();
        let shade = lock(&self.inputs).len() as u8;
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

    async fn send(&self, inputs: Vec<Input>, aimed: Option<Geometry>) -> Result<(), DesktopError> {
        if aimed.is_some_and(|aimed| aimed != *lock(&self.geometry)) {
            return Err(DesktopError::ScreenChanged);
        }
        lock(&self.inputs).extend(inputs);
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
