//! The schema presets this build ships, and the `presets` pins a manifest names.
//!
//! A preset is a schema-only graph file. Installing one materialises its records into the graph
//! and pins `{id, version}` in the manifest, so a file stays readable where its preset is not.

use std::fmt;
use std::sync::OnceLock;

use thiserror::Error;

use crate::document::{Document, Manifest};
use crate::field;
use crate::value::Value;

static PRESETS: [Preset; 3] = [
    Preset::new(
        "blank",
        "0.1.0",
        include_bytes!("../presets/blank-0.1.0.cgraph"),
    ),
    Preset::new(
        "research",
        "0.2.0",
        include_bytes!("../presets/research-0.2.0.cgraph"),
    ),
    Preset::new(
        "software",
        "0.1.0",
        include_bytes!("../presets/software-0.1.0.cgraph"),
    ),
];

/// One embedded preset: its canonical file and the document parsed from it on first use.
pub struct Preset {
    id: &'static str,
    version: &'static str,
    bytes: &'static [u8],
    document: OnceLock<Document>,
}

impl Preset {
    const fn new(id: &'static str, version: &'static str, bytes: &'static [u8]) -> Self {
        Self {
            id,
            version,
            bytes,
            document: OnceLock::new(),
        }
    }

    pub fn id(&self) -> &'static str {
        self.id
    }

    pub fn version(&self) -> &'static str {
        self.version
    }

    pub fn bytes(&self) -> &'static [u8] {
        self.bytes
    }

    pub fn document(&self) -> &Document {
        self.document.get_or_init(|| {
            Document::parse(self.bytes)
                .expect("embedded presets are canonical graph files")
                .document
        })
    }

    pub fn title(&self) -> &str {
        let title = self.document().manifest().field(field::TITLE);
        title.and_then(Value::as_str).unwrap_or(self.id)
    }
}

impl fmt::Debug for Preset {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}@{}", self.id, self.version)
    }
}

/// Every embedded preset, by id then version.
pub fn presets() -> &'static [Preset] {
    &PRESETS
}

pub fn preset(id: &str, version: &str) -> Option<&'static Preset> {
    PRESETS
        .iter()
        .find(|preset| preset.id == id && preset.version == version)
}

/// One entry of a manifest's `presets`, and the embedded preset it names when this build has it.
#[derive(Clone, Debug)]
pub struct Pin<'a> {
    pub id: &'a str,
    pub version: &'a str,
    pub preset: Option<&'static Preset>,
}

#[derive(Clone, Debug, Error, PartialEq)]
#[error("\"presets\" must be an array of {{\"id\", \"version\"}} string pairs")]
pub struct MalformedPins;

/// The manifest's pins in written order. A pin this build lacks has no `preset`: the file's
/// materialised schema stands in for it.
pub fn pins(manifest: &Manifest) -> Result<Vec<Pin<'_>>, MalformedPins> {
    let entries = match manifest.field(field::PRESETS) {
        None => return Ok(Vec::new()),
        Some(Value::Array(entries)) => entries,
        Some(_) => return Err(MalformedPins),
    };
    entries
        .iter()
        .map(|entry| {
            let Value::Object(entry) = entry else {
                return Err(MalformedPins);
            };
            let text = |name| entry.get(name).and_then(Value::as_str);
            match (text(field::ID), text(field::VERSION)) {
                (Some(id), Some(version)) if entry.len() == 2 => Ok(Pin {
                    id,
                    version,
                    preset: preset(id, version),
                }),
                _ => Err(MalformedPins),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;
    use crate::value::Fields;

    fn manifest(text: &str) -> Manifest {
        let document = format!("{text}\n");
        Document::parse(document.as_bytes())
            .unwrap()
            .document
            .manifest()
            .clone()
    }

    #[test]
    fn embedded_presets_parse_and_match_their_manifests() {
        let listed: Vec<(&str, &str, &str)> = presets()
            .iter()
            .map(|preset| (preset.id(), preset.version(), preset.title()))
            .collect();
        assert_eq!(
            listed,
            [
                ("blank", "0.1.0", "Blank"),
                ("research", "0.2.0", "Web research"),
                ("software", "0.1.0", "Software dependencies"),
            ]
        );
        for preset in presets() {
            let manifest = preset.document().manifest();
            assert_eq!(manifest.id(), Some(preset.id()));
            assert_eq!(
                manifest.field(field::VERSION).and_then(Value::as_str),
                Some(preset.version())
            );
            assert_eq!(preset.document().to_canonical(), preset.bytes());
        }
    }

    #[test]
    fn pins_resolve_what_this_build_ships() {
        let manifest = manifest(
            r#"{"cgraph":0,"presets":[{"id":"research","version":"0.2.0"},{"id":"research","version":"9.0.0"}]}"#,
        );
        let resolved: Vec<(&str, &str, bool)> = pins(&manifest)
            .unwrap()
            .iter()
            .map(|pin| (pin.id, pin.version, pin.preset.is_some()))
            .collect();
        assert_eq!(
            resolved,
            [("research", "0.2.0", true), ("research", "9.0.0", false)]
        );
        assert_eq!(
            pins(&Manifest::new(Fields::new()).unwrap()).unwrap().len(),
            0
        );
    }

    #[test_case(r#"{"cgraph":0,"presets":"research"}"# ; "not an array")]
    #[test_case(r#"{"cgraph":0,"presets":["research"]}"# ; "string entry")]
    #[test_case(r#"{"cgraph":0,"presets":[{"id":"research"}]}"# ; "missing version")]
    #[test_case(r#"{"cgraph":0,"presets":[{"id":"research","version":2}]}"# ; "numeric version")]
    #[test_case(r#"{"cgraph":0,"presets":[{"id":"research","version":"0.2.0","x":1}]}"# ; "extra key")]
    fn malformed_pins_are_refused(text: &str) {
        assert_eq!(pins(&manifest(text)).unwrap_err(), MalformedPins);
    }
}
