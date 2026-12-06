//! What a session registers as a hook: a fixed prompt with the header it fires on, or a
//! TypeScript handler stored inline whose own `meta` header declares its events. Either is named
//! by a digest over its exact data, so changing the text, the events or the limits makes another
//! hook that needs its own approval.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use workcell_js_runtime::{canonical_json, sha256_hex};

use crate::meta::{HookMeta, MetaError, invalid, meta_from, parse_meta};

/// Part of every digest, so a hook approved for one ABI is not taken for another.
pub const HOOK_ABI_VERSION: u32 = 1;
const PREAMBLE: &str = "caudra-hook/v1\n";
const REGISTRATION_PREAMBLE: &str = "caudra-hook-registration/v1\n";
const SPEC_JSON: &str = "a hook spec is plain JSON data";
const SPEC_PATH: &str = "hook";
pub const PROMPT_NEEDS_META: &str = "a prompt hook needs meta: its name, description and triggers";
pub const SOURCE_HAS_META: &str =
    "a source hook declares its meta in the source's `export const meta` header";
pub const BLANK_PROMPT: &str = "a prompt hook needs a prompt that is not blank";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HookKind {
    Prompt,
    Source,
}

/// The action a hook runs when one of its events fires.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "text", rename_all = "snake_case")]
pub enum HookAction {
    /// Fixed text the session receives as a message, with no isolate.
    Prompt(String),
    /// A TypeScript handler whose `meta` header declares its events, args and limits.
    Source(String),
}

/// A hook as the session registers and stores it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HookSpec {
    pub action: HookAction,
    /// A prompt hook's header, in the shape of a handler's `meta`; `None` for a source hook.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meta: Option<Value>,
}

impl HookKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Prompt => "prompt",
            Self::Source => "source",
        }
    }
}

impl HookAction {
    pub fn text(&self) -> &str {
        match self {
            Self::Prompt(text) | Self::Source(text) => text,
        }
    }

    pub const fn kind(&self) -> HookKind {
        match self {
            Self::Prompt(_) => HookKind::Prompt,
            Self::Source(_) => HookKind::Source,
        }
    }
}

impl HookSpec {
    pub fn source(source: impl Into<String>) -> Self {
        Self {
            action: HookAction::Source(source.into()),
            meta: None,
        }
    }

    pub fn to_json(&self) -> Value {
        serde_json::to_value(self).expect(SPEC_JSON)
    }

    /// SHA-256 over the ABI-tagged preamble and the spec's canonical JSON.
    pub fn digest(&self) -> String {
        sha256_hex(&[
            format!("{PREAMBLE}{HOOK_ABI_VERSION}\n").as_bytes(),
            canonical_json(&self.to_json()).as_bytes(),
        ])
    }

    /// The version of this spec armed with `args`: a digest over the spec's digest and the
    /// args' canonical JSON. Changing either makes another registration, which needs its own
    /// approval and leaves the firings of the old one without effect.
    pub fn registration(&self, args: &Value) -> String {
        sha256_hex(&[
            REGISTRATION_PREAMBLE.as_bytes(),
            self.digest().as_bytes(),
            b"\n",
            canonical_json(args).as_bytes(),
        ])
    }

    /// The validated header: a source's own, or the one a prompt registers beside its text.
    pub fn parse(&self) -> Result<HookMeta, MetaError> {
        match (&self.action, &self.meta) {
            (HookAction::Source(source), None) => parse_meta(source),
            (HookAction::Source(_), Some(_)) => Err(invalid(SPEC_PATH, SOURCE_HAS_META)),
            (HookAction::Prompt(text), _) if text.trim().is_empty() => {
                Err(invalid(SPEC_PATH, BLANK_PROMPT))
            }
            (HookAction::Prompt(_), Some(meta)) => meta_from(meta.clone()),
            (HookAction::Prompt(_), None) => Err(invalid(SPEC_PATH, PROMPT_NEEDS_META)),
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const TEXT: &str = "Run the tests.";
    const NAME: &str = "run-tests";

    fn prompt(text: &str) -> HookSpec {
        HookSpec {
            action: HookAction::Prompt(text.to_owned()),
            meta: Some(json!({
                "name": NAME,
                "description": "Run the tests when idle",
                "triggers": [{ "kind": "idle" }],
            })),
        }
    }

    #[test]
    fn the_digest_covers_the_kind_the_text_and_the_header() {
        let spec = prompt(TEXT);
        assert_eq!(spec.digest(), prompt(TEXT).digest());
        assert_ne!(spec.digest(), prompt(&format!("{TEXT} ")).digest());
        assert_ne!(spec.digest(), HookSpec::source(TEXT).digest());
        let mut other_header = prompt(TEXT);
        other_header.meta = Some(json!({ "name": NAME }));
        assert_ne!(spec.digest(), other_header.digest());
    }

    #[test]
    fn the_registration_covers_the_spec_and_the_args() {
        let spec = prompt(TEXT);
        let args = json!({ "branch": "main" });
        assert_eq!(spec.registration(&args), prompt(TEXT).registration(&args));
        assert_ne!(
            spec.registration(&args),
            spec.registration(&json!({ "branch": "dev" }))
        );
        assert_ne!(
            spec.registration(&args),
            prompt(&format!("{TEXT} ")).registration(&args)
        );
    }

    #[test]
    fn a_prompt_hook_reads_its_registered_header() {
        assert_eq!(prompt(TEXT).parse().unwrap().name, NAME);
    }

    #[test]
    fn a_prompt_hook_without_a_header_is_refused() {
        let spec = HookSpec {
            action: HookAction::Prompt(TEXT.to_owned()),
            meta: None,
        };
        assert_eq!(
            spec.parse().unwrap_err(),
            invalid(SPEC_PATH, PROMPT_NEEDS_META)
        );
    }

    #[test]
    fn a_blank_prompt_is_refused() {
        assert_eq!(
            prompt(" ").parse().unwrap_err(),
            invalid(SPEC_PATH, BLANK_PROMPT)
        );
    }

    #[test]
    fn a_source_hook_keeps_its_header_in_the_source() {
        let mut spec = HookSpec::source(TEXT);
        spec.meta = Some(json!({}));
        assert_eq!(
            spec.parse().unwrap_err(),
            invalid(SPEC_PATH, SOURCE_HAS_META)
        );
    }
}
