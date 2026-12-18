//! The one stream of each computer's screen that every viewer of its desktop shares: a task reads
//! the picture once a tick and marks the bands that changed, and each JPEG the viewers need is
//! encoded once a tick for all of them at the same quality.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use caudra_computer::desktop::budget::PixelBudget;
use caudra_computer::desktop::screen::{Frame, MAX_PIXELS, Rect};
use caudra_computer::desktop::{DesktopTarget, Desktops, stream};
use caudra_storage::id::ComputerId;
use tokio::sync::{OnceCell, watch};
use tokio::task;
use tokio::time::{MissedTickBehavior, interval};

use super::ComputerService;
use super::service::lock;

/// How often a stream looks for a changed screen.
const POLL: Duration = Duration::from_millis(60);
/// The viewers one computer's desktop streams to at once.
pub(super) const MAX_VIEWERS: usize = 4;
/// The pixels a computer's viewers are sent each second, all of them together.
const OUTGOING_PIXELS_PER_SECOND: u64 = 2 * MAX_PIXELS as u64;

type Encoded = Arc<OnceCell<Option<Arc<[u8]>>>>;
/// A rectangle's `[x, y, width, height]`, the JPEG quality, and the bits of the scale.
type EncodeKey = ([u16; 4], u8, u64);

/// The streams of the computers someone views.
#[derive(Default)]
pub(super) struct Streams(Mutex<HashMap<ComputerId, Weak<Stream>>>);

impl Streams {
    /// A place in the stream of computer `name`'s desktop, started for its first viewer at
    /// `target`. None while [`MAX_VIEWERS`] watch it. The stream ends once no viewer holds it.
    pub(super) fn join(
        &self,
        service: &Arc<ComputerService>,
        name: &str,
        target: DesktopTarget,
    ) -> Option<Arc<Stream>> {
        let mut streams = lock(&self.0);
        if let Some(stream) = streams.get(&target.computer).and_then(Weak::upgrade) {
            return (Arc::strong_count(&stream) <= MAX_VIEWERS).then_some(stream);
        }
        streams.retain(|_, stream| stream.strong_count() > 0);
        let (ticks, watched) = watch::channel(None);
        let stream = Arc::new(Stream {
            ticks: watched,
            budget: Mutex::new(PixelBudget::new(OUTGOING_PIXELS_PER_SECOND, Instant::now())),
        });
        streams.insert(target.computer, Arc::downgrade(&stream));
        tokio::spawn(run(
            Arc::clone(service),
            name.to_owned(),
            target,
            Arc::downgrade(&stream),
            ticks,
        ));
        Some(stream)
    }

    /// Whether a viewer watches computer `computer`'s desktop.
    pub(super) fn viewed(&self, computer: ComputerId) -> bool {
        lock(&self.0)
            .get(&computer)
            .is_some_and(|stream| stream.strong_count() > 0)
    }
}

pub(super) struct Stream {
    ticks: watch::Receiver<Option<Arc<Tick>>>,
    budget: Mutex<PixelBudget>,
}

impl Stream {
    /// The screen as the stream read it last. Err once the stream ended, as when the computer
    /// stopped.
    pub(super) fn latest(&self) -> Result<Option<Arc<Tick>>, ()> {
        self.ticks.has_changed().map_err(drop)?;
        Ok(self.ticks.borrow().clone())
    }

    /// Spends `pixels` of what the viewers may be sent, refused past the budget.
    pub(super) fn charge(&self, pixels: u64) -> bool {
        lock(&self.budget).charge(pixels, Instant::now()).is_ok()
    }
}

/// The screen at one tick.
pub(super) struct Tick {
    pub(super) target: DesktopTarget,
    pub(super) frame: Frame,
    /// The tick each band last changed at, counted from one.
    pub(super) changed: Vec<u64>,
    encodes: Mutex<HashMap<EncodeKey, Encoded>>,
}

impl Tick {
    /// `rect` of the screen, scaled by `scale`, as a JPEG of `quality`, encoded once for every
    /// viewer that asks for the same.
    pub(super) async fn encoded(
        &self,
        desktops: &Desktops,
        rect: &Rect,
        quality: u8,
        scale: f64,
    ) -> Option<Arc<[u8]>> {
        let key = (
            [rect.x, rect.y, rect.width, rect.height],
            quality,
            scale.to_bits(),
        );
        let cell = Arc::clone(lock(&self.encodes).entry(key).or_default());
        cell.get_or_init(|| async {
            let _encoding = desktops.encoding().await?;
            let (frame, rect) = (self.frame.clone(), rect.clone());
            task::spawn_blocking(move || stream::encode(&frame, &rect, scale, quality))
                .await
                .ok()?
                .inspect_err(|error| tracing::debug!(%error, "a desktop frame did not encode"))
                .ok()
                .map(Arc::from)
        })
        .await
        .clone()
    }
}

/// Reads the screen each tick while a viewer holds `stream`, following the computer's desktop
/// to where it moved. Ends, and so ends its viewers, once the computer has no desktop.
async fn run(
    service: Arc<ComputerService>,
    name: String,
    mut target: DesktopTarget,
    stream: Weak<Stream>,
    ticks: watch::Sender<Option<Arc<Tick>>>,
) {
    let desktops = service.desktops();
    let mut poll = interval(POLL);
    poll.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut number = 0;
    while stream.strong_count() > 0 {
        poll.tick().await;
        let desktop = match desktops.viewed(&target) {
            Some(desktop) => desktop,
            None => match service.computers().await {
                Ok(computers) => match computers.desktop(&name, None).await {
                    Ok(moved) if moved != target => {
                        target = moved;
                        continue;
                    }
                    Ok(_) => desktops.session(&target),
                    Err(_) => return,
                },
                Err(_) => return,
            },
        };
        let Some(frame) = desktop.picture().await else {
            continue;
        };
        let before = ticks.borrow().clone().filter(|tick| tick.target == target);
        if before
            .as_ref()
            .is_some_and(|tick| Arc::ptr_eq(&tick.frame.pixels, &frame.pixels))
        {
            continue;
        }
        number += 1;
        let marked = task::spawn_blocking(move || {
            let bands = stream::changed_bands(before.as_ref().map(|tick| &tick.frame), &frame);
            let mut changed = before
                .map(|tick| tick.changed.clone())
                .filter(|changed| changed.len() == bands.len())
                .unwrap_or_else(|| vec![0; bands.len()]);
            for (at, band) in changed.iter_mut().zip(bands) {
                if band {
                    *at = number;
                }
            }
            (frame, changed)
        })
        .await;
        let Ok((frame, changed)) = marked else {
            return;
        };
        ticks.send_replace(Some(Arc::new(Tick {
            target: target.clone(),
            frame,
            changed,
            encodes: Mutex::default(),
        })));
    }
}
