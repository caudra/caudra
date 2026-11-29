//! Installs Chrome for Testing into Caudra's cache, only ever after the user said yes. The version
//! and URL come from Google's Chrome for Testing index over HTTPS, through Caudra's proxy rules.
//!
//! What is verified: the archive's CRC-32 of every file as it unpacks, and that the unpacked tree
//! holds the executable where the layout puts it. What is not: the index publishes no digest or
//! signature, so nothing ties the bytes to Google beyond the HTTPS connection to its host.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use caudra_config::client;
use reqwest::redirect::Policy;
use reqwest::{RequestBuilder, Response, StatusCode, header};
use serde_json::Value;
use tokio::sync::watch;
use tokio::time::{Instant, timeout_at};
use url::Url;

use crate::discover::{self, Flavor};
use crate::wire::InstallProgress;

pub const CFT_INDEX: &str = "https://googlechromelabs.github.io/chrome-for-testing/last-known-good-versions-with-downloads.json";
const CHANNEL: &str = "Stable";
const HEADLESS_SHELL: &str = "chrome-headless-shell";
const FULL: &str = "chrome";
const ZIP_SUFFIX: &str = ".zip";
const PARTIAL_SUFFIX: &str = ".partial";
const UNPACKING_PREFIX: &str = ".unpacking-";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
/// A download slower than this many bytes a second for [`STALL_TIMEOUT`] is given up.
const STALL_BYTES_PER_SECOND: u64 = 1024;
const STALL_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_INDEX_BYTES: u64 = 4 << 20;
const MAX_REDIRECTS: usize = 5;

#[derive(Debug, thiserror::Error)]
pub enum DownloadError {
    #[error("Chrome for Testing has no build for this platform")]
    Unsupported,
    #[error("the Chrome for Testing index has no {0} download for {1}")]
    NotListed(&'static str, &'static str),
    #[error("could not read the Chrome for Testing index: {0}")]
    Index(String),
    #[error("{url} answered {status}")]
    Status { url: String, status: StatusCode },
    #[error(transparent)]
    Http(#[from] reqwest::Error),
    #[error(transparent)]
    Client(#[from] client::ClientError),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error("the archive is damaged: {0}")]
    Archive(#[from] zip::result::ZipError),
    #[error("the archive holds no executable where Chrome for Testing puts it")]
    NoExecutable,
}

/// The Chrome for Testing name of this machine's platform.
pub fn platform() -> Option<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => Some("linux64"),
        ("macos", "aarch64") => Some("mac-arm64"),
        ("macos", "x86_64") => Some("mac-x64"),
        ("windows", "x86_64") => Some("win64"),
        ("windows", "x86") => Some("win32"),
        _ => None,
    }
}

fn download_name(flavor: Flavor) -> &'static str {
    match flavor {
        Flavor::HeadlessShell => HEADLESS_SHELL,
        Flavor::Full => FULL,
    }
}

