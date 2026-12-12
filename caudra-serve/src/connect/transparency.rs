//! The watch on Certificate Transparency. The relay orders this device's
//! certificates, so it could order one for the device's names with a key of
//! its own. Browsers require proof that a certificate was submitted to public
//! logs, and only the device knows which keys it made, so the device lists
//! every certificate logged for its names and flags each one with a key it
//! never made.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fmt::Write;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use caudra_storage::private_file::PrivateFileError;
use reqwest::redirect::Policy;
use reqwest::{Client, Response};
use rustls::pki_types::CertificateDer;
use rustls::pki_types::pem::PemObject;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;
use tokio::task::spawn_blocking;
use tokio_util::sync::CancellationToken;
use url::Url;
use x509_parser::extensions::GeneralName;
use x509_parser::parse_x509_certificate;

use super::certificate::{keys_lost_at, known_keys, set_aside_unreadable_key_history};
use super::store::Store;
use super::tunnel::http_builder;
use super::{Backoff, Connect, ConnectFailure, RelayNetwork, Session, milliseconds, now, stopped};

/// The search a server watches, unless [`RelayNetwork`] names another.
pub(crate) const CRT_SH: &str = "https://crt.sh/";
/// crt.sh's wildcard, so one search finds `*.<host>` and every name below it
/// without naming the secret label.
const BELOW: &str = "%.";
const QUERY: &str = "q";
const OUTPUT: &str = "output";
const JSON: &str = "json";
const DEDUPLICATE: &str = "deduplicate";
const YES: &str = "Y";
const DOWNLOAD: &str = "d";
const ENTRY: &str = "id";
const SEARCH_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_LISTING_BYTES: usize = 4 * 1024 * 1024;
const MAX_CERTIFICATE_BYTES: usize = 64 * 1024;
/// The newest entries a check reads. Years of renewals stay far below it, so
/// more for one device's names is a warning in its own right.
pub(crate) const MAX_ENTRIES: usize = 500;
/// The foreign certificates the status keeps, those valid longest, and
/// the characters it keeps of each one's serial and issuer, so the kept state
/// stays well below its file limit.
const MAX_FOREIGN: usize = 100;
const MAX_FIELD_CHARS: usize = 256;
/// How long a foreign certificate stays in the status after it expired.
const EXPIRED_KEPT: Duration = Duration::from_secs(30 * 24 * 60 * 60);
/// How far before its issuance a certificate authority may date a
/// certificate's start.
const BACKDATE_SLACK: Duration = Duration::from_secs(60 * 60);
/// How long after its stated start the device's certificate may be missing
/// from the search before a check stops counting as clean.
const LISTING_GRACE: Duration = Duration::from_secs(24 * 60 * 60);
const CHECK_EVERY: Duration = Duration::from_secs(6 * 60 * 60);
const CHECK_JITTER: Duration = Duration::from_secs(60 * 60);
const RETRY_FIRST: Duration = Duration::from_secs(10 * 60);

#[derive(Debug, Error)]
enum WatchError {
    #[error("the certificate transparency search failed: {0}")]
    Request(#[from] reqwest::Error),
    #[error("the certificate transparency search answered HTTP {0}")]
    Status(u16),
    #[error("the certificate transparency search answered more than {0} bytes")]
    TooLarge(usize),
    #[error("the certificate transparency search answered a listing that does not parse")]
    Listing,
    #[error("certificate transparency entry {0} does not parse")]
    Entry(u64),
    #[error(
        "this device lost track of some of its TLS keys, so it cannot tell whether some certificates logged for its names are its own"
    )]
    KeysLost,
    #[error(
        "the certificate transparency search has not listed this device's certificate yet, most likely because it lags behind the logs, so it may also miss other certificates for the device's names"
    )]
    Unlisted,
    #[error(
        "the certificate this device keeps does not parse, so the watch cannot tell whether the certificate transparency search lists it"
    )]
    OwnCertificate,
    #[error(transparent)]
    State(#[from] ConnectFailure),
}

/// The log search the watch makes, so tests can stand in for crt.sh.
trait TransparencyLog: Send + Sync {
    /// The IDs of the entries logged for a name that `query` matches.
    fn entries(&self, query: &str) -> impl Future<Output = Result<Vec<u64>, WatchError>> + Send;

    /// The certificate or precertificate of entry `id`, in DER or PEM.
    fn certificate(&self, id: u64) -> impl Future<Output = Result<Vec<u8>, WatchError>> + Send;

    /// Where a person reads entry `id`.
    fn link(&self, id: u64) -> String;
}

/// crt.sh, reached through the proxy Caudra's own requests to it take.
struct CrtSh {
    base: Url,
    client: Client,
}

impl CrtSh {
    /// Loads the system's certificate authorities, so call it off the runtime.
    fn new(base: Url) -> Result<Self, ConnectFailure> {
        let client = http_builder(&base, &RelayNetwork::default())?
            .timeout(SEARCH_TIMEOUT)
            .redirect(Policy::none())
            .build()?;
        Ok(Self { base, client })
    }
}

#[derive(Deserialize)]
struct Listed {
    id: u64,
}

impl TransparencyLog for CrtSh {
    async fn entries(&self, query: &str) -> Result<Vec<u64>, WatchError> {
        let url = listing_url(&self.base, query);
        let body = bounded(self.client.get(url).send().await?, MAX_LISTING_BYTES).await?;
        let listed: Vec<Listed> = serde_json::from_slice(&body).map_err(|_| WatchError::Listing)?;
        Ok(listed.into_iter().map(|entry| entry.id).collect())
    }

    async fn certificate(&self, id: u64) -> Result<Vec<u8>, WatchError> {
        let url = with_query(&self.base, &[(DOWNLOAD, &id.to_string())]);
        bounded(self.client.get(url).send().await?, MAX_CERTIFICATE_BYTES).await
    }

    fn link(&self, id: u64) -> String {
        with_query(&self.base, &[(ENTRY, &id.to_string())]).into()
    }
}

/// The searches for `*.<host>` with every name below it, and for `<host>`.
fn queries(host: &str) -> [String; 2] {
    [format!("{BELOW}{host}"), host.to_owned()]
}

fn listing_url(base: &Url, query: &str) -> Url {
    with_query(base, &[(QUERY, query), (OUTPUT, JSON), (DEDUPLICATE, YES)])
}

fn with_query(base: &Url, pairs: &[(&str, &str)]) -> Url {
    let mut url = base.clone();
    url.query_pairs_mut().extend_pairs(pairs);
    url
}

/// The body of a successful answer, refused once it passes `limit` bytes.
async fn bounded(mut response: Response, limit: usize) -> Result<Vec<u8>, WatchError> {
    if !response.status().is_success() {
        return Err(WatchError::Status(response.status().as_u16()));
    }
    let mut body = BoundedBody::new(limit, response.content_length())?;
    while let Some(chunk) = response.chunk().await? {
        body.extend(&chunk)?;
    }
    Ok(body.bytes)
}

/// A body that refuses to grow past its limit, whatever length it announced.
struct BoundedBody {
    limit: usize,
    bytes: Vec<u8>,
}

impl BoundedBody {
    fn new(limit: usize, announced: Option<u64>) -> Result<Self, WatchError> {
        if announced.is_some_and(|length| length > limit as u64) {
            return Err(WatchError::TooLarge(limit));
        }
        Ok(Self {
            limit,
            bytes: Vec::new(),
        })
    }

    fn extend(&mut self, chunk: &[u8]) -> Result<(), WatchError> {
        if self.bytes.len() + chunk.len() > self.limit {
            return Err(WatchError::TooLarge(self.limit));
        }
        self.bytes.extend_from_slice(chunk);
        Ok(())
    }
}

/// What `GET /api/connect` says of the watch.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct TransparencyStatus {
    /// UTC milliseconds of the last check that read every entry logged for
    /// the device's names.
    pub checked_at: Option<u64>,
    /// Why the last check failed, which leaves the state unknown until one
    /// succeeds.
    pub error: Option<String>,
    /// How many entries the log lists for the device's names, when that is
    /// more than [`MAX_ENTRIES`]. Only the newest are read then.
    #[serde(default)]
    pub overflow: Option<usize>,
    pub foreign: Vec<ForeignCertificate>,
    /// How many more foreign certificates the watch found, each expiring no
    /// later than any in `foreign`, while one of them may still be in force.
    #[serde(default)]
    pub omitted: usize,
}

/// A logged certificate for the device's names with a key it never made.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ForeignCertificate {
    /// Lowercase hex.
    pub serial: String,
    pub issuer: String,
    /// UTC milliseconds, as below.
    pub not_before: u64,
    pub not_after: u64,
    /// Where the log shows it.
    pub link: String,
}

impl ForeignCertificate {
    fn current(&self, now: u64) -> bool {
        current(self.not_after, now)
    }
}

