//! The one stream of each computer's screen that every viewer of its desktop shares: a task reads
//! the picture once a tick and marks the bands that changed, and each JPEG the viewers need is
//! encoded once a tick for all of them at the same quality.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use caudra_browser::wire::Codec;
use caudra_computer::desktop::budget::PixelBudget;
use caudra_computer::desktop::screen::{Frame, MAX_PIXELS, Rect};
use caudra_computer::desktop::stream::{self, Encoding};
use caudra_computer::desktop::{DesktopTarget, Desktops};
use caudra_storage::id::ComputerId;
use tokio::sync::{OnceCell, watch};
use tokio::task;
use tokio::time::{MissedTickBehavior, interval};

use super::ComputerService;
use super::service::lock;

/// How often a stream looks for a changed screen.
const POLL: Duration = Duration::from_millis(60);
const RECHECK_BOOT: Duration = Duration::from_secs(2);
/// The viewers one computer's desktop streams to at once.
pub(super) const MAX_VIEWERS: usize = 4;
/// The pixels a computer's viewers are sent each second, all of them together.
const OUTGOING_PIXELS_PER_SECOND: u64 = 2 * MAX_PIXELS as u64;

type Encoded = Arc<OnceCell<Option<Arc<[u8]>>>>;
/// A rectangle's `[x, y, width, height]`, its codec, and for a JPEG, the quality and the bits of
/// the scale.
type EncodeKey = ([u16; 4], Codec, u8, u64);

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
            if stream.boot > target.boot() {
                return None;
            }
            if stream.boot == target.boot() && stream.latest().is_ok() {
                return (Arc::strong_count(&stream) <= MAX_VIEWERS).then_some(stream);
            }
        }
        streams.retain(|_, stream| stream.strong_count() > 0);
        let (ticks, watched) = watch::channel(None);
        let stream = Arc::new(Stream {
            boot: target.boot(),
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
    pub(super) boot: Option<u64>,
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
    /// How many ticks so far changed the screen, this one included when it did.
    pub(super) damage: u64,
    encodes: Mutex<HashMap<EncodeKey, Encoded>>,
}

impl Tick {
    /// `rect` of the screen as `encoding` asks, encoded once for every viewer that asks for the
    /// same.
    pub(super) async fn encoded(
        &self,
        desktops: &Desktops,
        rect: &Rect,
        encoding: Encoding,
    ) -> Option<Arc<[u8]>> {
        let key = encode_key(rect, encoding);
        let cell = Arc::clone(lock(&self.encodes).entry(key).or_default());
        cell.get_or_init(|| async {
            let _permit = desktops.encoding().await?;
            let (frame, rect) = (self.frame.clone(), rect.clone());
            task::spawn_blocking(move || stream::encode(&frame, &rect, encoding))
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

fn encode_key(rect: &Rect, encoding: Encoding) -> EncodeKey {
    let at = [rect.x, rect.y, rect.width, rect.height];
    match encoding {
        Encoding::Jpeg { quality, scale } => (at, codec(encoding), quality, scale.to_bits()),
        Encoding::Png => (at, codec(encoding), 0, 0),
    }
}

/// The codec a frame of `encoding` tells the viewer it decodes with.
pub(super) fn codec(encoding: Encoding) -> Codec {
    match encoding {
        Encoding::Jpeg { .. } => Codec::Jpeg,
        Encoding::Png => Codec::Png,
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
    let mut damage = 0;
    let mut checked = Instant::now();
    while stream.strong_count() > 0 {
        poll.tick().await;
        let desktop = if let Some(desktop) = desktops.open(&target)
            && checked.elapsed() < RECHECK_BOOT
        {
            desktop
        } else {
            let Ok(computers) = service.computers().await else {
                return;
            };
            let Ok(current) = computers
                .desktop_at(&name, Some(&target.computer), target.boot())
                .await
            else {
                return;
            };
            target = current;
            checked = Instant::now();
            desktops.session(&target)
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
            let damaged = bands.contains(&true);
            for (at, band) in changed.iter_mut().zip(bands) {
                if band {
                    *at = number;
                }
            }
            (frame, changed, damaged)
        })
        .await;
        let Ok((frame, changed, damaged)) = marked else {
            return;
        };
        damage += u64::from(damaged);
        ticks.send_replace(Some(Arc::new(Tick {
            target: target.clone(),
            frame,
            changed,
            damage,
            encodes: Mutex::default(),
        })));
    }
}

#[cfg(test)]
mod tests {
    use caudra_computer::desktop::screen::Rect;
    use caudra_computer::desktop::stream::Encoding;

    use super::encode_key;

    const QUALITY: u8 = 80;
    const FULL: f64 = 1.0;
    const BAND: Rect = Rect {
        x: 0,
        y: 64,
        width: 1280,
        height: 64,
    };

    #[test]
    fn a_png_and_a_jpeg_of_the_same_rectangle_are_encoded_apart() {
        let jpeg = encode_key(
            &BAND,
            Encoding::Jpeg {
                quality: QUALITY,
                scale: FULL,
            },
        );

        assert_ne!(jpeg, encode_key(&BAND, Encoding::Png));
    }
}
