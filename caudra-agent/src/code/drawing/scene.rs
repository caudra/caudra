//! A drawing file as Excalidraw saves it, `{ type, version, source, elements, appState, files }`,
//! with every field kept in its order, and the reasons this build may read it but not write it.

use std::collections::{BTreeSet, HashSet};

use serde_json::{Map, Value, json};

use super::DrawingError;
use super::describe::{capped, quoted};
use super::element::{Element, Elements, End};

const FILE_TYPE: &str = "excalidraw";
const FILE_VERSION: u64 = 2;
const SOURCE: &str = "https://caudra.ai";
const ELEMENTS: &str = "elements";
const APP_STATE: &str = "appState";
/// The element types the pinned version restores; it drops any other type on open.
const KNOWN_TYPES: [&str; 14] = [
    "rectangle",
    "diamond",
    "ellipse",
    "text",
    "arrow",
    "line",
    "draw",
    "freedraw",
    "image",
    "frame",
    "magicframe",
    "iframe",
    "embeddable",
    "stickynote",
];
/// Binding fields of the schema 0.18.1 and older write, which the pinned version rewrites.
const OTHER_BINDING_FIELDS: [&str; 2] = ["focus", "gap"];
/// The app state keys a drawing may set; the editor keeps no others in a file.
const APP_STATE_KEYS: [&str; 4] = [
    "viewBackgroundColor",
    "gridSize",
    "gridStep",
    "gridModeEnabled",
];
const SEPARATOR: &str = "; ";
const NOT_TEXT: &str = "the file is not UTF-8 text";
/// The unknown element types a read-only reason names before it counts the rest.
const MAX_NAMED_TYPES: usize = 5;

#[derive(Clone, Debug, PartialEq)]
pub struct Scene {
    document: Map<String, Value>,
    pub(super) elements: Elements,
}

