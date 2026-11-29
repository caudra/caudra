//! Engine settings that shape the compiled guest. `build.rs` precompiles the guest with them and
//! every runtime engine applies them, so each engine accepts the one build-time artifact.

use wasmtime::Config;

pub(crate) fn configure(config: &mut Config) -> &mut Config {
    config.consume_fuel(false).epoch_interruption(true)
}
