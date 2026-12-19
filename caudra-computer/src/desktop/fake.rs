//! Desktops that draw generated frames and record the input sent to them, so the server's desktop
//! calls run in tests without a VM.

use std::collections::HashMap;
use std::mem;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use caudra_storage::id::ComputerId;
use tokio::sync::Notify;

use super::control::Fence;
use super::input::Input;
use super::patch::TargetCheck;
use super::screen::{BYTES_PER_PIXEL, Cursor, Frame, Geometry, Rect};
use super::{Connector, Desktop, DesktopError, DesktopTarget, lock};

pub const FAKE_WIDTH: u16 = 1280;
pub const FAKE_HEIGHT: u16 = 800;
const PAINTED: u8 = u8::MAX;

/// A desktop whose picture changes with every input it receives, unless it was told to stay
/// still.
pub struct FakeDesktop {
    geometry: Mutex<Geometry>,
    inputs: Mutex<Vec<Input>>,
    shade: AtomicU8,
    still: AtomicBool,
    closed: AtomicBool,
    pause: Mutex<Option<(usize, Arc<Pause>)>>,
    /// Blocks painted over the picture, and whether each blinks: shown on every other look.
    blocks: Mutex<Vec<(Rect, bool)>>,
    /// Blocks the next input makes appear, blinking.
    on_input: Mutex<Vec<Rect>>,
    looks: AtomicUsize,
    /// Whether the look after the next input fails as though the guest never drew again.
    unsettle: AtomicBool,
    unsettled: AtomicBool,
    cursor: Mutex<Option<Arc<Cursor>>>,
    /// Whether it was given a size to keep, which it then keeps as the screen changes.
    kept: AtomicBool,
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
            blocks: Mutex::default(),
            on_input: Mutex::default(),
            looks: AtomicUsize::default(),
            unsettle: AtomicBool::default(),
            unsettled: AtomicBool::default(),
            cursor: Mutex::default(),
            kept: AtomicBool::default(),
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

    /// Draws its pointer as `cursor`, as a guest that sets the cursor shape does.
    pub fn set_cursor(&self, cursor: Option<Cursor>) {
        *lock(&self.cursor) = cursor.map(Arc::new);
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

    /// Paints `rect` white, on every look or, `blinking`, on every other one.
    pub fn paint(&self, rect: Rect, blinking: bool) {
        lock(&self.blocks).push((rect, blinking));
    }

    /// Makes `rect` appear blinking once the next input arrives, shown on the first look after
    /// it, as a caret does in a field the input focused.
    pub fn blink_after_input(&self, rect: Rect) {
        lock(&self.on_input).push(rect);
    }

    /// Makes the first look after the next input fail, as when the guest does not draw again
    /// in time.
    pub fn unsettle_after_input(&self) {
        self.unsettle.store(true, Ordering::Relaxed);
    }

    /// The picture as it stands, `shown` telling whether blinking blocks are on.
    fn draw(&self, shown: bool) -> Frame {
        let geometry = lock(&self.geometry).clone();
        let shade = self.shade.load(Ordering::Relaxed);
        let width = usize::from(geometry.width);
        let mut pixels = (0..usize::from(geometry.height))
            .flat_map(|y| (0..width).map(move |x| [x as u8, y as u8, shade, 0]))
            .flatten()
            .collect::<Vec<u8>>();
        for (rect, blinking) in lock(&self.blocks).iter() {
            if *blinking && !shown {
                continue;
            }
            for row in rect.y..rect.y + rect.height {
                let start = (usize::from(row) * width + usize::from(rect.x)) * BYTES_PER_PIXEL;
                let end = start + usize::from(rect.width) * BYTES_PER_PIXEL;
                pixels[start..end].fill(PAINTED);
            }
        }
        Frame {
            geometry,
            pixels: Arc::new(pixels),
        }
    }

    /// The picture on this look, which flips the blinking blocks for the next.
    fn look(&self) -> Frame {
        let looks = self.looks.fetch_add(1, Ordering::Relaxed);
        self.draw(looks.is_multiple_of(2))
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
        match self.unsettled.swap(false, Ordering::Relaxed) {
            true => Err(DesktopError::Unsettled),
            false => Ok(self.look()),
        }
    }

    fn geometry(&self) -> Option<Geometry> {
        Some(lock(&self.geometry).clone())
    }

    fn cursor(&self) -> Option<Arc<Cursor>> {
        lock(&self.cursor).clone()
    }

    async fn picture(&self) -> Option<Frame> {
        Some(self.look())
    }

    async fn send(
        &self,
        inputs: Vec<Input>,
        check: Option<TargetCheck>,
        fence: Option<Fence>,
    ) -> Result<(), DesktopError> {
        if let Some(check) = check {
            if *check.aimed() != *lock(&self.geometry) {
                return Err(DesktopError::ScreenChanged);
            }
            if !check.regions.is_empty() {
                let shown = self.looks.load(Ordering::Relaxed).is_multiple_of(2);
                if check.changed(&self.draw(shown)) {
                    return Err(DesktopError::TargetChanged(check.id));
                }
            }
        }
        if self.unsettle.swap(false, Ordering::Relaxed) {
            self.unsettled.store(true, Ordering::Relaxed);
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
        let appeared = mem::take(&mut *lock(&self.on_input));
        if !appeared.is_empty() {
            lock(&self.blocks).extend(appeared.into_iter().map(|rect| (rect, true)));
            self.looks.store(0, Ordering::Relaxed);
        }
        Ok(())
    }

    async fn resize(
        &self,
        width: u16,
        height: u16,
        fence: Option<Fence>,
    ) -> Result<(), DesktopError> {
        if fence.as_ref().is_some_and(Fence::lost) {
            return Err(DesktopError::TookControl);
        }
        self.keep_size(width, height);
        Ok(())
    }

    fn keep_size(&self, width: u16, height: u16) {
        self.kept.store(true, Ordering::Relaxed);
        let unchanged = {
            let geometry = lock(&self.geometry);
            (geometry.width, geometry.height) == (width, height)
        };
        if !unchanged {
            FakeDesktop::resize(self, width, height);
        }
    }

    fn kept_size(&self) -> Option<(u16, u16)> {
        let geometry = lock(&self.geometry);
        self.kept
            .load(Ordering::Relaxed)
            .then_some((geometry.width, geometry.height))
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