/// Whether a certificate valid until `not_after`, in UTC milliseconds,
/// expired less than [`EXPIRED_KEPT`] before `now`, in unix seconds.
fn current(not_after: u64, now: u64) -> bool {
    not_after.saturating_add(milliseconds(EXPIRED_KEPT.as_secs())) > milliseconds(now)
}

/// Certificates a capped list dropped: how many, and the latest expiry
/// among them, in UTC milliseconds.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Dropped {
    count: usize,
    not_after: u64,
}

/// Counts a certificate valid until `not_after` among `dropped`.
fn count_dropped(dropped: &mut Option<Dropped>, not_after: u64) {
    let dropped = dropped.get_or_insert(Dropped {
        count: 0,
        not_after,
    });
    dropped.count += 1;
    dropped.not_after = dropped.not_after.max(not_after);
}

/// `dropped`, unless every one expired more than [`EXPIRED_KEPT`] before
/// `now`.
fn prune_dropped(dropped: &mut Option<Dropped>, now: u64) {
    *dropped = dropped
        .take()
        .filter(|dropped| current(dropped.not_after, now));
}

/// What the watch keeps across restarts, for one device host.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(crate) struct Watched {
    host: String,
    /// The entries among the newest [`MAX_ENTRIES`] that a check read.
    checked: BTreeSet<u64>,
    foreign: Vec<ForeignCertificate>,
    /// The foreign certificates dropped past [`MAX_FOREIGN`].
    omitted: Option<Dropped>,
    /// Each entry held back as maybe the device's own, with its expiry in
    /// UTC milliseconds. It stays until it expired or a check finds its key.
    held: BTreeMap<u64, u64>,
    /// The entries dropped from `held` past [`MAX_ENTRIES`], which keep the
    /// state unknown until they expired.
    held_dropped: Option<Dropped>,
    /// The entries read that carry one of the device's keys. A state kept
    /// before the watch recorded them has none, so its entries are read
    /// again.
    #[serde(default)]
    own: Option<BTreeMap<u64, Issued>>,
    checked_at: Option<u64>,
    error: Option<String>,
    overflow: Option<usize>,
}

impl Watched {
    fn new(host: &str) -> Self {
        Self {
            host: host.to_owned(),
            ..Self::default()
        }
    }

    /// Keeps `foreign`, the one valid longest first, and counts each dropped
    /// past [`MAX_FOREIGN`]. Every one dropped expires no later than every
    /// one kept, so the warning lasts as long as any of them is in force.
    fn keep_foreign(&mut self, foreign: ForeignCertificate) {
        self.foreign.push(foreign);
        self.foreign.sort_by_key(|kept| Reverse(kept.not_after));
        for dropped in self.foreign.drain(MAX_FOREIGN.min(self.foreign.len())..) {
            count_dropped(&mut self.omitted, dropped.not_after);
        }
    }

    /// Holds back entry `id`, keeping the [`MAX_ENTRIES`] valid longest and
    /// counting the one dropped. Answers whether the held entries changed.
    fn hold(&mut self, id: u64, not_after: u64) -> bool {
        if self.held.insert(id, not_after) == Some(not_after) {
            return false;
        }
        if self.held.len() > MAX_ENTRIES
            && let Some((&earliest, &expires)) =
                self.held.iter().min_by_key(|(_, not_after)| **not_after)
        {
            self.held.remove(&earliest);
            count_dropped(&mut self.held_dropped, expires);
        }
        true
    }

    /// Whether `current`, the device's certificate, is in force at `now`
    /// and stated its start more than [`LISTING_GRACE`] before, yet no entry
    /// read is it or its precertificate.
    fn misses(&self, current: &Logged, now: u64) -> bool {
        let now = milliseconds(now);
        current.not_after > now
            && current
                .not_before
                .saturating_add(milliseconds(LISTING_GRACE.as_secs()))
                <= now
            && !self
                .own
                .iter()
                .flat_map(BTreeMap::values)
                .any(|issued| issued.key == current.key && issued.serial == current.serial)
    }

    /// Whether an entry held back, kept or dropped, may still be in force.
    fn holding(&self) -> bool {
        !self.held.is_empty() || self.held_dropped.is_some()
    }

    /// Drops what expired more than [`EXPIRED_KEPT`] before `now`.
    fn prune(&mut self, now: u64) {
        self.foreign.retain(|foreign| foreign.current(now));
        self.held.retain(|_, not_after| current(*not_after, now));
        prune_dropped(&mut self.omitted, now);
        prune_dropped(&mut self.held_dropped, now);
    }

    /// What the status shows. Held entries leave the state unknown even when
    /// the check that held them never finished.
    fn status(&self) -> TransparencyStatus {
        TransparencyStatus {
            checked_at: self.checked_at,
            error: self
                .error
                .clone()
                .or_else(|| self.holding().then(|| WatchError::KeysLost.to_string())),
            overflow: self.overflow,
            foreign: self.foreign.clone(),
            omitted: self.omitted.as_ref().map_or(0, |omitted| omitted.count),
        }
    }
}

/// What the watch kept for `host`, for the status a server starts with.
pub(crate) fn kept_status(store: &Store, host: &str) -> TransparencyStatus {
    kept(store, host).map_or_else(|error| unknown(&error), |kept| kept.status())
}

/// What the watch kept for `host`. A file that does not parse or outgrew its
/// limit is started over, since the next check finds every entry again.
fn kept(store: &Store, host: &str) -> Result<Watched, ConnectFailure> {
    match store.transparency() {
        Ok(kept) => Ok(kept
            .filter(|kept| kept.host == host)
            .unwrap_or_else(|| Watched::new(host))),
        Err(
            error @ (ConnectFailure::Corrupt(_)
            | ConnectFailure::Storage(PrivateFileError::TooLarge)),
        ) => {
            tracing::warn!(%error, "the certificate transparency state does not load, so the next check reads every entry again");
            Ok(Watched::new(host))
        }
        Err(error) => Err(error),
    }
}

fn unknown(error: &ConnectFailure) -> TransparencyStatus {
    TransparencyStatus {
        error: Some(error.to_string()),
        ..TransparencyStatus::default()
    }
}

/// The SHA-256 of a DER SubjectPublicKeyInfo, in lowercase hex.
pub(crate) fn spki_hash(spki: &[u8]) -> String {
    hex(&Sha256::digest(spki))
}

fn clipped(text: String) -> String {
    match text.char_indices().nth(MAX_FIELD_CHARS) {
        Some((end, _)) => text[..end].to_owned(),
        None => text,
    }
}

fn hex(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(text, "{byte:02x}");
    }
    text
}

/// What a check shows, and whether to check again sooner than usual.
struct Checked {
    status: TransparencyStatus,
    /// Whether a check soon may succeed where this one failed. A search that
    /// lags behind the logs takes days to catch up, so missing the device's
    /// certificate is no reason to ask again early.
    retry: bool,
}

/// Checks the log for the names of the device at `host`, keeping what it
/// reads in `connect`'s store.
struct Watch<'a, L> {
    log: &'a L,
    connect: &'a Connect,
    host: &'a str,
}

