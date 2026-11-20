//! Copies a routed client connection to and from its device stream, throttled per device.

use std::{
    io,
    sync::{
        Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, split},
    time::{Instant, sleep, sleep_until},
};

const COPY_BUFFER: usize = 16 * 1024;
/// How many seconds of traffic a bucket may owe, so a stream never queues behind more than
/// that of its device's other streams.
const MAX_DEBT_SECS: f64 = 1.0;

/// A device's bandwidth budget, shared by all its streams. Takers go into debt and wait it off,
/// so a burst of one second's worth passes at once and the rest at `rate`. A taker that would
/// push the debt past [`MAX_DEBT_SECS`] waits until it fits first.
pub struct TokenBucket {
    rate: f64,
    state: Mutex<Bucket>,
}

struct Bucket {
    tokens: f64,
    updated: Instant,
}

impl TokenBucket {
    pub fn new(bytes_per_second: u64) -> Self {
        let rate = bytes_per_second.max(1) as f64;
        Self {
            rate,
            state: Mutex::new(Bucket {
                tokens: rate,
                updated: Instant::now(),
            }),
        }
    }

    pub async fn take(&self, bytes: usize) {
        loop {
            match self.reserve(bytes as f64, Instant::now()) {
                Ok(debt) if debt.is_zero() => return,
                Ok(debt) => return sleep(debt).await,
                Err(retry) => sleep(retry).await,
            }
        }
    }

    /// Takes `bytes` only if the debt stays within the limit [`TokenBucket::take`] keeps, for a
    /// datagram that is dropped rather than delayed. Streams that hold the bucket in debt thus
    /// leave datagrams their share instead of starving them.
    pub fn try_take(&self, bytes: usize) -> bool {
        let mut bucket = self.bucket(Instant::now());
        let bytes = bytes as f64;
        let fits = bucket.tokens - bytes >= -self.rate * MAX_DEBT_SECS;
        if fits {
            bucket.tokens -= bytes;
        }
        fits
    }

    /// Takes `bytes` if the debt stays within its limit and answers how long to wait it off,
    /// or answers how long until `bytes` fits. A take larger than the limit fits once the bucket
    /// owes nothing.
    fn reserve(&self, bytes: f64, now: Instant) -> Result<Duration, Duration> {
        let mut bucket = self.bucket(now);
        let needed = (bytes - self.rate * MAX_DEBT_SECS).min(0.0);
        if bucket.tokens < needed {
            return Err(Duration::from_secs_f64(
                (needed - bucket.tokens) / self.rate,
            ));
        }
        bucket.tokens -= bytes;
        Ok(Duration::from_secs_f64(
            (-bucket.tokens).max(0.0) / self.rate,
        ))
    }

    /// Whether the bucket has refilled, so a fresh one would be no different.
    pub fn is_full(&self) -> bool {
        self.bucket(Instant::now()).tokens >= self.rate
    }

    fn bucket(&self, now: Instant) -> MutexGuard<'_, Bucket> {
        let mut bucket = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let refill = now.duration_since(bucket.updated).as_secs_f64() * self.rate;
        bucket.tokens = (bucket.tokens + refill).min(self.rate);
        bucket.updated = now;
        bucket
    }
}

/// Bytes a splice carried, readable while it runs and after it fails.
#[derive(Default)]
pub struct Traffic {
    pub from_client: AtomicU64,
    pub to_client: AtomicU64,
    last_active_ms: AtomicU64,
}

/// Copies both ways until both sides finish, either side fails, or nothing moves for `idle`.
pub async fn splice<C, D>(
    client: C,
    device: D,
    bucket: &TokenBucket,
    idle: Duration,
    traffic: &Traffic,
) -> io::Result<()>
where
    C: AsyncRead + AsyncWrite,
    D: AsyncRead + AsyncWrite,
{
    let started = Instant::now();
    let (client_reader, client_writer) = split(client);
    let (device_reader, device_writer) = split(device);
    let copy = async {
        tokio::try_join!(
            pump(
                client_reader,
                device_writer,
                bucket,
                &traffic.from_client,
                traffic,
                started
            ),
            pump(
                device_reader,
                client_writer,
                bucket,
                &traffic.to_client,
                traffic,
                started
            ),
        )
    };
    let watchdog = async {
        loop {
            let last = Duration::from_millis(traffic.last_active_ms.load(Ordering::Relaxed));
            let deadline = started + last + idle;
            if Instant::now() >= deadline {
                return io::Error::new(io::ErrorKind::TimedOut, "stream idle");
            }
            sleep_until(deadline).await;
        }
    };
    tokio::select! {
        copied = copy => copied.map(drop),
        idle = watchdog => Err(idle),
    }
}

