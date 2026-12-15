//! The built `caudra` binary as microsandbox's runtime: the SDK boots a computer from an OCI
//! image by executing it, the way it executes `msb`. Needs `/dev/kvm`, access to Docker Hub and
//! GitHub, and `CAUDRA_COMPUTER_KVM=1`; skipped otherwise.

#![cfg(target_os = "linux")]

use std::env;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::time::Instant;

use caudra_computer::runtime::home::{MAX_HOME_BYTES, MSB_HOME_ENV};
use caudra_computer::runtime::kernel::{self, KernelStatus};
use color_eyre::Result;
use microsandbox::Sandbox;
use microsandbox::config::set_sdk_msb_path;

const BINARY: &str = env!("CARGO_BIN_EXE_caudra");
const GATE_ENV: &str = "CAUDRA_COMPUTER_KVM";
const GATE_ON: &str = "1";
const KVM_DEVICE: &str = "/dev/kvm";
/// The temp directory nextest picks is too deep for the sockets a home holds.
const SHORT_TEMP_ROOT: &str = "/tmp";
const HOME_PREFIX: &str = "caudra-msb";
const SANDBOX_PREFIX: &str = "caudra-it";
const IMAGE: &str = "ubuntu:24.04";
const CPUS: u8 = 1;
const MEMORY_MIB: u32 = 512;
const PROGRAM: &str = "uname";
const ARGUMENT: &str = "-a";
const KERNEL_NAME: &str = "Linux";

#[test]
fn caudra_boots_a_computer_as_its_own_runtime() {
    if env::var(GATE_ENV).as_deref() != Ok(GATE_ON) || !Path::new(KVM_DEVICE).exists() {
        eprintln!("skipped: needs {KVM_DEVICE} and {GATE_ENV}={GATE_ON}");
        return;
    }
    let home = tempfile::Builder::new()
        .prefix(HOME_PREFIX)
        .tempdir_in(SHORT_TEMP_ROOT)
        .unwrap();
    assert!(home.path().as_os_str().as_bytes().len() <= MAX_HOME_BYTES);
    // SAFETY: no other thread exists yet. nextest runs each test in a process of its own, and the
    // runtime below starts after this write.
    unsafe { env::set_var(MSB_HOME_ENV, home.path()) };
    set_sdk_msb_path(BINARY);
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(boot(home.path()));
}

async fn boot(home: &Path) {
    if let KernelStatus::Missing(offer) = kernel::status(home).unwrap() {
        offer.accept().await.unwrap();
    }
    let name = format!("{SANDBOX_PREFIX}-{}", std::process::id());
    let booted = create_and_run(&name).await;
    let removed = stop_and_remove(&name).await;
    let output = booted.unwrap();
    removed.unwrap();
    assert!(output.starts_with(KERNEL_NAME), "{output}");
}

async fn create_and_run(name: &str) -> Result<String> {
    let started = Instant::now();
    let sandbox = Sandbox::builder(name)
        .image(IMAGE)
        .cpus(CPUS)
        .memory(MEMORY_MIB)
        .create_detached()
        .await?;
    eprintln!("created {name} from {IMAGE} in {:?}", started.elapsed());
    let started = Instant::now();
    let output = sandbox.exec(PROGRAM, [ARGUMENT]).await?.stdout()?;
    eprintln!(
        "ran {PROGRAM} in {:?}: {}",
        started.elapsed(),
        output.trim()
    );
    Ok(output)
}

async fn stop_and_remove(name: &str) -> Result<()> {
    let started = Instant::now();
    if let Ok(sandbox) = Sandbox::get(name).await {
        sandbox.stop().await?;
    }
    Sandbox::remove(name).await?;
    eprintln!("stopped and removed {name} in {:?}", started.elapsed());
    Ok(())
}
