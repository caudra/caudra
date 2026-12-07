//! What a session registers as a hook: a fixed prompt or a TypeScript handler stored inline, with
//! the header that declares its events and limits beside it. A handler may instead open with its
//! own `export const meta` header. Either is named by a digest over its exact data, so changing
//! the text, the events or the limits makes another hook that needs its own approval.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use workcell_js_runtime::{canonical_json, sha256_hex};

use crate::host::DeliveryMode;
use crate::meta::{HookMeta, MetaError, invalid, meta_from, parse_meta, parse_script, within_size};

/// Part of every digest, so a hook approved for one ABI is not taken for another.
pub const HOOK_ABI_VERSION: u32 = 1;
/// Arming the hook `name` asks under the scope `hook:<name>`, which permission rules of the
/// `code` tool match.
pub const ARM_SCOPE_PREFIX: &str = "hook:";
const PREAMBLE: &str = "caudra-hook/v1\n";
const REGISTRATION_PREAMBLE: &str = "caudra-hook-registration/v1\n";
const SPEC_JSON: &str = "a hook spec is plain JSON data";
const SPEC_PATH: &str = "hook";
pub const PROMPT_NEEDS_META: &str = "a prompt hook needs meta: its name, description and triggers";
pub const BLANK_PROMPT: &str = "a prompt hook needs a prompt that is not blank";
pub const DELIVERY_NEEDS_PROMPT: &str =
    "only a prompt hook takes a delivery; a handler passes one to message()";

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
    /// A TypeScript handler: the body alone when the spec carries its header, or the body after
    /// its own `export const meta` header.
    Source(String),
}

/// A hook as the session registers and stores it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HookSpec {
    pub action: HookAction,
    /// How a prompt hook's message reaches the session; `settled` when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery: Option<DeliveryMode>,
    /// The header, in the shape of a handler's `meta`; `None` for a handler that opens with its
    /// own.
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
            delivery: None,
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
        registration_of(&self.digest(), args)
    }

    /// The validated header: the one registered beside the text, or a handler's own.
    pub fn parse(&self) -> Result<HookMeta, MetaError> {
        match (&self.action, &self.meta) {
            (HookAction::Prompt(text), _) if text.trim().is_empty() => {
                Err(invalid(SPEC_PATH, BLANK_PROMPT))
            }
            (HookAction::Source(_), _) if self.delivery.is_some() => {
                Err(invalid(SPEC_PATH, DELIVERY_NEEDS_PROMPT))
            }
            (HookAction::Source(source), None) => parse_meta(source),
            (_, Some(meta)) => meta_from(meta.clone()),
            (HookAction::Prompt(_), None) => Err(invalid(SPEC_PATH, PROMPT_NEEDS_META)),
        }
    }

    /// A source hook's header and the body that runs, with every line where the author wrote
    /// it; `None` for a prompt hook.
    pub fn handler(&self) -> Option<Result<(HookMeta, String), MetaError>> {
        let HookAction::Source(source) = &self.action else {
            return None;
        };
        Some(match &self.meta {
            Some(meta) => within_size(source)
                .and_then(|()| meta_from(meta.clone()))
                .map(|meta| (meta, source.clone())),
            None => parse_script(source),
        })
    }
}

/// [`HookSpec::registration`] of the spec whose digest is `digest`.
pub fn registration_of(digest: &str, args: &Value) -> String {
    sha256_hex(&[
        REGISTRATION_PREAMBLE.as_bytes(),
        digest.as_bytes(),
        b"\n",
        canonical_json(args).as_bytes(),
    ])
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
            delivery: None,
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
    fn the_digest_covers_the_delivery() {
        let guided = HookSpec {
            delivery: Some(DeliveryMode::Guide),
            ..prompt(TEXT)
        };
        assert_ne!(guided.digest(), prompt(TEXT).digest());
    }

    #[test]
    fn a_handler_with_a_delivery_is_refused() {
        let spec = HookSpec {
            delivery: Some(DeliveryMode::Guide),
            meta: prompt(TEXT).meta,
            ..HookSpec::source(TEXT)
        };
        assert_eq!(
            spec.parse().unwrap_err(),
            invalid(SPEC_PATH, DELIVERY_NEEDS_PROMPT)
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
            delivery: None,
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
    fn a_source_hook_registers_its_header_beside_the_body() {
        let mut spec = HookSpec::source(TEXT);
        spec.meta = prompt(TEXT).meta;
        let (meta, body) = spec.handler().unwrap().unwrap();
        assert_eq!(meta.name, NAME);
        assert_eq!(body, TEXT);
    }
}
