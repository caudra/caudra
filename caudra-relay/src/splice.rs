//! Copies a routed client connection to and from its device stream, throttled per device.

use std::{
    io,
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, split},
    time::{Instant, sleep, sleep_until},
};

const COPY_BUFFER: usize = 16 * 1024;

/// A device's bandwidth budget, shared by all its streams. Takers go into debt and wait it off,
/// so a burst of one second's worth passes at once and the rest at `rate`.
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
        let wait = {
            let mut bucket = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            let now = Instant::now();
            let refill = now.duration_since(bucket.updated).as_secs_f64() * self.rate;
            bucket.tokens = (bucket.tokens + refill).min(self.rate) - bytes as f64;
            bucket.updated = now;
            (bucket.tokens < 0.0).then(|| Duration::from_secs_f64(-bucket.tokens / self.rate))
        };
        if let Some(wait) = wait {
            sleep(wait).await;
        }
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
    use tokio::io::duplex;

    use super::*;

    const RATE: u64 = 1_000;
    const IDLE: Duration = Duration::from_secs(30);
    const PIPE: usize = 64 * 1024;
    const REQUEST: &[u8] = b"client bytes";
    const ANSWER: &[u8] = b"device answer";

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
