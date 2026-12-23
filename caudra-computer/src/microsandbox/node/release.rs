//! Downloads this Caudra's own published Linux build for the computers of this machine, once a
//! person agrees to it. The release's checksum file names the digest, as it does for Caudra's
//! updates, and the archive must hold exactly this hub's revision.

use std::io::Write;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use caudra_config::client::{ClientError, builder, describe};
use caudra_config::https_proxy_route;
use caudra_storage::version::{
    CHECKSUM_ASSET, CHECKSUM_BYTES, asset_url, asset_url_allowed, expected_digest,
};
use reqwest::redirect::{Attempt, Policy};
use reqwest::{Client, Response};
use tempfile::NamedTempFile;
use thiserror::Error;
use tokio::task::{JoinError, spawn_blocking};

use super::artifact::{
    ArtifactError, BuildPin, GuestTarget, MAX_ARCHIVE, NodeArchive, RequiredBuild, cache,
};
use crate::progress::{Meter, Moved, Phase, Report};

const MAX_REDIRECTS: usize = 5;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const STALL_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Error)]
pub enum ReleaseError {
    #[error(transparent)]
    Artifact(ArtifactError),
    #[error(
        "This Caudra is not the build that release {0} published, so its Linux archive does not match. Stage a matching archive with caudra computer update --stage-node."
    )]
    Unpublished(String),
    #[error("Cannot set up the download of Caudra for Linux: {0}")]
    Client(#[from] ClientError),
    #[error("The download of Caudra for Linux failed: {0}")]
    Download(String),
    #[error("The release's checksums cannot be used: {0}.")]
    Checksums(&'static str),
    #[error("The download of Caudra for Linux is larger than a build can be.")]
    TooLarge,
    #[error("The download of Caudra for Linux stopped: {0}")]
    Task(#[from] JoinError),
}

impl From<ArtifactError> for ReleaseError {
    fn from(error: ArtifactError) -> Self {
        Self::Artifact(error)
    }
}

/// Where the build this Caudra needs downloads from, to show before a person agrees.
pub fn download_url() -> Result<String, ArtifactError> {
    let build = RequiredBuild::for_local_hub()?;
    Ok(asset_url(&tag(&build), &build.asset))
}

/// Downloads that build into the private cache in `home`, telling `report` how it goes.
pub async fn download(home: PathBuf, report: Report<'_>) -> Result<NodeArchive, ReleaseError> {
    let build = RequiredBuild::for_local_hub()?;
    let tag = tag(&build);
    let client = builder(&https_proxy_route())?
        .redirect(Policy::custom(follow_release))
        .connect_timeout(CONNECT_TIMEOUT)
        .read_timeout(STALL_TIMEOUT)
        .build()
        .map_err(failed)?;
    let mut manifest = Vec::new();
    let mut checksums = get(&client, &asset_url(&tag, CHECKSUM_ASSET)).await?;
    while let Some(chunk) = checksums.chunk().await.map_err(failed)? {
        if (manifest.len() + chunk.len()) as u64 > CHECKSUM_BYTES {
            return Err(ReleaseError::TooLarge);
        }
        manifest.extend_from_slice(&chunk);
    }
    let digest = expected_digest(&manifest, &build.asset).map_err(ReleaseError::Checksums)?;
    let pin = BuildPin::for_local_hub(GuestTarget::native()?, digest)?;
    let staging = home.clone();
    let mut staged = spawn_blocking(move || NamedTempFile::new_in(cache(&staging)?))
        .await?
        .map_err(ArtifactError::from)?;
    let mut archive = get(&client, &asset_url(&tag, &build.asset)).await?;
    let total = archive.content_length();
    let mut meter = Meter::default();
    let mut done = 0;
    while let Some(chunk) = archive.chunk().await.map_err(failed)? {
        done += chunk.len() as u64;
        if done > MAX_ARCHIVE {
            return Err(ReleaseError::TooLarge);
        }
        staged.write_all(&chunk).map_err(ArtifactError::from)?;
        let moved = Moved {
            done,
            fresh: done,
            total,
            ..Moved::of(Phase::Downloading)
        };
        report(meter.measure(moved, Instant::now()));
    }
    spawn_blocking(move || pin.stage_file(&home, staged.path()))
        .await?
        .map_err(|error| match error {
            ArtifactError::WrongBuild => ReleaseError::Unpublished(tag),
            error => ReleaseError::Artifact(error),
        })
}

fn tag(build: &RequiredBuild) -> String {
    format!("v{}", build.version)
}

fn failed(error: reqwest::Error) -> ReleaseError {
    ReleaseError::Download(describe(error))
}

async fn get(client: &Client, url: &str) -> Result<Response, ReleaseError> {
    client
        .get(url)
        .send()
        .await
        .and_then(Response::error_for_status)
        .map_err(failed)
}

fn follow_release(attempt: Attempt) -> reqwest::redirect::Action {
    if attempt.previous().len() >= MAX_REDIRECTS || !asset_url_allowed(attempt.url().as_str()) {
        attempt.stop()
    } else {
        attempt.follow()
    }
}