impl<L: TransparencyLog> Watch<'_, L> {
    /// Reads every entry logged for `*.<host>`, the names below it, and
    /// `<host>` that no earlier check read, and answers what the status
    /// shows. What a failed check read is kept, so the next one goes on from
    /// there.
    async fn check(&self, now: u64) -> Checked {
        let host = self.host.to_owned();
        let mut watched = match self.files(move |store| kept(&store, &host)).await {
            Ok(watched) => watched,
            Err(error) => {
                return Checked {
                    status: unknown(&error),
                    retry: true,
                };
            }
        };
        let scanned = self.scan(&mut watched, now).await;
        let lagging = matches!(scanned, Err(WatchError::Unlisted));
        watched.error = scanned.err().map(|error| error.to_string());
        if watched.error.is_none() && watched.overflow.is_none() {
            watched.checked_at = Some(milliseconds(now));
        }
        let retry = match self.save(&watched).await {
            Ok(()) => watched.error.is_some() && !lagging,
            Err(error) => {
                watched.error = Some(error.to_string());
                true
            }
        };
        Checked {
            status: watched.status(),
            retry,
        }
    }

    /// Reads the newest [`MAX_ENTRIES`] entries not read before, newest
    /// first. An entry that does not parse stays unread and fails the check,
    /// and the entries after it are still read. A search or download that
    /// fails ends the check. A current certificate with an unknown key whose
    /// stated start is at or before the key history last lost keys may be
    /// the device's own: it is held, unread, until it expired or a check
    /// finds its key, even when the log stops listing it, and while any is
    /// held the check fails. It fails too when the entries read miss the
    /// device's certificate a day after its start, since a search that lags
    /// that far may miss foreign ones as well. Each new warning is kept
    /// before it is logged, so the status never loses or repeats it, though
    /// a stop during the save can drop the log line.
    async fn scan(&self, watched: &mut Watched, now: u64) -> Result<(), WatchError> {
        let mut listed = BTreeSet::new();
        for query in queries(self.host) {
            listed.extend(self.log.entries(&query).await?);
        }
        let overflow = (listed.len() > MAX_ENTRIES).then_some(listed.len());
        let newest: BTreeSet<u64> = listed.into_iter().rev().take(MAX_ENTRIES).collect();
        if watched.own.is_none() {
            watched.checked.clear();
        }
        watched.checked.retain(|id| newest.contains(id));
        watched
            .own
            .get_or_insert_default()
            .retain(|id, _| newest.contains(id));
        watched.prune(now);
        let flooded = overflow.filter(|_| watched.overflow.is_none());
        watched.overflow = overflow;
        if let Some(entries) = flooded {
            let saved = self.save(watched).await;
            tracing::warn!(
                entries,
                read = MAX_ENTRIES,
                "someone may be flooding the certificate transparency log for this device's names, so each check reads only the newest entries"
            );
            saved?;
        }
        let (keys, lost_at, current) = self
            .files(move |store| {
                set_aside_unreadable_key_history(&store, now)?;
                let keys = known_keys(&store)?;
                let current = store
                    .certificate()?
                    .map(|kept| Logged::parse(kept.chain_pem.as_bytes()));
                Ok((keys, keys_lost_at(&store, now)?, current))
            })
            .await?;
        let keys: HashSet<String> = keys.into_iter().collect();
        let issued_before_loss =
            lost_at.map(|lost_at| milliseconds(lost_at.saturating_add(BACKDATE_SLACK.as_secs())));
        let mut unreadable = None;
        for &id in newest.iter().rev() {
            if watched.checked.contains(&id) {
                continue;
            }
            let body = self.log.certificate(id).await?;
            let Some(logged) = Logged::parse(&body) else {
                unreadable.get_or_insert(WatchError::Entry(id));
                continue;
            };
            let known = keys.contains(&logged.key);
            if known {
                watched
                    .own
                    .get_or_insert_default()
                    .insert(id, logged.issued());
            }
            let own = known || !logged.names_below(self.host);
            let foreign = logged.foreign(self.log.link(id));
            if !own
                && foreign.current(now)
                && issued_before_loss.is_some_and(|before| foreign.not_before <= before)
            {
                if watched.hold(id, foreign.not_after) {
                    self.save(watched).await?;
                }
                continue;
            }
            watched.held.remove(&id);
            watched.checked.insert(id);
            if own
                || !foreign.current(now)
                || watched
                    .foreign
                    .iter()
                    .any(|kept| kept.serial == foreign.serial && kept.issuer == foreign.issuer)
            {
                continue;
            }
            watched.keep_foreign(foreign.clone());
            let saved = self.save(watched).await;
            tracing::warn!(
                serial = %foreign.serial,
                issuer = %foreign.issuer,
                not_before = foreign.not_before,
                not_after = foreign.not_after,
                link = %foreign.link,
                "a certificate logged for this device's names has a key this device never made"
            );
            saved?;
        }
        let held = watched.holding().then_some(WatchError::KeysLost);
        let unlisted = match current {
            None => None,
            Some(None) => Some(WatchError::OwnCertificate),
            Some(Some(current)) => watched
                .misses(&current, now)
                .then_some(WatchError::Unlisted),
        };
        unreadable.or(held).or(unlisted).map_or(Ok(()), Err)
    }

    async fn save(&self, watched: &Watched) -> Result<(), ConnectFailure> {
        let watched = watched.clone();
        self.files(move |store| store.save_transparency(&watched))
            .await
    }

    /// Runs `work` off the runtime, one connect change at a time.
    async fn files<T: Send + 'static>(
        &self,
        work: impl FnOnce(Store) -> Result<T, ConnectFailure> + Send + 'static,
    ) -> Result<T, ConnectFailure> {
        let control = Arc::clone(&self.connect.control).lock_owned().await;
        let (_control, value) = self.connect.store_work(control, work).await?;
        Ok(value)
    }
}

/// A certificate as the log tells it apart: its key and serial, which a
/// precertificate shares with the certificate issued from it.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Issued {
    key: String,
    serial: String,
}

/// What the watch reads of a logged certificate.
struct Logged {
    key: String,
    names: Vec<String>,
    serial: String,
    issuer: String,
    not_before: u64,
    not_after: u64,
}

impl Logged {
    /// Reads a certificate in DER, or the first of a PEM chain, as the TLS
    /// acceptor does.
    fn parse(body: &[u8]) -> Option<Self> {
        match CertificateDer::pem_slice_iter(body).next() {
            Some(pem) => Self::from_der(&pem.ok()?),
            None => Self::from_der(body),
        }
    }

    fn from_der(der: &[u8]) -> Option<Self> {
        let (_, certificate) = parse_x509_certificate(der).ok()?;
        let mut names: Vec<String> = certificate
            .subject_alternative_name()
            .ok()?
            .map(|extension| {
                extension
                    .value
                    .general_names
                    .iter()
                    .filter_map(|name| match name {
                        GeneralName::DNSName(name) => Some((*name).to_owned()),
                        _ => None,
                    })
                    .collect()
            })
            .unwrap_or_default();
        names.extend(
            certificate
                .subject()
                .iter_common_name()
                .filter_map(|name| name.as_str().ok())
                .map(str::to_owned),
        );
        let time = |seconds: i64| milliseconds(u64::try_from(seconds).unwrap_or_default());
        Some(Self {
            key: spki_hash(certificate.public_key().raw),
            names,
            serial: clipped(hex(certificate.raw_serial())),
            issuer: clipped(certificate.issuer().to_string()),
            not_before: time(certificate.validity().not_before.timestamp()),
            not_after: time(certificate.validity().not_after.timestamp()),
        })
    }

    /// Whether a name is `host` or below it. A search answer naming neither
    /// is about another device.
    fn names_below(&self, host: &str) -> bool {
        self.names.iter().any(|name| {
            let name = name.to_ascii_lowercase();
            name.strip_suffix(host)
                .is_some_and(|prefix| prefix.is_empty() || prefix.ends_with('.'))
        })
    }

    fn issued(&self) -> Issued {
        Issued {
            key: self.key.clone(),
            serial: self.serial.clone(),
        }
    }

    fn foreign(self, link: String) -> ForeignCertificate {
        ForeignCertificate {
            serial: self.serial,
            issuer: self.issuer,
            not_before: self.not_before,
            not_after: self.not_after,
            link,
        }
    }
}

/// Checks the log once the session starts, then about every
/// [`CHECK_EVERY`], and sooner after a check that failed. It never ends the
/// session: a log out of reach leaves the state unknown.
pub(super) async fn run(
    connect: &Connect,
    session: &Session,
    stop: &CancellationToken,
) -> Result<(), ConnectFailure> {
    let Some(search) = connect.network.transparency.clone() else {
        return Ok(());
    };
    let mut log = None;
    let mut retry = Backoff::new(RETRY_FIRST, CHECK_EVERY);
    loop {
        if log.is_none() {
            let base = search.clone();
            log = match spawn_blocking(move || CrtSh::new(base)).await {
                Ok(built) => built,
                Err(error) => Err(error.into()),
            }
            .inspect_err(|error| fail(connect, error))
            .ok();
        }
        let wait = if let Some(log) = &log {
            let watch = Watch {
                log,
                connect,
                host: &session.device.host,
            };
            let checked = tokio::select! {
                () = stop.cancelled() => return Ok(()),
                checked = watch.check(now()) => checked,
            };
            let wait = if checked.retry {
                retry.next()
            } else {
                retry.reset();
                jittered(CHECK_EVERY)
            };
            connect.status.send_if_modified(|status| {
                let changed = status.transparency != checked.status;
                status.transparency = checked.status;
                changed
            });
            wait
        } else {
            retry.next()
        };
        if stopped(wait, stop).await {
            return Ok(());
        }
    }
}

fn fail(connect: &Connect, error: &ConnectFailure) {
    tracing::warn!(%error, "could not set up the certificate transparency search");
    connect
        .status
        .send_modify(|status| status.transparency.error = Some(error.to_string()));
}

/// `every`, give or take [`CHECK_JITTER`], so devices do not ask at once.
fn jittered(every: Duration) -> Duration {
    let spread = u64::try_from(CHECK_JITTER.as_millis()).unwrap_or(u64::MAX);
    let offset = getrandom::u64().map_or(spread, |random| random % spread.saturating_mul(2));
    every.saturating_sub(CHECK_JITTER) + Duration::from_millis(offset)
}

/// Checks a log that lists only `logged`, each in DER or PEM, for the names
/// of the device at `host`, so tests elsewhere in connect can read what the
/// watch makes of the state they leave.
#[cfg(test)]
pub(super) async fn check_log(
    connect: &Connect,
    host: &str,
    logged: Vec<Vec<u8>>,
    now: u64,
) -> TransparencyStatus {
    struct Listed(Vec<Vec<u8>>);

    impl TransparencyLog for Listed {
        async fn entries(&self, query: &str) -> Result<Vec<u64>, WatchError> {
            let ids = 0..u64::try_from(self.0.len()).unwrap_or_default();
            Ok(ids.filter(|_| query.starts_with(BELOW)).collect())
        }

        async fn certificate(&self, id: u64) -> Result<Vec<u8>, WatchError> {
            Ok(self.0[usize::try_from(id).unwrap_or_default()].clone())
        }

        fn link(&self, id: u64) -> String {
            id.to_string()
        }
    }

    Watch {
        log: &Listed(logged),
        connect,
        host,
    }
    .check(now)
    .await
    .status
}

