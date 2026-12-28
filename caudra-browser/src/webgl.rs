//! What renders WebGL in a running browser.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::cdp::Cdp;

const ANSWER_WITHIN: Duration = Duration::from_secs(2);
const ON_THE_GPU: &str = "enabled";
/// Chromium's word for WebGL that SwiftShader renders: pages do get it.
const ON_THE_CPU: &str = "unavailable_software";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WebglMode {
    Hardware,
    Software,
    Off,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Webgl {
    pub mode: WebglMode,
    /// The graphics driver as Chromium names it, `None` when nothing renders WebGL.
    pub renderer: Option<String>,
}

/// What renders WebGL now, since Chromium turns it off once its GPU process keeps crashing, or
/// `None` when the browser does not say in time.
pub(crate) async fn rendering(cdp: &Cdp) -> Option<Webgl> {
    let info = cdp
        .call_within("SystemInfo.getInfo", json!({}), None, ANSWER_WITHIN)
        .await
        .inspect_err(|error| tracing::debug!(%error, "the browser did not say what renders WebGL"))
        .ok()?;
    read(&info["gpu"])
}

fn read(gpu: &Value) -> Option<Webgl> {
    let mode = match gpu["featureStatus"]["webgl"].as_str()? {
        status if status.starts_with(ON_THE_GPU) => WebglMode::Hardware,
        ON_THE_CPU => WebglMode::Software,
        _ => WebglMode::Off,
    };
    let renderer = gpu["auxAttributes"]["glRenderer"]
        .as_str()
        .filter(|renderer| mode != WebglMode::Off && !renderer.is_empty())
        .map(str::to_owned);
    Some(Webgl { mode, renderer })
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};
    use test_case::test_case;

    use super::{Webgl, WebglMode, read};

    const NVIDIA: &str = "ANGLE (NVIDIA Corporation, NVIDIA GeForce RTX 4090/PCIe/SSE2, OpenGL ES 3.2 NVIDIA 620.70.10)";
    const SWIFTSHADER: &str = "ANGLE (Google, Vulkan 1.3.0 (SwiftShader Device (Subzero) (0x0000C0DE)), SwiftShader driver-5.0.0)";

    fn gpu(status: &str, renderer: &str) -> Value {
        json!({ "featureStatus": { "webgl": status }, "auxAttributes": { "glRenderer": renderer } })
    }

    #[test_case(gpu("enabled", NVIDIA), Some((WebglMode::Hardware, Some(NVIDIA))) ; "gpu")]
    #[test_case(gpu("enabled_readback", NVIDIA), Some((WebglMode::Hardware, Some(NVIDIA))) ; "gpu_read_back")]
    #[test_case(gpu("unavailable_software", SWIFTSHADER), Some((WebglMode::Software, Some(SWIFTSHADER))) ; "swiftshader")]
    #[test_case(gpu("disabled_off", ""), Some((WebglMode::Off, None)) ; "no_driver")]
    #[test_case(gpu("disabled_off", "Disabled"), Some((WebglMode::Off, None)) ; "turned_off")]
    #[test_case(json!({}), None ; "no_feature_status")]
    fn chromiums_answer_says_what_renders_webgl(
        gpu: Value,
        expected: Option<(WebglMode, Option<&str>)>,
    ) {
        let expected = expected.map(|(mode, renderer)| Webgl {
            mode,
            renderer: renderer.map(str::to_owned),
        });
        assert_eq!(read(&gpu), expected);
    }
}