/// Downloads and unpacks `flavor` under `root`, reporting each step on `progress`, and returns the
/// executable. A download cut short resumes where it stopped when the server allows it, and
/// starts over otherwise. Blocks: run it off the async runtime.
pub fn install(
    index: &str,
    root: &Path,
    flavor: Flavor,
    progress: &watch::Sender<InstallProgress>,
) -> Result<PathBuf, DownloadError> {
    let platform = platform().ok_or(DownloadError::Unsupported)?;
    let name = download_name(flavor);
    progress.send_replace(InstallProgress::Resolving);
    let (version, url) = resolve(index, name, platform)?;
    let directory = root.join(format!("{name}-{version}"));
    if let Some(path) = discover::executable_in(&directory, flavor) {
        progress.send_replace(InstallProgress::Done {
            version,
            path: path.clone(),
        });
        return Ok(path);
    }
    fs::create_dir_all(root)?;
    let archive = root.join(format!("{name}-{version}{ZIP_SUFFIX}"));
    let partial = root.join(format!("{name}-{version}{ZIP_SUFFIX}{PARTIAL_SUFFIX}"));
    client::block_on(fetch(&url, &partial, |received, total| {
        progress.send_replace(InstallProgress::Downloading {
            version: version.clone(),
            received,
            total,
        });
    }))??;
    fs::rename(&partial, &archive)?;
    progress.send_replace(InstallProgress::Unpacking {
        version: version.clone(),
    });
    let unpacking = root.join(format!("{UNPACKING_PREFIX}{name}-{version}"));
    let unpacked = unpack(&archive, &unpacking, flavor);
    let _ = fs::remove_file(&archive);
    let executable = match unpacked {
        Ok(()) => {
            fs::rename(&unpacking, &directory)?;
            discover::executable_in(&directory, flavor).ok_or(DownloadError::NoExecutable)
        }
        Err(error) => {
            let _ = fs::remove_dir_all(&unpacking);
            Err(error)
        }
    }?;
    tracing::info!(%version, path = %executable.display(), "installed Chrome for Testing");
    progress.send_replace(InstallProgress::Done {
        version,
        path: executable.clone(),
    });
    Ok(executable)
}

fn get(url: &str) -> Result<RequestBuilder, DownloadError> {
    let parsed = Url::parse(url).map_err(|error| DownloadError::Index(error.to_string()))?;
    Ok(client::builder(&caudra_config::proxy_route(&parsed))?
        .connect_timeout(CONNECT_TIMEOUT)
        .read_timeout(STALL_TIMEOUT)
        .redirect(Policy::limited(MAX_REDIRECTS))
        .build()?
        .get(parsed))
}

/// Stop a slow trickle as well as a completely idle connection.
async fn copy(
    mut response: Response,
    mut limit: u64,
    mut write: impl FnMut(&[u8]) -> io::Result<()>,
) -> Result<(), DownloadError> {
    let mut deadline = Instant::now() + STALL_TIMEOUT;
    let mut bytes = 0;
    while limit > 0 {
        let Some(chunk) = timeout_at(deadline, response.chunk())
            .await
            .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))??
        else {
            break;
        };
        let keep = limit.min(chunk.len() as u64);
        write(&chunk[..keep as usize])?;
        limit -= keep;
        bytes += keep;
        if bytes >= STALL_BYTES_PER_SECOND * STALL_TIMEOUT.as_secs() {
            deadline = Instant::now() + STALL_TIMEOUT;
            bytes = 0;
        }
    }
    Ok(())
}

pub(crate) fn bounded_get(url: &str, limit: u64) -> Result<Vec<u8>, DownloadError> {
    client::block_on(async {
        let response = get(url)?.send().await?;
        if !response.status().is_success() {
            return Err(DownloadError::Status {
                url: url.to_owned(),
                status: response.status(),
            });
        }
        let mut bytes = Vec::new();
        copy(response, limit, |chunk| bytes.write_all(chunk)).await?;
        Ok(bytes)
    })?
}

/// The newest stable version and the URL of its `name` archive for `platform`.
fn resolve(
    index: &str,
    name: &'static str,
    platform: &'static str,
) -> Result<(String, String), DownloadError> {
    let body = bounded_get(index, MAX_INDEX_BYTES)?;
    let index: Value =
        serde_json::from_slice(&body).map_err(|error| DownloadError::Index(error.to_string()))?;
    let channel = &index["channels"][CHANNEL];
    let version = channel["version"]
        .as_str()
        .filter(|version| {
            version
                .bytes()
                .all(|byte| byte.is_ascii_digit() || byte == b'.')
        })
        .ok_or_else(|| DownloadError::Index(format!("no {CHANNEL} version")))?;
    let url = channel["downloads"][name]
        .as_array()
        .into_iter()
        .flatten()
        .find(|download| download["platform"] == platform)
        .and_then(|download| download["url"].as_str())
        .ok_or(DownloadError::NotListed(name, platform))?;
    Ok((version.to_owned(), url.to_owned()))
}

