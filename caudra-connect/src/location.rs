use std::borrow::Cow;
use std::future::Future;
use std::time::{Duration, Instant};

use futures::future::join_all;
use reqwest::{Client, Error as HttpError};
use thiserror::Error;
use tokio::time::timeout;

use crate::api::PATH_HEALTH;

const PROBE_COUNT: usize = 3;
const PROBE_BUDGET: Duration = Duration::from_secs(3);
const NO_LOCATION: &str = "no relay location answered within the probe budget";
pub const EU_LOCATION_ID: &str = "eu";
pub const US_LOCATION_ID: &str = "us";
pub const HOSTED_LOCATIONS: &[Location] = &[
    Location {
        id: EU_LOCATION_ID,
        name: "Europe (Falkenstein, Germany)",
        relay: Cow::Borrowed("https://eu.relay.caudra.net"),
    },
    Location {
        id: US_LOCATION_ID,
        name: "United States (Ashburn, Virginia)",
        relay: Cow::Borrowed("https://us.relay.caudra.net"),
    },
];

#[derive(Clone, Debug)]
pub struct Location {
    pub id: &'static str,
    pub name: &'static str,
    pub relay: Cow<'static, str>,
}

#[derive(Debug, Error)]
#[error("{NO_LOCATION}")]
pub struct NoLocation;

/// Probe clients must disable connection pooling so each request measures a fresh connection.
pub async fn probe(relay: &str, client: &Client) -> Result<Duration, HttpError> {
    let start = Instant::now();
    client
        .get(format!("{}{PATH_HEALTH}", relay.trim_end_matches('/')))
        .send()
        .await?
        .error_for_status()?;
    Ok(start.elapsed())
}

