//! A page's accessibility tree as text the agent reads, with a stable `@eN` ref on every control.
//! A ref names the same element across snapshots until the page navigates.

use std::collections::HashMap;

use serde_json::{Value, json};

const INTERACTIVE: &[&str] = &[
    "button",
    "link",
    "textbox",
    "searchbox",
    "combobox",
    "checkbox",
    "radio",
    "switch",
    "slider",
    "spinbutton",
    "menuitem",
    "menuitemcheckbox",
    "menuitemradio",
    "tab",
    "option",
    "treeitem",
    "listbox",
];
const STRUCTURE: &[&str] = &[
    "heading",
    "banner",
    "navigation",
    "main",
    "complementary",
    "contentinfo",
    "region",
    "form",
    "search",
    "dialog",
    "alert",
    "list",
    "listitem",
    "img",
];
const STATIC_TEXT: &str = "StaticText";
const MAX_TEXT_CHARS: usize = 200;
const INDENT: &str = "  ";
const REF_PREFIX: char = '@';
const REF_LETTER: char = 'e';

/// The refs of one document. A navigation starts a new one, so a ref from before it is stale.
#[derive(Default)]
pub(crate) struct Refs {
    by_ref: HashMap<String, i64>,
    by_node: HashMap<i64, String>,
    next: u64,
}

impl Refs {
    /// The DOM node behind `reference`, written `@e3` or `e3`.
    pub(crate) fn node(&self, reference: &str) -> Option<i64> {
        self.by_ref
            .get(reference.trim_start_matches(REF_PREFIX))
            .copied()
    }

    fn of(&mut self, node: i64) -> String {
        if let Some(reference) = self.by_node.get(&node) {
            return reference.clone();
        }
        self.next += 1;
        let reference = format!("{REF_LETTER}{}", self.next);
        self.by_node.insert(node, reference.clone());
        self.by_ref.insert(reference.clone(), node);
        reference
    }
}

/// Renders the nodes `Accessibility.getFullAXTree` returned, the root first.
pub(crate) fn render(nodes: &[Value], refs: &mut Refs) -> String {
    let by_id: HashMap<&str, &Value> = nodes
        .iter()
        .filter_map(|node| Some((node["nodeId"].as_str()?, node)))
        .collect();
    let mut lines = Vec::new();
    if let Some(root) = nodes.first() {
        walk(root, &by_id, 0, refs, &mut lines);
    }
    lines.join("\n")
}

fn walk(
    node: &Value,
    by_id: &HashMap<&str, &Value>,
    depth: usize,
    refs: &mut Refs,
    lines: &mut Vec<String>,
) {
    let role = node["role"]["value"].as_str().unwrap_or_default();
    let name = node["name"]["value"].as_str().unwrap_or_default().trim();
    let indent = INDENT.repeat(depth);
    let mut child_depth = depth;
    if !node["ignored"].as_bool().unwrap_or(false) {
        if INTERACTIVE.contains(&role)
            && let Some(backend) = node["backendDOMNodeId"].as_i64()
        {
            let reference = refs.of(backend);
            let value = node["value"]["value"]
                .as_str()
                .map(|value| format!(" value={}", json!(value)))
                .unwrap_or_default();
            lines.push(format!(
                "{indent}- {role} {} [ref={REF_PREFIX}{reference}]{value}",
                json!(name)
            ));
            return;
        }
        if STRUCTURE.contains(&role) {
            lines.push(format!("{indent}- {role} {}", json!(name)));
            child_depth += 1;
        } else if role == STATIC_TEXT && !name.is_empty() {
            let text: String = name.chars().take(MAX_TEXT_CHARS).collect();
            lines.push(format!("{indent}- text {}", json!(text)));
            return;
        }
    }
    for child in node["childIds"].as_array().into_iter().flatten() {
        if let Some(child) = child.as_str().and_then(|id| by_id.get(id)) {
            walk(child, by_id, child_depth, refs, lines);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BUTTON_NODE: i64 = 41;
    const LINK_NODE: i64 = 42;

    fn tree(button_name: &str) -> Vec<Value> {
        vec![
            json!({"nodeId": "1", "role": {"value": "RootWebArea"}, "name": {"value": "Lab"}, "childIds": ["2", "3", "4", "5"]}),
            json!({"nodeId": "2", "role": {"value": "heading"}, "name": {"value": "Title"}, "childIds": ["6"]}),
            json!({"nodeId": "3", "role": {"value": "button"}, "name": {"value": button_name}, "backendDOMNodeId": BUTTON_NODE}),
            json!({"nodeId": "4", "role": {"value": "link"}, "name": {"value": "Docs"}, "backendDOMNodeId": LINK_NODE}),
            json!({"nodeId": "5", "role": {"value": "generic"}, "ignored": true, "childIds": []}),
            json!({"nodeId": "6", "role": {"value": "StaticText"}, "name": {"value": "Title"}}),
        ]
    }

    #[test]
    fn controls_get_refs_and_structure_indents() {
        let mut refs = Refs::default();
        assert_eq!(
            render(&tree("Save"), &mut refs),
            "- heading \"Title\"\n  - text \"Title\"\n- button \"Save\" [ref=@e1]\n- link \"Docs\" [ref=@e2]"
        );
        assert_eq!(refs.node("@e1"), Some(BUTTON_NODE));
        assert_eq!(refs.node("e2"), Some(LINK_NODE));
    }

    #[test]
    fn a_ref_names_the_same_node_in_the_next_snapshot() {
        let mut refs = Refs::default();
        render(&tree("Save"), &mut refs);
        let second = render(&tree("Saved"), &mut refs);
        assert!(second.contains("button \"Saved\" [ref=@e1]"), "{second}");
    }

    #[test]
    fn an_unknown_ref_names_no_node() {
        assert_eq!(Refs::default().node("@e9"), None);
    }
}