/// Downloads `url` into `partial`, continuing from what an earlier attempt left there.
async fn fetch(
    url: &str,
    partial: &Path,
    mut report: impl FnMut(u64, Option<u64>),
) -> Result<(), DownloadError> {
    let had = fs::metadata(partial).map_or(0, |metadata| metadata.len());
    let mut request = get(url)?;
    if had > 0 {
        request = request.header(header::RANGE, format!("bytes={had}-"));
    }
    let response = request.send().await?;
    let resumed = response.status() == StatusCode::PARTIAL_CONTENT;
    if !resumed && !response.status().is_success() {
        return Err(DownloadError::Status {
            url: url.to_owned(),
            status: response.status(),
        });
    }
    let mut file = match resumed {
        true => OpenOptions::new().append(true).open(partial)?,
        false => File::create(partial)?,
    };
    let mut received = if resumed { had } else { 0 };
    let total = response
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|length| length.to_str().ok()?.parse::<u64>().ok())
        .map(|length| length + received);
    copy(response, u64::MAX, |chunk| {
        file.write_all(chunk)?;
        received += chunk.len() as u64;
        report(received, total);
        Ok(())
    })
    .await?;
    file.sync_all()?;
    match total {
        Some(total) if total != received => Err(DownloadError::Io(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            format!("the download stopped at {received} of {total} bytes"),
        ))),
        _ => Ok(()),
    }
}

/// Unpacks `archive` into a fresh `into`, checking every file's CRC-32 as it goes.
fn unpack(archive: &Path, into: &Path, flavor: Flavor) -> Result<(), DownloadError> {
    if into.exists() {
        fs::remove_dir_all(into)?;
    }
    let mut zip = zip::ZipArchive::new(File::open(archive)?)?;
    zip.extract(into)?;
    discover::executable_in(into, flavor)
        .map(|_| ())
        .ok_or(DownloadError::NoExecutable)
}

#[cfg(all(test, target_os = "linux", target_arch = "x86_64"))]
mod tests {
    use std::io::{BufRead, BufReader, Cursor};
    use std::net::{TcpListener, TcpStream};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::thread;

    use futures_util::stream;
    use http::Response as HttpResponse;
    use reqwest::Body;
    use serde_json::json;
    use tempfile::TempDir;
    use zip::write::SimpleFileOptions;
    use zip::{CompressionMethod, ZipWriter};

    use super::*;

    const VERSION: &str = "156.0.8078.80";
    const SHELL_PATH: &str = "chrome-headless-shell-linux64/chrome-headless-shell";
    const SHELL_BODY: &[u8] = b"#!/bin/sh\n";
    const EXECUTABLE_MODE: u32 = 0o755;
    const INDEX_PATH: &str = "/index.json";
    const ARCHIVE_PATH: &str = "/shell.zip";

    #[tokio::test(start_paused = true)]
    async fn a_body_that_trickles_without_going_idle_still_times_out() {
        let trickle = stream::unfold((), |()| async {
            tokio::time::sleep(STALL_TIMEOUT / 4).await;
            Some((Ok::<_, io::Error>(&b"x"[..]), ()))
        });
        let response = Response::from(HttpResponse::new(Body::wrap_stream(trickle)));
        let mut received = 0;
        let error = copy(response, STALL_BYTES_PER_SECOND, |bytes| {
            received += bytes.len();
            Ok(())
        })
        .await
        .unwrap_err();
        assert!(received > 0);
        assert!(
            matches!(error, DownloadError::Io(error) if error.kind() == io::ErrorKind::TimedOut)
        );
    }