pub async fn fastest<F, Fut, E>(locations: &[Location], probe: F) -> Result<&Location, NoLocation>
where
    F: Fn(&Location) -> Fut,
    Fut: Future<Output = Result<Duration, E>>,
{
    let scores = join_all(locations.iter().map(|location| {
        let probe = &probe;
        async move {
            let mut best = None;
            let _ = timeout(PROBE_BUDGET, async {
                for _ in 0..PROBE_COUNT {
                    if let Ok(elapsed) = probe(location).await {
                        best = Some(best.map_or(elapsed, |old: Duration| old.min(elapsed)));
                    }
                }
            })
            .await;
            best
        }
    }))
    .await;
    scores
        .into_iter()
        .enumerate()
        .filter_map(|(index, score)| score.map(|score| (index, score)))
        .min_by_key(|&(index, score)| (score, index))
        .map(|(index, _)| &locations[index])
        .ok_or(NoLocation)
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;
    use std::future;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use reqwest::Client;
    use test_case::test_case;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::sync::{Barrier, mpsc, oneshot};
    use tokio::time::timeout;

    use super::{
        EU_LOCATION_ID, HOSTED_LOCATIONS, Location, NO_LOCATION, PROBE_COUNT, US_LOCATION_ID,
        fastest, probe,
    };

    const FAST: Duration = Duration::from_millis(1);
    const SLOW: Duration = Duration::from_millis(20);
    const TEST_BUDGET: Duration = Duration::from_secs(5);
    const LOOPBACK: &str = "127.0.0.1:0";
    const REQUEST_LINE: &str = "GET /healthz HTTP/1.1\r\n";
    const RESPONSE: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n";
    const UNFINISHED_BODY: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Length: 1000\r\n\r\n";

    #[test_case((); "headers_are_enough")]
    #[tokio::test]
    async fn a_probe_does_not_wait_for_the_health_body(_: ()) {
        timeout(TEST_BUDGET, async {
            let listener = TcpListener::bind(LOOPBACK).await.unwrap();
            let location = Location {
                relay: Cow::Owned(format!("http://{}", listener.local_addr().unwrap())),
                ..HOSTED_LOCATIONS[0].clone()
            };
            let (release, released) = oneshot::channel();
            let server = tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    request.push(stream.read_u8().await.unwrap());
                }
                stream.write_all(UNFINISHED_BODY).await.unwrap();
                released.await.unwrap();
            });
            let client = Client::builder().no_proxy().build().unwrap();
            probe(&location.relay, &client).await.unwrap();
            release.send(()).unwrap();
            server.await.unwrap();
        })
        .await
        .unwrap();
    }

    #[test_case(Some(SLOW), Some(FAST), Some(US_LOCATION_ID); "fastest")]
    #[test_case(None, Some(FAST), Some(US_LOCATION_ID); "skips_failures")]
    #[test_case(Some(FAST), Some(FAST), Some(EU_LOCATION_ID); "table_order_breaks_ties")]
    #[test_case(None, None, None; "all_failed")]
    #[tokio::test]
    async fn chooses_location(eu: Option<Duration>, us: Option<Duration>, expected: Option<&str>) {
        let selected = fastest(HOSTED_LOCATIONS, |location| {
            let score = if location.id == EU_LOCATION_ID {
                eu
            } else {
                us
            };
            async move { score.ok_or(()) }
        })
        .await;
        if let Err(error) = &selected {
            assert_eq!(error.to_string(), NO_LOCATION);
        }
        assert_eq!(selected.ok().map(|location| location.id), expected);
    }

    #[test_case((); "minimum_of_three")]
    #[tokio::test]
    async fn scores_the_minimum_and_probes_all_locations(_: ()) {
        let attempts = [AtomicUsize::new(0), AtomicUsize::new(0)];
        let selected = fastest(HOSTED_LOCATIONS, |location| {
            let index = usize::from(location.id == US_LOCATION_ID);
            let attempt = attempts[index].fetch_add(1, Ordering::SeqCst);
            async move {
                Ok::<_, ()>(if index == 0 && attempt == PROBE_COUNT - 1 {
                    FAST
                } else {
                    SLOW
                })
            }
        })
        .await
        .unwrap();
        assert_eq!(selected.id, HOSTED_LOCATIONS[0].id);
        for attempts in attempts.iter() {
            assert_eq!(attempts.load(Ordering::SeqCst), PROBE_COUNT);
        }
    }

    #[test_case((); "parallel_locations")]
    #[tokio::test]
    async fn locations_probe_in_parallel(_: ()) {
        let gate = Arc::new(Barrier::new(HOSTED_LOCATIONS.len()));
        let selected = fastest(HOSTED_LOCATIONS, |location| {
            let gate = Arc::clone(&gate);
            let score = if location.id == HOSTED_LOCATIONS[0].id {
                SLOW
            } else {
                FAST
            };
            async move {
                gate.wait().await;
                Ok::<_, ()>(score)
            }
        })
        .await
        .unwrap();
        assert_eq!(selected.id, HOSTED_LOCATIONS[1].id);
    }

    #[test_case((); "budget_expires")]
    #[tokio::test(start_paused = true)]
    async fn stalled_locations_do_not_prevent_a_selection(_: ()) {
        let selected = fastest(HOSTED_LOCATIONS, |location| {
            let stalled = location.id == EU_LOCATION_ID;
            async move {
                if stalled {
                    future::pending::<()>().await;
                }
                Ok::<_, ()>(FAST)
            }
        })
        .await
        .unwrap();
        assert_eq!(selected.id, HOSTED_LOCATIONS[1].id);
    }

    #[test_case((); "success_then_stall")]
    #[tokio::test(start_paused = true)]
    async fn a_stalled_probe_keeps_the_previous_success(_: ()) {
        let attempts = AtomicUsize::new(0);
        let selected = fastest(&HOSTED_LOCATIONS[..1], |_| {
            let first = attempts.fetch_add(1, Ordering::SeqCst) == 0;
            async move {
                if !first {
                    future::pending::<()>().await;
                }
                Ok::<_, ()>(FAST)
            }
        })
        .await
        .unwrap();
        assert_eq!(selected.id, HOSTED_LOCATIONS[0].id);
    }

    #[test_case((); "fresh_connections")]
    #[tokio::test]
    async fn health_requests_use_three_fresh_connections(_: ()) {
        timeout(TEST_BUDGET, async {
            let listener = TcpListener::bind(LOOPBACK).await.unwrap();
            let location = Location {
                relay: Cow::Owned(format!("http://{}", listener.local_addr().unwrap())),
                ..HOSTED_LOCATIONS[0].clone()
            };
            let (arrived, mut requests) = mpsc::channel(PROBE_COUNT);
            let server = tokio::spawn(async move {
                let mut connections = Vec::new();
                for _ in 0..PROBE_COUNT {
                    let (mut stream, _) = listener.accept().await.unwrap();
                    let mut request = Vec::new();
                    while !request.ends_with(b"\r\n\r\n") {
                        request.push(stream.read_u8().await.unwrap());
                    }
                    assert!(request.starts_with(REQUEST_LINE.as_bytes()));
                    let (release, gate) = oneshot::channel();
                    arrived.send(release).await.unwrap();
                    gate.await.unwrap();
                    stream.write_all(RESPONSE).await.unwrap();
                    connections.push(stream);
                }
                connections
            });
            let client = Client::builder()
                .no_proxy()
                .pool_max_idle_per_host(0)
                .build()
                .unwrap();
            let select = tokio::spawn(async move {
                let locations = [location];
                fastest(&locations, |location| {
                    let location = location.clone();
                    let client = client.clone();
                    async move { probe(&location.relay, &client).await }
                })
                .await
                .unwrap()
                .id
            });
            for _ in 0..PROBE_COUNT {
                requests.recv().await.unwrap().send(()).unwrap();
            }
            assert_eq!(select.await.unwrap(), HOSTED_LOCATIONS[0].id);
            assert_eq!(server.await.unwrap().len(), PROBE_COUNT);
        })
        .await
        .unwrap();
    }
}