impl Scene {
    /// An empty drawing with the app state a new file in the editor has, and `app_state` over it.
    pub(super) fn new(app_state: Option<&Map<String, Value>>) -> Result<Self, DrawingError> {
        let mut state = json!({
            "gridSize": 20,
            "gridStep": 5,
            "gridModeEnabled": false,
            "viewBackgroundColor": "#ffffff",
            "lockedMultiSelections": {},
        });
        for (key, value) in app_state.into_iter().flatten() {
            if !APP_STATE_KEYS.contains(&key.as_str()) {
                return Err(DrawingError::Props(format!(
                    "appState takes only {}, not {key}",
                    APP_STATE_KEYS.join(", ")
                )));
            }
            state[key] = value.clone();
        }
        let document = [
            ("type", Value::from(FILE_TYPE)),
            ("version", Value::from(FILE_VERSION)),
            ("source", Value::from(SOURCE)),
            (ELEMENTS, Value::Array(Vec::new())),
            (APP_STATE, state),
            ("files", Value::Object(Map::new())),
        ]
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value))
        .collect();
        Ok(Self {
            document,
            elements: Elements::default(),
        })
    }

    /// The drawing a file's bytes hold.
    pub fn load(bytes: &[u8]) -> Result<Self, DrawingError> {
        let text = str::from_utf8(bytes).map_err(|_| DrawingError::Invalid(NOT_TEXT.to_owned()))?;
        Self::parse(text)
    }

    pub fn parse(text: &str) -> Result<Self, DrawingError> {
        let invalid = |problem: &str| DrawingError::Invalid(problem.to_owned());
        let Value::Object(mut document) =
            serde_json::from_str(text).map_err(|error| invalid(&error.to_string()))?
        else {
            return Err(invalid("the file is not a JSON object"));
        };
        if document.get("type").and_then(Value::as_str) != Some(FILE_TYPE) {
            return Err(invalid("its type is not \"excalidraw\""));
        }
        let Some(Value::Array(list)) = document.get_mut(ELEMENTS).map(Value::take) else {
            return Err(invalid("it has no elements list"));
        };
        let list = list
            .into_iter()
            .map(|element| match element {
                Value::Object(map) => Ok(Element::from_map(map)),
                _ => Err(invalid("an element is not a JSON object")),
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self {
            document,
            elements: Elements::new(list),
        })
    }

    /// The file as the editor saves it: JSON indented by two spaces.
    pub fn to_json(&self) -> String {
        let mut document = self.document.clone();
        document.insert(
            ELEMENTS.to_owned(),
            Value::Array(
                self.elements
                    .list()
                    .iter()
                    .map(|element| Value::Object(element.as_map().clone()))
                    .collect(),
            ),
        );
        format!("{:#}", Value::Object(document))
    }

    pub(super) fn elements(&self) -> &Elements {
        &self.elements
    }

    /// Why this build must not write the drawing back, when it must not: a format version it does
    /// not write, element types or a binding schema the pinned editor would change on open, or
    /// elements it could not address.
    pub fn read_only(&self) -> Option<String> {
        let mut reasons = Vec::new();
        let version = self.document.get("version").and_then(Value::as_u64);
        if version != Some(FILE_VERSION) {
            reasons.push(format!(
                "it is format version {}, and this build writes only version {FILE_VERSION}",
                self.document
                    .get("version")
                    .map_or_else(|| "none".to_owned(), |version| capped(&version.to_string()))
            ));
        }
        let list = self.elements.list();
        let unknown: BTreeSet<&str> = list
            .iter()
            .map(Element::kind)
            .filter(|kind| !KNOWN_TYPES.contains(kind))
            .collect();
        if !unknown.is_empty() {
            let mut named: Vec<String> = unknown
                .iter()
                .take(MAX_NAMED_TYPES)
                .map(|kind| quoted(kind))
                .collect();
            if unknown.len() > MAX_NAMED_TYPES {
                named.push(format!("and {} more", unknown.len() - MAX_NAMED_TYPES));
            }
            reasons.push(format!(
                "it holds element types this build does not know: {}",
                named.join(", ")
            ));
        }
        let other_schema = list.iter().any(|element| {
            End::BOTH.into_iter().any(|end| {
                element
                    .get(end.binding_key())
                    .and_then(Value::as_object)
                    .is_some_and(|binding| {
                        OTHER_BINDING_FIELDS
                            .iter()
                            .any(|field| binding.contains_key(*field))
                    })
            })
        });
        if other_schema {
            reasons
                .push("its arrow bindings use the schema of another Excalidraw version".to_owned());
        }
        let mut ids = HashSet::new();
        if !list.iter().all(|element| {
            element
                .str("id")
                .is_some_and(|id| !id.is_empty() && ids.insert(id))
        }) {
            reasons.push("some of its elements have no id or share one".to_owned());
        }
        (!reasons.is_empty()).then(|| reasons.join(SEPARATOR))
    }

    pub(super) fn writable(&self) -> Result<(), DrawingError> {
        match self.read_only() {
            Some(reason) => Err(DrawingError::ReadOnly(reason)),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    fn drawing(version: Value, element: Value) -> String {
        json!({ "type": "excalidraw", "version": version, "source": "test", "elements": [element], "appState": {}, "files": {} })
            .to_string()
    }

    const RECTANGLE: &str = r#"{"id": "r", "type": "rectangle"}"#;

    #[test_case(json!(2), RECTANGLE, None; "current")]
    #[test_case(json!(3), RECTANGLE, Some("format version 3"); "newer_version")]
    #[test_case(json!(2), r#"{"id": "s", "type": "spline"}"#, Some(r#"types this build does not know: "spline""#); "unknown_type")]
    #[test_case(
        json!(2),
        r#"{"id": "a", "type": "arrow", "startBinding": {"elementId": "r", "focus": 0, "gap": 1}}"#,
        Some("schema of another Excalidraw version");
        "older_bindings"
    )]
    #[test_case(json!(2), r#"{"type": "rectangle"}"#, Some("no id"); "no_id")]
    fn drawings_are_read_only_for_what_this_build_cannot_write(
        version: Value,
        element: &str,
        expected: Option<&str>,
    ) {
        let element: Value = serde_json::from_str(element).expect("the element is JSON");
        let reason = Scene::parse(&drawing(version, element))
            .expect("the drawing parses")
            .read_only();
        match expected {
            None => assert_eq!(reason, None),
            Some(fragment) => assert!(
                reason
                    .as_deref()
                    .is_some_and(|reason| reason.contains(fragment)),
                "{reason:?} does not say {fragment:?}"
            ),
        }
    }

    #[test]
    fn a_read_only_reason_names_a_few_unknown_types_and_counts_the_rest() {
        let elements: Vec<Value> = (0..MAX_NAMED_TYPES + 2)
            .map(|index| json!({ "id": index.to_string(), "type": format!("kind{index}") }))
            .collect();
        let text = json!({ "type": "excalidraw", "version": FILE_VERSION, "elements": elements });
        let reason = Scene::parse(&text.to_string())
            .expect("the drawing parses")
            .read_only()
            .expect("unknown types make it read-only");
        assert!(reason.ends_with(", and 2 more"), "{reason}");
    }

    #[test_case("[]"; "not_an_object")]
    #[test_case(r#"{"type": "excalidrawlib", "elements": []}"#; "library")]
    #[test_case(r#"{"type": "excalidraw"}"#; "no_elements")]
    #[test_case(r#"{"type": "excalidraw", "elements": [1]}"#; "element_not_an_object")]
    fn files_that_are_not_drawings_are_refused(text: &str) {
        assert!(matches!(Scene::parse(text), Err(DrawingError::Invalid(_))));
    }

    #[test]
    fn a_drawing_round_trips_byte_for_byte() {
        let text = include_str!("testdata/excalidraw-com.excalidraw");
        let scene = Scene::parse(text).expect("the fixture parses");
        assert_eq!(scene.to_json(), text.trim_end());
    }

    #[test]
    fn app_state_takes_only_what_a_file_keeps() {
        let state = json!({ "theme": "dark" });
        assert!(matches!(
            Scene::new(state.as_object()),
            Err(DrawingError::Props(_))
        ));
    }
}