    /// Stored uncompressed, so the executable's bytes sit in the archive as they are.
    fn archive() -> Vec<u8> {
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        let options = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Stored)
            .unix_permissions(EXECUTABLE_MODE);
        zip.start_file(SHELL_PATH, options).unwrap();
        zip.write_all(SHELL_BODY).unwrap();
        zip.finish().unwrap().into_inner()
    }

    /// Serves the index and the archive on loopback, honoring `Range`, for `requests` requests,
    /// and counts the archive bytes it sent.
    fn serve(archive: Vec<u8>, requests: usize) -> (String, Arc<AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let index = json!({"channels": {CHANNEL: {"version": VERSION, "downloads": {
            HEADLESS_SHELL: [{"platform": "linux64", "url": format!("{base}{ARCHIVE_PATH}")}]
        }}}})
        .to_string()
        .into_bytes();
        let served = Arc::new(AtomicUsize::default());
        let counter = Arc::clone(&served);
        thread::spawn(move || {
            for stream in listener.incoming().take(requests) {
                answer(stream.unwrap(), &index, &archive, &counter);
            }
        });
        (format!("{base}{INDEX_PATH}"), served)
    }

    fn answer(mut stream: TcpStream, index: &[u8], archive: &[u8], served: &AtomicUsize) {
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut lines = Vec::new();
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            if line.trim().is_empty() {
                break;
            }
            lines.push(line.trim().to_owned());
        }
        let from = lines.iter().find_map(|line| {
            line.to_ascii_lowercase()
                .strip_prefix("range: bytes=")?
                .strip_suffix('-')?
                .parse::<usize>()
                .ok()
        });
        let (status, body) = match (lines[0].contains(INDEX_PATH), from) {
            (true, _) => ("200 OK", index),
            (false, Some(from)) => ("206 Partial Content", &archive[from..]),
            (false, None) => ("200 OK", archive),
        };
        if !lines[0].contains(INDEX_PATH) {
            served.fetch_add(body.len(), Ordering::Relaxed);
        }
        write!(
            stream,
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .unwrap();
        stream.write_all(body).unwrap();
    }

    fn installed_directory(root: &Path) -> PathBuf {
        root.join(format!("{HEADLESS_SHELL}-{VERSION}"))
    }

    #[test]
    fn a_consented_install_unpacks_an_executable() {
        let root = TempDir::new().unwrap();
        let (index, _) = serve(archive(), 2);
        let (progress, _) = watch::channel(InstallProgress::Idle);

        let executable = install(&index, root.path(), Flavor::HeadlessShell, &progress).unwrap();

        assert_eq!(
            executable,
            installed_directory(root.path()).join(SHELL_PATH)
        );
        assert_eq!(fs::read(&executable).unwrap(), SHELL_BODY);
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);
    }

    #[test]
    fn a_cut_download_resumes_where_it_stopped() {
        let root = TempDir::new().unwrap();
        let archive = archive();
        let half = archive.len() / 2;
        let partial = format!("{HEADLESS_SHELL}-{VERSION}{ZIP_SUFFIX}{PARTIAL_SUFFIX}");
        fs::write(root.path().join(partial), &archive[..half]).unwrap();
        let (index, served) = serve(archive.clone(), 2);
        let (progress, _) = watch::channel(InstallProgress::Idle);

        install(&index, root.path(), Flavor::HeadlessShell, &progress).unwrap();

        assert_eq!(served.load(Ordering::Relaxed), archive.len() - half);
        assert!(installed_directory(root.path()).is_dir());
    }

    #[test]
    fn a_damaged_archive_leaves_nothing_behind() {
        let root = TempDir::new().unwrap();
        let mut damaged = archive();
        let body = damaged
            .windows(SHELL_BODY.len())
            .position(|window| window == SHELL_BODY)
            .unwrap();
        damaged[body] ^= 0xFF;
        let (index, _) = serve(damaged, 2);
        let (progress, _) = watch::channel(InstallProgress::Idle);

        let installed = install(&index, root.path(), Flavor::HeadlessShell, &progress);

        assert!(matches!(installed, Err(DownloadError::Archive(_))));
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
    }
}