/// What the status says while the watch holds back a certificate that may
/// be the device's own.
#[cfg(test)]
pub(super) fn keys_lost() -> String {
    WatchError::KeysLost.to_string()
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::fs;
    use std::future::pending;
    use std::path::PathBuf;
    use std::sync::Mutex;

    use base64::Engine;
    use base64::engine::general_purpose::STANDARD;
    use caudra_config::ConnectConfig;
    use caudra_config::connect::RelayChoice;
    use caudra_connect::api::DEFAULT_DEVICE_ZONE;
    use rcgen::{
        BasicConstraints, CertificateParams, CustomExtension, IsCa, Issuer, KeyPair, PublicKeyData,
        SerialNumber, date_time_ymd,
    };
    use tempfile::TempDir;
    use test_case::test_case;
    use tokio::sync::Notify;
    use url::Url;

    use super::{
        BoundedBody, CRT_SH, Checked, DOWNLOAD, ENTRY, EXPIRED_KEPT, ForeignCertificate,
        MAX_ENTRIES, MAX_FIELD_CHARS, MAX_FOREIGN, TransparencyLog, TransparencyStatus, Watch,
        WatchError, Watched, clipped, keys_lost, listing_url, queries, spki_hash, with_query,
    };
    use crate::connect::certificate::{MAX_KEYS, record_keys};
    use crate::connect::store::{
        CONNECT_DIRECTORY, KEYS_FILE, KEYS_LOST_FILE, PendingOrder, Store, StoredCertificate,
        StoredDevice, private_state,
    };
    use crate::connect::{Connect, RelayNetwork, milliseconds};

    const HOST: &str = "quiet-otter-7f3k.d.caudra.net";
    const WILDCARD: &str = "*.quiet-otter-7f3k.d.caudra.net";
    const ADDRESS: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaa.quiet-otter-7f3k.d.caudra.net";
    const OTHER_HOST: &str = "*.loud-heron-2q9z.d.caudra.net";
    const DEVICE_NAME: &str = "quiet-otter-7f3k";
    const RELAY: &str = "https://relay.caudra.net/";
    const LINK: &str = "https://crt.sh/?id=";
    const WILDCARD_LISTING: &str =
        "https://crt.sh/?q=%25.quiet-otter-7f3k.d.caudra.net&output=json&deduplicate=Y";
    const HOST_LISTING: &str =
        "https://crt.sh/?q=quiet-otter-7f3k.d.caudra.net&output=json&deduplicate=Y";
    const DOWNLOAD_URL: &str = "https://crt.sh/?d=2";
    const ENTRY_URL: &str = "https://crt.sh/?id=2";
    const TRANSPARENCY_FILE: &str = "transparency.json";
    /// 2027-01-01 and 2027-04-01 in UTC milliseconds, the validity
    /// [`Authority`] gives.
    const NOT_BEFORE: u64 = 1_798_761_600_000;
    const NOT_AFTER: u64 = 1_806_537_600_000;
    const NOW: u64 = 1_800_000_000;
    const LATER: u64 = NOW + 60;
    /// 31 days after [`NOT_AFTER`], in unix seconds.
    const LONG_EXPIRED: u64 = 1_806_537_600 + 31 * 24 * 60 * 60;
    const OWN_ID: u64 = 1;
    const FOREIGN_ID: u64 = 2;
    const OLD_ID: u64 = 3;
    const PRECERTIFICATE_ID: u64 = 4;
    const UNREADABLE_ID: u64 = 5;
    const HELD_ID: u64 = 6;
    const OWN_FIELD: &str = "own";
    const OWN_SERIAL: u64 = 10;
    const FOREIGN_SERIAL: u64 = 20;
    const OLD_SERIAL: u64 = 30;
    const BAD_GATEWAY: u16 = 502;
    const BROKEN: &[u8] = b"not json";
    const BROKEN_PEM: &[u8] =
        b"-----BEGIN CERTIFICATE-----\nnot base64\n-----END CERTIFICATE-----\n";
    const KEYS_SET_ASIDE: &str = "keys.corrupt";
    /// The expiry [`Authority`] gives, and one before [`NOW`].
    const VALID_UNTIL: (i32, u8, u8) = (2027, 4, 1);
    const EXPIRED_BEFORE_NOW: (i32, u8, u8) = (2027, 1, 2);
    /// An hour after [`NOT_BEFORE`], in unix seconds.
    const WITHIN_GRACE: u64 = 1_798_761_600 + 60 * 60;
    /// The certificate transparency poison extension, which marks a
    /// precertificate, and its content, an ASN.1 NULL.
    const POISON: &[u64] = &[1, 3, 6, 1, 4, 1, 11129, 2, 4, 3];
    const NULL: &[u8] = &[0x05, 0x00];
    /// An hour and a second before [`NOT_BEFORE`], in unix seconds.
    const LOST_BEFORE_ISSUANCE: u64 = 1_798_761_600 - 60 * 60 - 1;
    const WIDE_CHARACTER: char = '\u{e9}';
    /// Of the foreign certificates `the_kept_foreign_certificates_stay_bounded`
    /// finds, how many are dropped, and the seconds after [`NOW`] that the
    /// one valid longest of them expires.
    const OMITTED: usize = 2;
    /// An entry id below every one the log lists.
    const DROPPED_HOLD_ID: u64 = 0;
    const DROPPED_LAST: u64 = 2;
    const OVERSIZED: usize = 2 * 1024 * 1024;
    const BODY_LIMIT: usize = 8;
    const CSR: &str = "csr";

    /// A CA that signs any key for any name.
    struct Authority {
        issuer: Issuer<'static, KeyPair>,
    }

    impl Authority {
        fn new() -> Self {
            let mut params = CertificateParams::new(Vec::new()).unwrap();
            params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
            Self {
                issuer: Issuer::new(params, KeyPair::generate().unwrap()),
            }
        }

        fn issue(&self, key: &KeyPair, name: &str, serial: u64) -> Vec<u8> {
            self.sign(key, name, serial, Vec::new(), VALID_UNTIL)
        }

        fn precertificate(&self, key: &KeyPair, name: &str, serial: u64) -> Vec<u8> {
            let mut poison = CustomExtension::from_oid_content(POISON, NULL.to_vec());
            poison.set_criticality(true);
            self.sign(key, name, serial, vec![poison], VALID_UNTIL)
        }

        fn sign(
            &self,
            key: &KeyPair,
            name: &str,
            serial: u64,
            extensions: Vec<CustomExtension>,
            (year, month, day): (i32, u8, u8),
        ) -> Vec<u8> {
            let mut params = CertificateParams::new(vec![name.to_owned()]).unwrap();
            params.serial_number = Some(SerialNumber::from(serial));
            params.custom_extensions = extensions;
            params.not_before = date_time_ymd(2027, 1, 1);
            params.not_after = date_time_ymd(year, month, day);
            params.signed_by(key, &self.issuer).unwrap().der().to_vec()
        }
    }

    /// A log that answers from what a test put in it, records each search
    /// and fetch, and can leave one fetch hanging.
    #[derive(Default)]
    struct FakeLog {
        listed: HashMap<String, Vec<u64>>,
        certificates: HashMap<u64, Vec<u8>>,
        listing_fails: bool,
        stalls: Option<u64>,
        reached: Notify,
        searched: Mutex<Vec<String>>,
        fetched: Mutex<Vec<u64>>,
    }

    impl FakeLog {
        /// Lists entry `id` under the search for `*.<host>` and the names
        /// below it, or for `<host>` itself.
        fn with(mut self, id: u64, bare: bool, der: Option<Vec<u8>>) -> Self {
            let [below, host] = queries(HOST);
            let query = if bare { host } else { below };
            self.listed.entry(query).or_default().push(id);
            if let Some(der) = der {
                self.certificates.insert(id, der);
            }
            self
        }

        fn fetched(&self) -> Vec<u64> {
            self.fetched.lock().unwrap().clone()
        }
    }

    impl TransparencyLog for FakeLog {
        async fn entries(&self, query: &str) -> Result<Vec<u64>, WatchError> {
            self.searched.lock().unwrap().push(query.to_owned());
            if self.listing_fails {
                return Err(WatchError::Status(BAD_GATEWAY));
            }
            Ok(self.listed.get(query).cloned().unwrap_or_default())
        }

        async fn certificate(&self, id: u64) -> Result<Vec<u8>, WatchError> {
            self.fetched.lock().unwrap().push(id);
            if self.stalls == Some(id) {
                self.reached.notify_one();
                return pending().await;
            }
            self.certificates
                .get(&id)
                .cloned()
                .ok_or(WatchError::Status(BAD_GATEWAY))
        }

        fn link(&self, id: u64) -> String {
            format!("{LINK}{id}")
        }
    }

    /// A device whose kept certificate holds `own` and expired before
    /// [`NOW`], until [`Fixture::keep_chain`] keeps another.
    struct Fixture {
        state: TempDir,
        connect: Connect,
        authority: Authority,
        own: KeyPair,
    }

    impl Fixture {
        fn new() -> Self {
            let state = private_state();
            let connect = Connect::new(
                ConnectConfig::default(),
                RelayNetwork::default(),
                state.path(),
                None,
            );
            let fixture = Self {
                state,
                connect,
                authority: Authority::new(),
                own: KeyPair::generate().unwrap(),
            };
            let expired = fixture.authority.sign(
                &fixture.own,
                WILDCARD,
                OWN_SERIAL,
                Vec::new(),
                EXPIRED_BEFORE_NOW,
            );
            fixture.keep_chain(pem_text(&expired));
            fixture
        }

        fn store(&self) -> &Store {
            &self.connect.store
        }

        fn path(&self, name: &str) -> PathBuf {
            self.state.path().join(CONNECT_DIRECTORY).join(name)
        }

        fn own_certificate(&self) -> Vec<u8> {
            self.authority.issue(&self.own, WILDCARD, OWN_SERIAL)
        }

        /// Keeps [`Fixture::own_certificate`] as the device's certificate.
        fn keep_own_certificate(&self) {
            self.keep_chain(pem_text(&self.own_certificate()));
        }

        /// Keeps `chain_pem` as the device's certificate for `own`.
        fn keep_chain(&self, chain_pem: String) {
            self.store()
                .save_certificate(Some(&StoredCertificate {
                    key_pem: self.own.serialize_pem(),
                    chain_pem,
                    cert_id: None,
                    not_before: NOT_BEFORE / 1000,
                    not_after: NOT_AFTER / 1000,
                    renewal: None,
                }))
                .unwrap();
        }

        fn foreign_certificate(&self, name: &str) -> Vec<u8> {
            self.authority
                .issue(&KeyPair::generate().unwrap(), name, FOREIGN_SERIAL)
        }

        async fn check(&self, log: &FakeLog, now: u64) -> TransparencyStatus {
            self.checked(log, now).await.status
        }

        async fn checked(&self, log: &FakeLog, now: u64) -> Checked {
            Watch {
                log,
                connect: &self.connect,
                host: HOST,
            }
            .check(now)
            .await
        }

        /// The status a server starting over this state shows.
        fn restarted(&self) -> TransparencyStatus {
            let device = StoredDevice {
                id: DEVICE_NAME.to_owned(),
                name: DEVICE_NAME.to_owned(),
                host: HOST.to_owned(),
                relay: RELAY.parse().unwrap(),
                location: None,
                label_hash: None,
            };
            self.store().save_device(&device).unwrap();
            let config = ConnectConfig {
                enabled: false,
                relay: RelayChoice::Own(RELAY.parse().unwrap()),
                device_zone: DEFAULT_DEVICE_ZONE.to_owned(),
                http3: true,
                direct: false,
            };
            Connect::new(config, RelayNetwork::default(), self.state.path(), None)
                .status()
                .transparency
        }
    }

    fn hash(key: &KeyPair) -> String {
        spki_hash(&key.subject_public_key_info())
    }

    fn pem(der: &[u8]) -> Vec<u8> {
        pem_text(der).into_bytes()
    }

    fn pem_text(der: &[u8]) -> String {
        format!(
            "-----BEGIN CERTIFICATE-----\n{}\n-----END CERTIFICATE-----\n",
            STANDARD.encode(der)
        )
    }

    #[test_case(true, WILDCARD, false, false ; "own_key")]
    #[test_case(false, WILDCARD, false, true ; "foreign_wildcard")]
    #[test_case(false, ADDRESS, false, true ; "foreign_secret_address")]
    #[test_case(false, HOST, true, true ; "foreign_bare_host")]
    #[test_case(false, OTHER_HOST, false, false ; "another_device")]
    #[tokio::test]
    async fn only_a_key_the_device_never_made_raises_an_alert(
        own: bool,
        name: &str,
        bare: bool,
        alert: bool,
    ) {
        let fixture = Fixture::new();
        let certificate = if own {
            fixture.own_certificate()
        } else {
            fixture.foreign_certificate(name)
        };
        let log = FakeLog::default().with(FOREIGN_ID, bare, Some(certificate));

        let status = fixture.check(&log, NOW).await;

        assert_eq!(status.error, None);
        assert_eq!(status.checked_at, Some(milliseconds(NOW)));
        assert_eq!(status.foreign.len(), usize::from(alert));
        assert_eq!(*log.searched.lock().unwrap(), queries(HOST));
        if let Some(foreign) = status.foreign.first() {
            assert_eq!(foreign.link, format!("{LINK}{FOREIGN_ID}"));
            assert!(foreign.serial.ends_with(&format!("{FOREIGN_SERIAL:02x}")));
            assert!(!foreign.issuer.is_empty());
            assert_eq!(
                (foreign.not_before, foreign.not_after),
                (NOT_BEFORE, NOT_AFTER)
            );
        }
    }

    /// The searches and links name only the device's host, never its label.
    #[test]
    fn crt_sh_urls_name_only_the_host() {
        let base = Url::parse(CRT_SH).unwrap();
        let listings: Vec<String> = queries(HOST)
            .iter()
            .map(|query| listing_url(&base, query).into())
            .collect();

        assert_eq!(listings, [WILDCARD_LISTING, HOST_LISTING]);
        assert_eq!(
            with_query(&base, &[(DOWNLOAD, &FOREIGN_ID.to_string())]).as_str(),
            DOWNLOAD_URL
        );
        assert_eq!(
            with_query(&base, &[(ENTRY, &FOREIGN_ID.to_string())]).as_str(),
            ENTRY_URL
        );
    }

    #[test_case(Some(BODY_LIMIT as u64 + 1), &[], false ; "announced_too_long")]
    #[test_case(None, &[BODY_LIMIT, 1], false ; "streamed_too_long")]
    #[test_case(Some(1), &[BODY_LIMIT, 1], false ; "streamed_past_what_it_announced")]
    #[test_case(Some(BODY_LIMIT as u64), &[BODY_LIMIT], true ; "exactly_the_limit")]
    fn a_body_never_grows_past_its_limit(announced: Option<u64>, chunks: &[usize], fits: bool) {
        let read = BoundedBody::new(BODY_LIMIT, announced).and_then(|mut body| {
            for &chunk in chunks {
                body.extend(&vec![0; chunk])?;
            }
            Ok(body.bytes)
        });

        match read {
            Ok(bytes) => assert!(fits && bytes.len() == BODY_LIMIT),
            Err(error) => assert!(!fits && matches!(error, WatchError::TooLarge(BODY_LIMIT))),
        }
    }

    /// The certificate a renewal replaced holds a key the device made
    /// before, which the key history keeps.
    #[tokio::test]
    async fn a_certificate_from_before_a_key_rotation_is_the_devices_own() {
        let fixture = Fixture::new();
        let old = KeyPair::generate().unwrap();
        fixture
            .store()
            .save_key_history(&[hash(&old), hash(&fixture.own)])
            .unwrap();
        let log = FakeLog::default()
            .with(
                OLD_ID,
                false,
                Some(fixture.authority.issue(&old, WILDCARD, OLD_SERIAL)),
            )
            .with(OWN_ID, false, Some(fixture.own_certificate()));

        let status = fixture.check(&log, NOW).await;

        assert_eq!(status.error, None);
        assert!(status.foreign.is_empty());
    }

    /// A server that starts with a kept certificate and order records their
    /// keys before its certificate manager resumes the order.
    #[test]
    fn the_key_history_starts_from_the_kept_keys_when_connect_starts() {
        let fixture = Fixture::new();
        let ordered = KeyPair::generate().unwrap();
        fixture
            .store()
            .save_order(Some(&PendingOrder {
                key_pem: ordered.serialize_pem(),
                csr: CSR.to_owned(),
                replaces: None,
                submitted: true,
            }))
            .unwrap();
        assert_eq!(fixture.store().key_history().unwrap(), None);

        fixture.restarted();

        assert_eq!(
            fixture.store().key_history().unwrap(),
            Some(vec![hash(&fixture.own), hash(&ordered)])
        );
    }

    /// A search out of reach or an entry that does not arrive leaves the
    /// state unknown, never clean, and a restart still says so beside the
    /// time of the last full check.
    #[test_case(true ; "listing_fails")]
    #[test_case(false ; "certificate_fails")]
    #[tokio::test]
    async fn a_failed_check_leaves_the_state_unknown_across_a_restart(listing_fails: bool) {
        let fixture = Fixture::new();
        let clean = FakeLog::default().with(OWN_ID, false, Some(fixture.own_certificate()));
        assert_eq!(fixture.check(&clean, NOW).await.error, None);
        let failing = FakeLog {
            listing_fails,
            ..FakeLog::default().with(FOREIGN_ID, false, None)
        };

        let status = fixture.check(&failing, LATER).await;

        let failed = Some(WatchError::Status(BAD_GATEWAY).to_string());
        assert_eq!(status.error, failed);
        assert_eq!(status.checked_at, Some(milliseconds(NOW)));
        let restarted = fixture.restarted();
        assert_eq!(restarted.error, failed);
        assert_eq!(restarted.checked_at, Some(milliseconds(NOW)));
    }

    /// An entry that does not parse, in DER or PEM, stays unread and leaves
    /// the state unknown, and the entries after it, in either form, are still
    /// read and warned about.
    #[test_case(BROKEN, false ; "broken_der")]
    #[test_case(BROKEN_PEM, true ; "broken_pem")]
    #[tokio::test]
    async fn an_unreadable_entry_does_not_hide_the_entries_after_it(broken: &[u8], as_pem: bool) {
        let fixture = Fixture::new();
        let foreign = fixture.foreign_certificate(WILDCARD);
        let log = FakeLog::default()
            .with(UNREADABLE_ID, false, Some(broken.to_vec()))
            .with(
                FOREIGN_ID,
                false,
                Some(if as_pem { pem(&foreign) } else { foreign }),
            )
            .with(OWN_ID, false, Some(fixture.own_certificate()));

        let status = fixture.check(&log, NOW).await;

        assert_eq!(status.foreign.len(), 1);
        assert_eq!(
            status.error,
            Some(WatchError::Entry(UNREADABLE_ID).to_string())
        );
        assert_eq!(status.checked_at, None);
        let again = fixture.check(&log, LATER).await;
        assert_eq!(again.foreign, status.foreign);
        assert_eq!(
            log.fetched(),
            [UNREADABLE_ID, FOREIGN_ID, OWN_ID, UNREADABLE_ID]
        );
    }

    /// More entries than a check reads is a warning of its own, kept across
    /// a restart. The newest are still read, each once.
    #[tokio::test]
    async fn a_flooded_log_is_a_warning_of_its_own() {
        let fixture = Fixture::new();
        let listed = MAX_ENTRIES + 1;
        let own = fixture.own_certificate();
        let log = (1..=listed as u64).fold(FakeLog::default(), |log, id| {
            log.with(id, false, Some(own.clone()))
        });

        let status = fixture.check(&log, NOW).await;

        assert_eq!(status.overflow, Some(listed));
        assert_eq!(status.error, None);
        assert_eq!(status.checked_at, None);
        assert_eq!(log.fetched().len(), MAX_ENTRIES);
        assert!(!log.fetched().contains(&1));
        assert_eq!(fixture.restarted().overflow, Some(listed));
        fixture.check(&log, LATER).await;
        assert_eq!(log.fetched().len(), MAX_ENTRIES);
    }

    /// A key history that does not parse could miss the device's own keys,
    /// so the check marks the loss and sets the history aside at once, and
    /// reads unknown rather than flag a certificate issued before.
    #[tokio::test]
    async fn the_watch_sets_aside_a_key_history_that_does_not_load() {
        let fixture = Fixture::new();
        fixture.store().save_key_history(&[]).unwrap();
        fs::write(fixture.path(KEYS_FILE), BROKEN).unwrap();
        let log = FakeLog::default().with(
            FOREIGN_ID,
            false,
            Some(fixture.foreign_certificate(WILDCARD)),
        );

        let status = fixture.check(&log, NOW).await;

        assert_eq!(fs::read(fixture.path(KEYS_SET_ASIDE)).unwrap(), BROKEN);
        assert_eq!(fixture.store().keys_lost_at().unwrap(), Some(NOW));
        assert_eq!(status.error, Some(keys_lost()));
        assert!(status.foreign.is_empty());
    }

    /// A held entry keeps the state unknown until it expired, even once the
    /// log stops listing it and across a restart.
    #[tokio::test]
    async fn a_held_entry_keeps_the_state_unknown_when_the_log_drops_it() {
        let fixture = Fixture::new();
        fixture.store().save_keys_lost_at(NOW).unwrap();
        let log = FakeLog::default().with(
            FOREIGN_ID,
            false,
            Some(fixture.foreign_certificate(WILDCARD)),
        );
        let unlisted = FakeLog::default();
        let lost = Some(keys_lost());
        assert_eq!(fixture.check(&log, NOW).await.error, lost);

        let dropped = fixture.check(&unlisted, LATER).await;

        assert_eq!(dropped.error, lost);
        assert_eq!(fixture.restarted().error, lost);
        assert_eq!(fixture.check(&unlisted, LONG_EXPIRED).await.error, None);
    }

    /// A new hold is kept before the check goes on, so a stop right after it
    /// leaves the state unknown across a restart, even once the log stops
    /// listing the entry.
    #[tokio::test]
    async fn a_stop_after_a_hold_keeps_the_state_unknown() {
        let fixture = Fixture::new();
        fixture.store().save_keys_lost_at(NOW).unwrap();
        let stalling = FakeLog {
            stalls: Some(OWN_ID),
            ..FakeLog::default()
                .with(
                    FOREIGN_ID,
                    false,
                    Some(fixture.foreign_certificate(WILDCARD)),
                )
                .with(OWN_ID, false, Some(fixture.own_certificate()))
        };

        let finished = tokio::select! {
            _ = fixture.check(&stalling, NOW) => true,
            () = stalling.reached.notified() => false,
        };

        assert!(!finished);
        assert_eq!(fixture.restarted().error, Some(keys_lost()));
        let unlisted = fixture.check(&FakeLog::default(), LATER).await;
        assert_eq!(unlisted.error, Some(keys_lost()));
    }

    /// An entry dropped from the held entries past their cap keeps the state
    /// unknown until it expired, after the kept ones turn out to be the
    /// device's own and the log stops listing the dropped one.
    #[tokio::test]
    async fn a_held_entry_dropped_past_the_cap_keeps_the_state_unknown() {
        let fixture = Fixture::new();
        let mut watched = Watched::new(HOST);
        let kept = 1..=MAX_ENTRIES as u64;
        watched.hold(DROPPED_HOLD_ID, milliseconds(NOW));
        for id in kept.clone() {
            watched.hold(id, milliseconds(LATER));
        }
        fixture.store().save_transparency(&watched).unwrap();
        let own = fixture.own_certificate();
        let log = kept.fold(FakeLog::default(), |log, id| {
            log.with(id, false, Some(own.clone()))
        });

        let resolved = fixture.check(&log, NOW).await;
        let before_cutoff = fixture.check(&log, NOW + EXPIRED_KEPT.as_secs() - 1).await;
        let after_cutoff = fixture.check(&log, NOW + EXPIRED_KEPT.as_secs()).await;

        assert_eq!(log.fetched().len(), MAX_ENTRIES);
        assert_eq!(resolved.error, Some(keys_lost()));
        assert_eq!(before_cutoff.error, Some(keys_lost()));
        assert_eq!(after_cutoff.error, None);
    }

    /// A held entry whose key the history holds by the next check is the
    /// device's own, and leaves the held entries.
    #[tokio::test]
    async fn a_held_entry_found_to_be_own_is_released() {
        let fixture = Fixture::new();
        fixture.store().save_keys_lost_at(NOW).unwrap();
        let found = KeyPair::generate().unwrap();
        let log = FakeLog::default().with(
            OLD_ID,
            false,
            Some(fixture.authority.issue(&found, WILDCARD, OLD_SERIAL)),
        );
        assert!(fixture.check(&log, NOW).await.error.is_some());
        fixture
            .store()
            .save_key_history(&[hash(&found), hash(&fixture.own)])
            .unwrap();

        let status = fixture.check(&log, LATER).await;

        assert_eq!(status.error, None);
        assert!(status.foreign.is_empty());
        assert_eq!(fixture.check(&FakeLog::default(), LATER).await.error, None);
    }

    /// Dropping the oldest keys past the cap marks the loss first, so a
    /// certificate for a dropped key reads unknown, never foreign. When the
    /// mark fails, the history keeps the key past its cap.
    #[test_case(false ; "marked")]
    #[test_case(true ; "mark_fails")]
    #[tokio::test]
    async fn a_key_dropped_past_the_cap_never_raises_an_alert(mark_fails: bool) {
        let fixture = Fixture::new();
        let old = KeyPair::generate().unwrap();
        let filled: Vec<String> = [hash(&old)]
            .into_iter()
            .chain((1..MAX_KEYS).map(|filler| format!("{filler:064x}")))
            .collect();
        fixture.store().save_key_history(&filled).unwrap();
        fixture.store().fail_saving(KEYS_LOST_FILE, mark_fails);
        record_keys(fixture.store(), NOW).unwrap();
        fixture.store().fail_saving(KEYS_LOST_FILE, false);
        let log = FakeLog::default().with(
            OLD_ID,
            false,
            Some(fixture.authority.issue(&old, WILDCARD, OLD_SERIAL)),
        );

        let status = fixture.check(&log, NOW).await;

        assert!(status.foreign.is_empty());
        let recorded = fixture.store().key_history().unwrap().unwrap();
        assert_eq!(recorded.len(), MAX_KEYS + usize::from(mark_fails));
        let lost = (!mark_fails).then(keys_lost);
        assert_eq!(status.error, lost);
    }

    /// A key history that does not parse or outgrew its limit is moved aside
    /// and rebuilt from the kept keys, after the loss is marked. It may have
    /// held the key of an older certificate of the device's own, so the watch
    /// reads unknown rather than flag it.
    #[test_case(BROKEN.to_vec() ; "corrupt")]
    #[test_case(vec![b' '; OVERSIZED] ; "oversized")]
    #[tokio::test]
    async fn a_key_history_that_does_not_load_is_rebuilt_and_reads_unknown(kept: Vec<u8>) {
        let fixture = Fixture::new();
        fixture.store().save_key_history(&[]).unwrap();
        fs::write(fixture.path(KEYS_FILE), &kept).unwrap();
        let old = KeyPair::generate().unwrap();
        let log = FakeLog::default()
            .with(
                OLD_ID,
                false,
                Some(fixture.authority.issue(&old, WILDCARD, OLD_SERIAL)),
            )
            .with(OWN_ID, false, Some(fixture.own_certificate()));

        record_keys(fixture.store(), NOW).unwrap();
        let status = fixture.check(&log, NOW).await;

        assert_eq!(fs::read(fixture.path(KEYS_SET_ASIDE)).unwrap(), kept);
        assert_eq!(fixture.store().keys_lost_at().unwrap(), Some(NOW));
        assert_eq!(
            fixture.store().key_history().unwrap(),
            Some(vec![hash(&fixture.own)])
        );
        assert!(status.foreign.is_empty());
        assert_eq!(status.error, Some(keys_lost()));
        assert_eq!(status.checked_at, None);
    }

    /// A history that does not load stays where it is until the loss is
    /// marked, so a mark that fails loses nothing and the next try marks it.
    #[test]
    fn a_failed_loss_mark_leaves_the_history_in_place() {
        let fixture = Fixture::new();
        fixture.store().save_key_history(&[]).unwrap();
        fs::write(fixture.path(KEYS_FILE), BROKEN).unwrap();
        fixture.store().fail_saving(KEYS_LOST_FILE, true);

        assert!(record_keys(fixture.store(), NOW).is_err());
        assert_eq!(fs::read(fixture.path(KEYS_FILE)).unwrap(), BROKEN);
        assert!(!fixture.path(KEYS_SET_ASIDE).exists());
        fixture.store().fail_saving(KEYS_LOST_FILE, false);
        record_keys(fixture.store(), LATER).unwrap();

        assert_eq!(fixture.store().keys_lost_at().unwrap(), Some(LATER));
        assert_eq!(fs::read(fixture.path(KEYS_SET_ASIDE)).unwrap(), BROKEN);
    }

    /// A loss of keys holds back a certificate with an unknown key issued
    /// before it, which reads unknown until that certificate has expired.
    /// One issued after the loss alerts at once.
    #[test_case(NOW, false ; "issued_before_the_loss")]
    #[test_case(LOST_BEFORE_ISSUANCE, true ; "issued_after_the_loss")]
    #[tokio::test]
    async fn a_key_loss_holds_back_only_certificates_issued_before_it(lost_at: u64, alerts: bool) {
        let fixture = Fixture::new();
        fixture.store().save_keys_lost_at(lost_at).unwrap();
        let log = FakeLog::default().with(
            FOREIGN_ID,
            false,
            Some(fixture.foreign_certificate(WILDCARD)),
        );

        let first = fixture.check(&log, NOW).await;
        let expired = fixture.check(&log, LONG_EXPIRED).await;

        assert_eq!(first.foreign.len(), usize::from(alerts));
        assert_eq!(first.error, (!alerts).then(keys_lost));
        assert!(expired.foreign.is_empty());
        assert_eq!(expired.error, None);
        let fetched: &[u64] = if alerts {
            &[FOREIGN_ID]
        } else {
            &[FOREIGN_ID, FOREIGN_ID]
        };
        assert_eq!(log.fetched(), fetched);
    }

    /// A record of lost keys that does not load counts as a loss at the
    /// check, and is written again.
    #[tokio::test]
    async fn an_unreadable_loss_record_counts_as_a_loss_now() {
        let fixture = Fixture::new();
        fixture.store().save_keys_lost_at(NOW).unwrap();
        fs::write(fixture.path(KEYS_LOST_FILE), BROKEN).unwrap();
        let log = FakeLog::default().with(
            FOREIGN_ID,
            false,
            Some(fixture.foreign_certificate(WILDCARD)),
        );

        let status = fixture.check(&log, LATER).await;

        assert_eq!(fixture.store().keys_lost_at().unwrap(), Some(LATER));
        assert!(status.foreign.is_empty());
        assert_eq!(status.error, Some(keys_lost()));
    }

    /// The status keeps the most recently issued foreign certificates and
    /// clips their fields, so the kept state stays below its file limit.
    #[test]
    fn the_kept_foreign_certificates_stay_bounded() {
        let mut watched = Watched::new(HOST);
        let wide: String = [WIDE_CHARACTER; MAX_FIELD_CHARS + 1].iter().collect();
        let found = MAX_FOREIGN as u64 + 2;
        for issued in 0..found {
            watched.keep_foreign(ForeignCertificate {
                serial: issued.to_string(),
                issuer: String::new(),
                not_before: milliseconds(issued),
                not_after: milliseconds(NOW + found - issued),
                link: String::new(),
            });
        }
        let kept_until = |watched: &Watched| {
            watched
                .foreign
                .iter()
                .map(|kept| kept.not_after)
                .min()
                .unwrap()
        };

        assert_eq!(watched.foreign.len(), MAX_FOREIGN);
        assert_eq!(kept_until(&watched), milliseconds(NOW + DROPPED_LAST + 1));
        assert_eq!(watched.status().omitted, OMITTED);
        watched.prune(NOW + DROPPED_LAST + EXPIRED_KEPT.as_secs() - 1);
        assert_eq!(watched.status().omitted, OMITTED);
        watched.prune(NOW + DROPPED_LAST + EXPIRED_KEPT.as_secs());
        assert_eq!(watched.status().omitted, 0);
        assert_eq!(watched.foreign.len(), MAX_FOREIGN);
        assert_eq!(clipped(wide).chars().count(), MAX_FIELD_CHARS);
    }

    /// A warning is kept before the check goes on, so a stop right after it
    /// neither loses it nor finds it again.
    #[tokio::test]
    async fn a_stop_after_a_warning_keeps_it_once() {
        let fixture = Fixture::new();
        let foreign = fixture.foreign_certificate(WILDCARD);
        let stalling = FakeLog {
            stalls: Some(OWN_ID),
            ..FakeLog::default()
                .with(FOREIGN_ID, false, Some(foreign.clone()))
                .with(OWN_ID, false, Some(fixture.own_certificate()))
        };

        let finished = tokio::select! {
            _ = fixture.check(&stalling, NOW) => true,
            () = stalling.reached.notified() => false,
        };

        assert!(!finished);
        assert_eq!(fixture.restarted().foreign.len(), 1);
        let log = FakeLog::default()
            .with(FOREIGN_ID, false, Some(foreign))
            .with(OWN_ID, false, Some(fixture.own_certificate()));
        let status = fixture.check(&log, LATER).await;
        assert_eq!(status.foreign.len(), 1);
        assert_eq!(status.error, None);
        assert_eq!(log.fetched(), [OWN_ID]);
    }

    /// An alert is kept, so a restart shows it at once, and an entry read
    /// once is never fetched again.
    #[tokio::test]
    async fn an_alert_survives_a_restart_and_each_entry_is_fetched_once() {
        let fixture = Fixture::new();
        let log = FakeLog::default()
            .with(OWN_ID, false, Some(fixture.own_certificate()))
            .with(
                FOREIGN_ID,
                false,
                Some(fixture.foreign_certificate(WILDCARD)),
            );
        let found = fixture.check(&log, NOW).await;
        assert_eq!(found.foreign.len(), 1);

        assert_eq!(fixture.restarted(), found);
        let again = fixture.check(&log, LATER).await;

        assert_eq!(again.foreign, found.foreign);
        assert_eq!(again.checked_at, Some(milliseconds(LATER)));
        assert_eq!(log.fetched(), [FOREIGN_ID, OWN_ID]);
    }

    /// A foreign certificate leaves the status a while after it expired, and
    /// one that expired long ago is no news.
    #[tokio::test]
    async fn a_long_expired_foreign_certificate_leaves_the_status() {
        let fixture = Fixture::new();
        let foreign = fixture.foreign_certificate(WILDCARD);
        let log = FakeLog::default().with(FOREIGN_ID, false, Some(foreign.clone()));
        assert_eq!(fixture.check(&log, NOW).await.foreign.len(), 1);

        assert!(fixture.check(&log, LONG_EXPIRED).await.foreign.is_empty());

        let restarted = Fixture::new();
        let log = FakeLog::default().with(FOREIGN_ID, false, Some(foreign));
        assert!(restarted.check(&log, LONG_EXPIRED).await.foreign.is_empty());
    }

    /// Kept state that does not parse or outgrew its limit starts over, and
    /// the check finds every entry again.
    #[test_case(BROKEN.to_vec() ; "corrupt")]
    #[test_case(vec![b' '; OVERSIZED] ; "oversized")]
    #[tokio::test]
    async fn kept_state_that_does_not_read_starts_over(kept: Vec<u8>) {
        let fixture = Fixture::new();
        let log = FakeLog::default().with(
            FOREIGN_ID,
            false,
            Some(fixture.foreign_certificate(WILDCARD)),
        );
        fixture.check(&log, NOW).await;
        fs::write(fixture.path(TRANSPARENCY_FILE), kept).unwrap();

        let status = fixture.check(&log, LATER).await;

        assert_eq!(status.error, None);
        assert_eq!(status.foreign.len(), 1);
        assert_eq!(log.fetched(), [FOREIGN_ID, FOREIGN_ID]);
    }

    /// A precertificate and its certificate are two entries for one
    /// issuance, which warrants one alert.
    #[tokio::test]
    async fn a_precertificate_and_its_certificate_raise_one_alert() {
        let fixture = Fixture::new();
        let certificate = fixture.foreign_certificate(WILDCARD);
        let log = FakeLog::default()
            .with(PRECERTIFICATE_ID, false, Some(certificate.clone()))
            .with(FOREIGN_ID, false, Some(certificate));

        let status = fixture.check(&log, NOW).await;

        assert_eq!(status.foreign.len(), 1);
        assert_eq!(log.fetched().len(), 2);
    }

    /// A check counts as clean only once the search lists the device's
    /// certificate or its precertificate, from a day after its start until
    /// it expired. Another certificate with the same key does not count.
    #[test_case(Some(false), NOW, false ; "listed")]
    #[test_case(Some(true), NOW, false ; "listed_as_precertificate")]
    #[test_case(None, WITHIN_GRACE, false ; "missing_within_the_grace")]
    #[test_case(None, NOW, true ; "missing_past_the_grace")]
    #[test_case(None, LONG_EXPIRED, false ; "missing_after_it_expired")]
    #[tokio::test]
    async fn a_check_is_clean_only_once_the_devices_certificate_is_listed(
        precertificate: Option<bool>,
        now: u64,
        unlisted: bool,
    ) {
        let fixture = Fixture::new();
        fixture.keep_own_certificate();
        let older = fixture.authority.issue(&fixture.own, WILDCARD, OLD_SERIAL);
        let mut log = FakeLog::default().with(OLD_ID, false, Some(older));
        if let Some(precertificate) = precertificate {
            let own = if precertificate {
                fixture
                    .authority
                    .precertificate(&fixture.own, WILDCARD, OWN_SERIAL)
            } else {
                fixture.own_certificate()
            };
            log = log.with(OWN_ID, false, Some(own));
        }
        let error = unlisted.then(|| WatchError::Unlisted.to_string());

        let status = fixture.check(&log, now).await;
        let again = fixture.check(&log, now).await;

        assert_eq!(status.error, error);
        assert_eq!(status.checked_at.is_none(), unlisted);
        assert_eq!(again.error, error);
        assert_eq!(fixture.restarted().error, error);
        assert_eq!(log.fetched().len(), log.certificates.len());
    }

    /// A foreign certificate raises its alert while the search still misses
    /// the device's certificate, and both stay across a restart.
    #[tokio::test]
    async fn a_foreign_certificate_alerts_while_the_devices_certificate_is_unlisted() {
        let fixture = Fixture::new();
        fixture.keep_own_certificate();
        let log = FakeLog::default().with(
            FOREIGN_ID,
            false,
            Some(fixture.foreign_certificate(WILDCARD)),
        );
        let unlisted = Some(WatchError::Unlisted.to_string());

        let status = fixture.check(&log, NOW).await;
        let restarted = fixture.restarted();

        assert_eq!(status.foreign.len(), 1);
        assert_eq!(status.error, unlisted);
        assert_eq!(restarted.foreign, status.foreign);
        assert_eq!(restarted.error, unlisted);
    }

    /// When the log lists more entries than a check reads, the device's
    /// certificate counts only among the newest.
    #[test_case(1, true ; "older_than_the_entries_read")]
    #[test_case(MAX_ENTRIES as u64 + 1, false ; "among_the_entries_read")]
    #[tokio::test]
    async fn a_flooded_log_counts_the_devices_certificate_only_among_the_newest(
        own_id: u64,
        unlisted: bool,
    ) {
        let fixture = Fixture::new();
        fixture.keep_own_certificate();
        let older = fixture.authority.issue(&fixture.own, WILDCARD, OLD_SERIAL);
        let log = (1..=MAX_ENTRIES as u64 + 1).fold(FakeLog::default(), |log, id| {
            let logged = if id == own_id {
                fixture.own_certificate()
            } else {
                older.clone()
            };
            log.with(id, false, Some(logged))
        });

        let status = fixture.check(&log, NOW).await;

        assert_eq!(
            status.error,
            unlisted.then(|| WatchError::Unlisted.to_string())
        );
        assert_eq!(status.overflow, Some(MAX_ENTRIES + 1));
    }

    /// A state kept before the watch recorded the device's own entries keeps
    /// its findings, and the next check reads every entry again to find the
    /// device's certificate.
    #[tokio::test]
    async fn a_state_from_before_the_own_entries_keeps_its_findings() {
        let fixture = Fixture::new();
        fixture.keep_own_certificate();
        let mut watched = Watched::new(HOST);
        watched.keep_foreign(ForeignCertificate {
            serial: FOREIGN_SERIAL.to_string(),
            issuer: String::new(),
            not_before: NOT_BEFORE,
            not_after: NOT_AFTER,
            link: format!("{LINK}{FOREIGN_ID}"),
        });
        watched.hold(HELD_ID, NOT_AFTER);
        watched.checked.extend([OWN_ID, FOREIGN_ID]);
        watched.checked_at = Some(milliseconds(NOW));
        let mut kept = serde_json::to_value(&watched).unwrap();
        kept.as_object_mut().unwrap().remove(OWN_FIELD);
        fixture.store().save_transparency(&watched).unwrap();
        fs::write(fixture.path(TRANSPARENCY_FILE), kept.to_string()).unwrap();
        let log = FakeLog::default().with(OWN_ID, false, Some(fixture.own_certificate()));

        let status = fixture.check(&log, LATER).await;

        assert_eq!(status.foreign, watched.foreign);
        assert_eq!(status.checked_at, watched.checked_at);
        assert_eq!(status.error, Some(keys_lost()));
        assert_eq!(log.fetched(), [OWN_ID]);
        let own = fixture.store().transparency().unwrap().unwrap().own;
        assert!(own.unwrap().contains_key(&OWN_ID));
    }

    /// The watch reads the kept chain as the TLS acceptor does, and a kept
    /// chain that does not parse leaves the state unknown.
    #[test_case(true, WatchError::Unlisted ; "after_a_leading_newline")]
    #[test_case(false, WatchError::OwnCertificate ; "that_does_not_parse")]
    #[tokio::test]
    async fn the_kept_chain_reads_as_the_acceptor_reads_it(parses: bool, error: WatchError) {
        let fixture = Fixture::new();
        let chain = if parses {
            format!("\n{}", pem_text(&fixture.own_certificate()))
        } else {
            String::from_utf8(BROKEN_PEM.to_vec()).unwrap()
        };
        fixture.keep_chain(chain);

        let status = fixture.check(&FakeLog::default(), NOW).await;

        assert_eq!(status.error, Some(error.to_string()));
    }

    /// A search that fails is tried again soon, but one that has not listed
    /// the device's certificate yet waits for the usual interval, since it
    /// takes days to catch up.
    #[test_case(true, WatchError::Status(BAD_GATEWAY), true ; "failed")]
    #[test_case(false, WatchError::Unlisted, false ; "unlisted")]
    #[tokio::test]
    async fn only_a_failed_search_is_tried_again_soon(
        listing_fails: bool,
        error: WatchError,
        retry: bool,
    ) {
        let fixture = Fixture::new();
        fixture.keep_own_certificate();
        let log = FakeLog {
            listing_fails,
            ..FakeLog::default()
        };

        let checked = fixture.checked(&log, NOW).await;

        assert_eq!(checked.retry, retry);
        assert_eq!(checked.status.error, Some(error.to_string()));
    }
}
