#![doc = "Modified by Caudra to select AWS-LC per rustls configuration."]
//! TLS interception: inline MITM for the smoltcp networking stack.
//!
//! All TCP connections terminate at smoltcp. For intercepted ports, the proxy
//! task does TLS MITM by terminating the guest's TLS with a generated
//! per-domain certificate and re-originating a TLS connection to the real
//! server.

pub(crate) mod ca;
pub(crate) mod certgen;
pub(crate) mod host_cas;
pub(crate) mod proxy;
pub(crate) mod sni;
pub mod state;

use std::sync::Arc;

use rustls::crypto::aws_lc_rs;
use rustls::{ClientConfig, ConfigBuilder, Error, ServerConfig, WantsVerifier};

pub(crate) fn client_builder() -> Result<ConfigBuilder<ClientConfig, WantsVerifier>, Error> {
    ClientConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()
}

pub(crate) fn server_builder() -> Result<ConfigBuilder<ServerConfig, WantsVerifier>, Error> {
    ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()
}