async fn pump(
    mut reader: impl AsyncRead + Unpin,
    mut writer: impl AsyncWrite + Unpin,
    bucket: &TokenBucket,
    counter: &AtomicU64,
    traffic: &Traffic,
    started: Instant,
) -> io::Result<()> {
    let mut buffer = vec![0; COPY_BUFFER];
    loop {
        let read = reader.read(&mut buffer).await?;
        if read == 0 {
            return writer.shutdown().await;
        }
        let active = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        traffic.last_active_ms.store(active, Ordering::Relaxed);
        bucket.take(read).await;
        writer.write_all(&buffer[..read]).await?;
        counter.fetch_add(read as u64, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use std::{
        io,
        sync::{Arc, atomic::Ordering},
        time::Duration,
    };

    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt, duplex},
        time::{Instant, advance},
    };

    use super::{TokenBucket, Traffic, splice};

    const RATE: u64 = 1_000;
    const IDLE: Duration = Duration::from_secs(30);
    const PIPE: usize = 64 * 1024;
    const REQUEST: &[u8] = b"client bytes";
    const ANSWER: &[u8] = b"device answer";
    const DATAGRAM: usize = 100;
    const STREAM_CHUNK: usize = 400;
    const TICK: Duration = Duration::from_millis(100);
    const TICKS: usize = 100;

    #[tokio::test(start_paused = true)]
    async fn bucket_passes_a_burst_then_throttles() {
        let bucket = TokenBucket::new(RATE);
        let started = Instant::now();
        bucket.take(RATE as usize).await;
        assert_eq!(started.elapsed(), Duration::ZERO);
        bucket.take(RATE as usize / 2).await;
        assert_eq!(started.elapsed(), Duration::from_millis(500));
    }

    #[tokio::test(start_paused = true)]
    async fn a_datagram_goes_into_debt_up_to_the_limit_streams_keep() {
        let bucket = TokenBucket::new(RATE);
        assert_eq!(
            bucket.reserve(RATE as f64, Instant::now()),
            Ok(Duration::ZERO)
        );

        assert!(bucket.try_take(RATE as usize - DATAGRAM));
        assert!(!bucket.try_take(2 * DATAGRAM));
        assert!(bucket.try_take(DATAGRAM));
        assert!(!bucket.try_take(1));
    }

    #[tokio::test(start_paused = true)]
    async fn datagrams_keep_a_share_while_a_stream_saturates_the_bucket() {
        let bucket = Arc::new(TokenBucket::new(RATE));
        let stream = Arc::clone(&bucket);
        let saturating = tokio::spawn(async move {
            loop {
                stream.take(STREAM_CHUNK).await;
            }
        });
        let mut delivered = 0;

        for _ in 0..TICKS {
            advance(TICK).await;
            delivered += usize::from(bucket.try_take(DATAGRAM));
        }

        saturating.abort();
        assert!(delivered >= TICKS / 4, "{delivered} of {TICKS}");
    }

    #[test]
    fn bucket_debt_stops_at_one_second() {
        let bucket = TokenBucket::new(RATE);
        let start = Instant::now();
        let rate = RATE as f64;
        assert_eq!(bucket.reserve(rate, start), Ok(Duration::ZERO));
        assert_eq!(bucket.reserve(rate, start), Ok(Duration::from_secs(1)));
        assert_eq!(
            bucket.reserve(rate / 2.0, start),
            Err(Duration::from_millis(500))
        );
        let later = start + Duration::from_millis(500);
        assert_eq!(
            bucket.reserve(rate / 2.0, later),
            Ok(Duration::from_secs(1))
        );
        assert_eq!(
            bucket.reserve(3.0 * rate, later),
            Err(Duration::from_secs(1))
        );
        let out_of_debt = later + Duration::from_secs(1);
        assert_eq!(
            bucket.reserve(3.0 * rate, out_of_debt),
            Ok(Duration::from_secs(3))
        );
    }

    #[tokio::test(start_paused = true)]
    async fn splice_copies_both_ways_and_counts_bytes() {
        let (client, mut client_peer) = duplex(PIPE);
        let (device, mut device_peer) = duplex(PIPE);
        let bucket = TokenBucket::new(RATE);
        let traffic = Traffic::default();
        let peers = async {
            client_peer.write_all(REQUEST).await.unwrap();
            client_peer.shutdown().await.unwrap();
            let mut request = Vec::new();
            device_peer.read_to_end(&mut request).await.unwrap();
            assert_eq!(request, REQUEST);
            device_peer.write_all(ANSWER).await.unwrap();
            device_peer.shutdown().await.unwrap();
            let mut answer = Vec::new();
            client_peer.read_to_end(&mut answer).await.unwrap();
            assert_eq!(answer, ANSWER);
        };
        let (spliced, ()) = tokio::join!(splice(client, device, &bucket, IDLE, &traffic), peers);
        spliced.unwrap();
        assert_eq!(
            traffic.from_client.load(Ordering::Relaxed),
            REQUEST.len() as u64
        );
        assert_eq!(
            traffic.to_client.load(Ordering::Relaxed),
            ANSWER.len() as u64
        );
    }

    #[tokio::test(start_paused = true)]
    async fn splice_closes_an_idle_stream() {
        let (client, _client_peer) = duplex(PIPE);
        let (device, _device_peer) = duplex(PIPE);
        let started = Instant::now();
        let error = splice(
            client,
            device,
            &TokenBucket::new(RATE),
            IDLE,
            &Traffic::default(),
        )
        .await
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert_eq!(started.elapsed(), IDLE);
    }
}
