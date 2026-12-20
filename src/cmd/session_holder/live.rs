use std::os::unix::net::UnixStream;
use std::time::Instant;

use caudra_acp::{AcpHost, Open, TabParams, reported_edit_counts};
use caudra_agent::session::live_media::{self, Served};
use caudra_agent::session::persist::SessionWriter;
use caudra_serve::HostSessions;
use caudra_storage::StateDir;
use caudra_storage::id::SessionId;
use caudra_storage::media::MediaHash;
use caudra_storage::sessions::SessionDatabase;
use color_eyre::Result;
use color_eyre::eyre::ensure;
use futures_lite::future;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use smol::io::AsyncWriteExt;
use smol::{Async, Timer};

use super::wire::{self, Request, Status, TIMEOUT};
use super::{Holders, Record, State};
use crate::cmd::serve;

#[derive(Serialize, Deserialize)]
pub(super) enum Query {
    Mobile(Value),
    Media { hash: MediaHash, page: bool },
}

impl Holders {
    fn query(&self, record: &Record, query: Query) -> Result<Option<Value>> {
        let (_, stream) = record.request(&self.dir, Request::Live(record.session, query))?;
        stream.set_read_timeout(Some(TIMEOUT))?;
        wire::receive(&stream)
    }

    pub(in crate::cmd) fn mobile(&self, session: SessionId, request: Value) -> Option<Value> {
        let record = Record::read(&self.dir, session).ok()??;
        if record.state != State::Running {
            return None;
        }
        self.query(&record, Query::Mobile(request)).ok()?
    }

    pub(in crate::cmd) fn media(
        &self,
        hash: &MediaHash,
        served: Served,
        shown_in: Option<SessionId>,
        host: &impl HostSessions,
    ) -> Option<Vec<SessionId>> {
        let mut records = Record::all(&self.dir).ok()?;
        records.retain(|record| record.state == State::Running);
        if records.is_empty() {
            return None;
        }
        records.sort_unstable_by_key(|record| Some(record.session) != shown_in);
        let mut publishers = Vec::new();
        let started = Instant::now();
        for record in records {
            if started.elapsed() >= TIMEOUT {
                break;
            }
            let query = Query::Media {
                hash: hash.clone(),
                page: served == Served::Page,
            };
            if let Ok(Some(Value::Bool(true))) = self.query(&record, query) {
                publishers.push(record.session);
                if host
                    .session_visibility()
                    .snapshot(&self.storage)
                    .is_ok_and(|visible| visible.contains(record.session))
                    && SessionDatabase::open_read_only(&self.storage)
                        .and_then(|database| database.saved_among([record.session]))
                        .is_ok_and(|saved| !saved.is_empty())
                {
                    break;
                }
            }
        }
        Some(publishers)
    }
}

pub(super) fn respond(
    stream: &UnixStream,
    status: Status,
    host: &AcpHost,
    storage: &StateDir,
    session: SessionId,
    query: Query,
) -> Result<()> {
    ensure!(
        status.session == Some(session),
        "Session host identity changed"
    );
    let output = stream.try_clone()?;
    wire::reply(stream, Ok(status))?;
    let joining = matches!(query, Query::Mobile(_))
        .then(|| host.open_native(Open::Running { session }, TabParams::default()));
    let storage = storage.clone();
    smol::spawn(async move {
        let send = async {
            let result = match query {
                Query::Mobile(request) => {
                    let live = serve::mobile(joining?.await.ok()?);
                    smol::unblock(move || {
                        live.dispatch(request, |head| {
                            reported_edit_counts(&storage, session, head)
                        })
                    })
                    .await
                }
                Query::Media { hash, page } => {
                    let served = if page { Served::Page } else { Served::File };
                    let granted =
                        live_media::publishers(&storage, &hash, served).contains(&session);
                    // A grant can lapse as soon as its transcript is queued, before
                    // Serve can see the corresponding row in its own connection.
                    if !granted && let Some(writer) = SessionWriter::running(&storage) {
                        writer.pass_notice().given().await;
                    }
                    Some(Value::Bool(granted))
                }
            };
            let mut output = Async::new(output).ok()?;
            output.write_all(&wire::frame(&result).ok()?).await.ok()
        };
        let _ = future::or(send, async {
            Timer::after(TIMEOUT).await;
            None
        })
        .await;
    })
    .detach();
    Ok(())
}
