//! A relay of its own for the web UI's browser specs: the in-process test
//! relay, run until it is killed. It prints one JSON line with where it
//! listens and the root its certificates chain to. With `--one-port` it takes
//! QUIC on the port of its TLS listener, where a browser that reaches a
//! device over TCP reaches it over QUIC too. Without it, a browser's QUIC
//! goes nowhere, as on a network that blocks UDP. Only debug builds have the
//! test relay, so a release build of this example only says so.

#[cfg(debug_assertions)]
use std::env;
#[cfg(debug_assertions)]
use std::future;
#[cfg(not(debug_assertions))]
use std::process::ExitCode;

#[cfg(debug_assertions)]
use caudra_relay::testing::TestRelay;
#[cfg(debug_assertions)]
use color_eyre::eyre::Result;
#[cfg(debug_assertions)]
use serde_json::json;

#[cfg(debug_assertions)]
const ONE_PORT_FLAG: &str = "--one-port";
#[cfg(not(debug_assertions))]
const DEBUG_ONLY: &str = "e2e-relay needs a debug build: only debug builds have the test relay";

#[cfg(debug_assertions)]
#[tokio::main]
async fn main() -> Result<()> {
    let relay = match env::args().any(|argument| argument == ONE_PORT_FLAG) {
        true => TestRelay::start_on_one_port().await?,
        false => TestRelay::start().await?,
    };
    println!(
        "{}",
        json!({
            "addr": relay.addr().to_string(),
            "udp_addr": relay.udp_addr().to_string(),
            "relay_url": relay.relay_url().as_str(),
            "root_pem": relay.root_pem(),
        })
    );
    future::pending::<()>().await;
    Ok(())
}

#[cfg(not(debug_assertions))]
fn main() -> ExitCode {
    eprintln!("{DEBUG_ONLY}");
    ExitCode::FAILURE
}
