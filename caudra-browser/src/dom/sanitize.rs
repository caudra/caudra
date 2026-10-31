//! The server-side boundary for rrweb events out of an untrusted page. Each event is rebuilt from
//! an allow-list of rrweb's fields, nodes and attributes off the allow-lists are dropped, and every
//! URL the copy could fetch becomes a capability URL or goes.

use std::collections::HashMap;
use std::sync::Arc;

use serde_json::{Map, Value, json};
use url::Url;

use super::css;
use super::resources::{ResourceTable, same_document};

const DOM_CONTENT_LOADED: u64 = 0;
const LOAD: u64 = 1;
pub(super) const FULL_SNAPSHOT: u64 = 2;
const INCREMENTAL: u64 = 3;
const META: u64 = 4;
const CUSTOM: u64 = 5;

const MUTATION: u64 = 0;
const SCROLL: u64 = 3;
const VIEWPORT_RESIZE: u64 = 4;
const INPUT: u64 = 5;
const MEDIA_INTERACTION: u64 = 7;
const STYLE_SHEET_RULE: u64 = 8;
const FONT: u64 = 10;
const STYLE_DECLARATION: u64 = 13;
const SELECTION: u64 = 14;
const ADOPTED_STYLE_SHEET: u64 = 15;
const CUSTOM_ELEMENT: u64 = 16;
/// Sources the copy replays as rrweb records them, all data and no markup.
const PLAIN_SOURCES: &[u64] = &[
    SCROLL,
    VIEWPORT_RESIZE,
    INPUT,
    MEDIA_INTERACTION,
    SELECTION,
    CUSTOM_ELEMENT,
];

const DOCUMENT: u64 = 0;
const DOCUMENT_TYPE: u64 = 1;
const ELEMENT: u64 = 2;
const TEXT: u64 = 3;
const CDATA: u64 = 4;
const COMMENT: u64 = 5;

const CUSTOM_TAGS: &[&str] = &["focus", "blur", "caret", "toplayer"];
const ALLOWED_ELEMENTS: &[&str] = &[
    "html",
    "head",
    "body",
    "title",
    "style",
    "link",
    "meta",
    "div",
    "span",
    "p",
    "a",
    "abbr",
    "address",
    "article",
    "aside",
    "b",
    "bdi",
    "bdo",
    "blockquote",
    "br",
    "button",
    "caption",
    "cite",
    "code",
    "col",
    "colgroup",
    "data",
    "datalist",
    "dd",
    "del",
    "details",
    "dfn",
    "dialog",
    "dl",
    "dt",
    "em",
    "fieldset",
    "figcaption",
    "figure",
    "footer",
    "form",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "header",
    "hgroup",
    "hr",
    "i",
    "img",
    "input",
    "ins",
    "kbd",
    "label",
    "legend",
    "li",
    "main",
    "mark",
    "menu",
    "meter",
    "nav",
    "ol",
    "optgroup",
    "option",
    "output",
    "picture",
    "pre",
    "progress",
    "q",
    "rp",
    "rt",
    "ruby",
    "s",
    "samp",
    "search",
    "section",
    "select",
    "selectedcontent",
    "slot",
    "small",
    "source",
    "strong",
    "sub",
    "summary",
    "sup",
    "table",
    "tbody",
    "td",
    "template",
    "textarea",
    "tfoot",
    "th",
    "thead",
    "time",
    "tr",
    "track",
    "u",
    "ul",
    "var",
    "wbr",
    "canvas",
    "video",
    "audio",
    "iframe",
    "noscript",
    "center",
    "font",
    "big",
    "strike",
    "tt",
    "nobr",
    "marquee",
    "area",
    "map",
    "svg",
    "g",
    "path",
    "rect",
    "circle",
    "ellipse",
    "line",
    "polyline",
    "polygon",
    "text",
    "tspan",
    "textpath",
    "defs",
    "use",
    "symbol",
    "lineargradient",
    "radialgradient",
    "stop",
    "clippath",
    "mask",
    "pattern",
    "filter",
    "image",
    "marker",
    "desc",
    "switch",
    "foreignobject",
    "view",
    "feblend",
    "fecolormatrix",
    "fecomponenttransfer",
    "fecomposite",
    "feconvolvematrix",
    "fediffuselighting",
    "fedisplacementmap",
    "fedistantlight",
    "fedropshadow",
    "feflood",
    "fefunca",
    "fefuncb",
    "fefuncg",
    "fefuncr",
    "fegaussianblur",
    "feimage",
    "femerge",
    "femergenode",
    "femorphology",
    "feoffset",
    "fepointlight",
    "fespecularlighting",
    "fespotlight",
    "fetile",
    "feturbulence",
    "math",
    "mi",
    "mn",
    "mo",
    "ms",
    "mtext",
    "mrow",
    "msup",
    "msub",
    "msubsup",
    "mfrac",
    "msqrt",
    "mroot",
    "mtable",
    "mtr",
    "mtd",
    "mspace",
    "mpadded",
    "mstyle",
    "semantics",
    "annotation",
];
const DROPPED_ATTRIBUTES: &[&str] = &[
    "srcdoc",
    "action",
    "formaction",
    HTTP_EQUIV,
    "nonce",
    "integrity",
    "autofocus",
    "ping",
    "target",
    "download",
    "manifest",
    "codebase",
    "archive",
    "classid",
    "dynsrc",
    "lowsrc",
    "attributionsrc",
    "popovertarget",
    "commandfor",
    "command",
    "cite",
    "longdesc",
    "data",
    "base",
];
/// Attributes whose value the copy fetches.
const RESOURCE_ATTRIBUTES: &[&str] = &["src", "rr_src", "poster", "background"];
const HREF_ATTRIBUTES: &[&str] = &["href", "xlink:href"];
/// Elements whose `href` the copy fetches. Other SVG elements may only point into the document.
const RESOURCE_HREF_ELEMENTS: &[&str] = &["link", "image", "feimage"];
const LINK_ELEMENTS: &[&str] = &["a", "area"];
const LINK_SCHEMES: &[&str] = &["http", "https", "mailto", "tel"];
/// Presentation attributes that hold CSS, where a `url()` fetches.
const CSS_ATTRIBUTES: &[&str] = &[
    "fill",
    "stroke",
    "filter",
    "mask",
    "clip-path",
    "marker-start",
    "marker-mid",
    "marker-end",
    "cursor",
];
const SAFE_LINK_RELS: &[&str] = &["stylesheet", "icon", "shortcut icon", "apple-touch-icon"];
const SCRIPT_SCHEMES: &[&str] = &["javascript:", "vbscript:"];
/// Characters of a URL that [`SCRIPT_SCHEMES`] are looked for in, past the longest of them.
const SCHEME_SCAN: usize = 16;
const STYLE: &str = "style";
const STYLE_TEXT: &str = "#style-text";
const TEXT_TAG: &str = "#text";
const ROOT: &str = "#document";
const CSS_TEXT: &str = "_cssText";
const UNKNOWN_PARENT: &str = "div";
const IFRAME: &str = "iframe";
const META_TAG: &str = "meta";
const LINK_TAG: &str = "link";
const HTTP_EQUIV: &str = "http-equiv";
const REL: &str = "rel";

/// One viewer's sanitizer: the page each document's URLs resolve against, and the tag of every
/// node it let through, so later mutations of a node follow its element's rules.
pub(crate) struct Sanitizer {
    table: Arc<ResourceTable>,
    page: Option<Url>,
    tags: HashMap<i64, String>,
}

fn is_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || matches!(first, b'_' | b':'))
        && bytes
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b':' | b'.' | b'-'))
}

fn is_custom_element(tag: &str) -> bool {
    let mut bytes = tag.bytes();
    bytes.next().is_some_and(|first| first.is_ascii_lowercase())
        && tag.contains('-')
        && bytes.all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

/// `value` as a browser reads a URL's scheme: control characters and spaces ignored, any case.
fn scripted(value: &str) -> bool {
    let squeezed = value
        .chars()
        .filter(|character| !character.is_control() && !character.is_whitespace())
        .take(SCHEME_SCAN)
        .collect::<String>()
        .to_ascii_lowercase();
    SCRIPT_SCHEMES
        .iter()
        .any(|scheme| squeezed.starts_with(scheme))
}

fn safe_rel(rel: &str) -> bool {
    SAFE_LINK_RELS.contains(&rel.trim().to_ascii_lowercase().as_str())
}

fn copy_fields(from: &Value, to: &mut Map<String, Value>, fields: &[&str]) {
    for field in fields {
        if let Some(value) = from.get(*field) {
            to.insert((*field).to_owned(), value.clone());
        }
    }
}

impl Sanitizer {
    pub(crate) fn new(table: Arc<ResourceTable>) -> Self {
        Self {
            table,
            page: None,
            tags: HashMap::new(),
        }
    }

    /// The events of one batch that may reach the copy, sanitized.
    pub(crate) fn events(&mut self, events: Vec<Value>) -> Vec<Value> {
        events
            .into_iter()
            .filter_map(|event| self.event(&event))
            .collect()
    }

    fn event(&mut self, event: &Value) -> Option<Value> {
        let kind = event["type"].as_u64()?;
        let timestamp = event["timestamp"].as_f64()?;
        let data = match kind {
            DOM_CONTENT_LOADED | LOAD => json!({}),
            META => {
                let data = &event["data"];
                let href = data["href"].as_str().unwrap_or_default();
                self.page = Url::parse(href).ok();
                self.tags.clear();
                json!({ "href": href, "width": data["width"].as_f64().unwrap_or_default(), "height": data["height"].as_f64().unwrap_or_default() })
            }
            FULL_SNAPSHOT => {
                let data = &event["data"];
                let node = self.node(&data["node"], ROOT)?;
                let offset = &data["initialOffset"];
                json!({ "node": node, "initialOffset": { "top": offset["top"].as_f64().unwrap_or_default(), "left": offset["left"].as_f64().unwrap_or_default() } })
            }
            INCREMENTAL => self.incremental(&event["data"])?,
            CUSTOM => {
                let tag = event["data"]["tag"].as_str()?;
                CUSTOM_TAGS.contains(&tag).then_some(())?;
                json!({ "tag": tag, "payload": event["data"]["payload"] })
            }
            _ => return None,
        };
        Some(json!({ "type": kind, "timestamp": timestamp, "data": data }))
    }

    fn css(&self, text: &str) -> String {
        css::rewrite(text, &mut |raw: &str| self.resource(raw))
    }

    fn resource(&self, raw: &str) -> Option<String> {
        let page = self.page.as_ref();
        self.table.rewrite_url(raw, page, page)
    }

    /// A link the copy shows but never follows: a click on it reaches the page as a click.
    fn link(&self, raw: &str) -> Option<String> {
        let raw = raw.trim();
        if raw.starts_with('#') {
            return Some(raw.to_owned());
        }
        let url = match &self.page {
            Some(page) => page.join(raw),
            None => Url::parse(raw),
        }
        .ok()?;
        LINK_SCHEMES
            .contains(&url.scheme())
            .then(|| same_document(&url, self.page.as_ref()).unwrap_or_else(|| url.into()))
    }

    fn srcset(&self, value: &str) -> String {
        candidates(value)
            .into_iter()
            .filter_map(|(url, descriptor)| {
                let clean = self.resource(url)?;
                Some(match descriptor.is_empty() {
                    true => clean,
                    false => format!("{clean} {descriptor}"),
                })
            })
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// What attribute `name` of a `tag` element may be: `None` drops it, and a `null` value, a
    /// removal in a mutation, stays.
    fn attribute(&self, tag: &str, name: &str, value: &Value) -> Option<Value> {
        let lower = name.to_ascii_lowercase();
        if !is_name(name) || lower.starts_with("on") || DROPPED_ATTRIBUTES.contains(&lower.as_str())
        {
            return None;
        }
        if value.is_null() {
            return Some(Value::Null);
        }
        if lower == STYLE {
            return Some(match value {
                Value::Object(properties) => Value::Object(self.style_object(properties)),
                value => Value::String(self.css(value.as_str().unwrap_or_default())),
            });
        }
        let text = match value {
            Value::String(text) => text.as_str(),
            Value::Bool(_) | Value::Number(_) => return Some(value.clone()),
            _ => return None,
        };
        let clean = match lower.as_str() {
            "_csstext" => Some(self.css(text)),
            "srcset" | "imagesrcset" => Some(self.srcset(text)),
            "rr_dataurl" => Url::parse(text)
                .ok()
                .filter(|url| url.scheme() == "data")
                .and_then(|_| self.resource(text)),
            "src" | "rr_src" if tag == IFRAME => None,
            REL if tag == LINK_TAG && !safe_rel(text) => None,
            name if HREF_ATTRIBUTES.contains(&name) => match tag {
                tag if LINK_ELEMENTS.contains(&tag) => self.link(text),
                tag if RESOURCE_HREF_ELEMENTS.contains(&tag) => self.resource(text),
                _ => self.resource(text).filter(|url| url.starts_with('#')),
            },
            name if RESOURCE_ATTRIBUTES.contains(&name) => self.resource(text),
            _ if scripted(text) => None,
            "values" | "to" | "from" if text.to_ascii_lowercase().contains("script:") => None,
            name if CSS_ATTRIBUTES.contains(&name) => Some(self.css(text)),
            _ => Some(text.to_owned()),
        };
        clean.map(Value::String)
    }

    fn style_object(&self, properties: &Map<String, Value>) -> Map<String, Value> {
        properties
            .iter()
            .map(|(property, value)| {
                let clean = match value {
                    Value::String(text) => Value::String(self.css(text)),
                    Value::Array(pair) => json!([
                        self.css(pair.first().and_then(Value::as_str).unwrap_or_default()),
                        pair.get(1).cloned().unwrap_or_default()
                    ]),
                    _ => Value::Bool(false),
                };
                (self.css(property), clean)
            })
            .collect()
    }

    fn attributes(&self, tag: &str, attributes: &Value) -> Map<String, Value> {
        attributes
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(name, value)| Some((name.clone(), self.attribute(tag, name, value)?)))
            .collect()
    }

    fn element_allowed(&self, tag: &str, node: &Value) -> bool {
        let attributes = &node["attributes"];
        match tag {
            META_TAG => attributes.as_object().is_none_or(|attributes| {
                !attributes
                    .keys()
                    .any(|name| name.eq_ignore_ascii_case(HTTP_EQUIV))
            }),
            LINK_TAG => {
                attributes.get(CSS_TEXT).is_some()
                    || safe_rel(attributes[REL].as_str().unwrap_or_default())
            }
            tag => ALLOWED_ELEMENTS.contains(&tag) || is_custom_element(tag),
        }
    }

    fn node(&mut self, node: &Value, parent: &str) -> Option<Value> {
        let id = node["id"].as_i64()?;
        let mut clean = Map::new();
        clean.insert("type".to_owned(), node["type"].clone());
        clean.insert("id".to_owned(), json!(id));
        copy_fields(node, &mut clean, &["rootId", "isShadow"]);
        match node["type"].as_u64()? {
            DOCUMENT => {
                self.tags.insert(id, ROOT.to_owned());
                copy_fields(node, &mut clean, &["compatMode"]);
                clean.insert(
                    "childNodes".to_owned(),
                    Value::Array(self.children(node, ROOT)),
                );
            }
            DOCUMENT_TYPE => {
                let name = node["name"]
                    .as_str()
                    .filter(|name| is_name(name))
                    .unwrap_or("html");
                clean.insert("name".to_owned(), json!(name));
                clean.insert("publicId".to_owned(), json!(""));
                clean.insert("systemId".to_owned(), json!(""));
            }
            ELEMENT => {
                let tag = node["tagName"].as_str()?.to_ascii_lowercase();
                if !self.element_allowed(&tag, node) {
                    return None;
                }
                self.tags.insert(id, tag.clone());
                copy_fields(
                    node,
                    &mut clean,
                    &["tagName", "isSVG", "needBlock", "isShadowHost", "isCustom"],
                );
                clean.insert(
                    "attributes".to_owned(),
                    Value::Object(self.attributes(&tag, &node["attributes"])),
                );
                clean.insert(
                    "childNodes".to_owned(),
                    Value::Array(self.children(node, &tag)),
                );
            }
            TEXT => {
                let style = parent == STYLE || node["isStyle"].as_bool() == Some(true);
                let text = node["textContent"].as_str().unwrap_or_default();
                self.tags
                    .insert(id, if style { STYLE_TEXT } else { TEXT_TAG }.to_owned());
                let text = match style {
                    true => self.css(text),
                    false => text.to_owned(),
                };
                clean.insert("textContent".to_owned(), json!(text));
                copy_fields(node, &mut clean, &["isStyle"]);
            }
            CDATA | COMMENT => {
                clean.insert("textContent".to_owned(), json!(""));
            }
            _ => return None,
        }
        Some(Value::Object(clean))
    }

    fn children(&mut self, node: &Value, tag: &str) -> Vec<Value> {
        node["childNodes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|child| self.node(child, tag))
            .collect()
    }

    fn tag(&self, id: &Value) -> &str {
        id.as_i64()
            .and_then(|id| self.tags.get(&id))
            .map_or(UNKNOWN_PARENT, String::as_str)
    }

    fn incremental(&mut self, data: &Value) -> Option<Value> {
        let source = data["source"].as_u64()?;
        let mut data = data.clone();
        match source {
            MUTATION => return Some(self.mutation(&data)),
            source if PLAIN_SOURCES.contains(&source) => {}
            STYLE_SHEET_RULE => {
                for add in data["adds"].as_array_mut().into_iter().flatten() {
                    add["rule"] = json!(self.css(add["rule"].as_str().unwrap_or_default()));
                }
                for field in ["replace", "replaceSync"] {
                    if let Some(text) = data[field].as_str() {
                        data[field] = json!(self.css(text));
                    }
                }
            }
            STYLE_DECLARATION => {
                if let Some(value) = data["set"]["value"].as_str() {
                    data["set"]["value"] = json!(self.css(value));
                }
                for field in ["set", "remove"] {
                    if let Some(property) = data[field]["property"].as_str() {
                        data[field]["property"] = json!(self.css(property));
                    }
                }
            }
            ADOPTED_STYLE_SHEET => {
                for style in data["styles"].as_array_mut().into_iter().flatten() {
                    for rule in style["rules"].as_array_mut().into_iter().flatten() {
                        rule["rule"] = json!(self.css(rule["rule"].as_str().unwrap_or_default()));
                    }
                }
            }
            FONT => {
                if data["buffer"].as_bool() != Some(true) {
                    let source = data["fontSource"].as_str().unwrap_or_default();
                    data["fontSource"] = json!(self.css(source));
                }
            }
            _ => return None,
        }
        Some(data)
    }

    /// rrweb folds a `<style>`'s text into `_cssText` without numbering the text node, so a later
    /// swap of that text, as Vite's CSS hot reload does, arrives as an add the replayer drops.
    /// It goes to the copy as a `_cssText` change instead, which the replayer applies.
    fn mutation(&mut self, data: &Value) -> Value {
        let mut attributes: Vec<Value> = data["attributes"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|change| {
                let tag = self.tag(&change["id"]).to_owned();
                json!({ "id": change["id"], "attributes": self.attributes(&tag, &change["attributes"]) })
            })
            .collect();
        let mut adds = Vec::new();
        for add in data["adds"].as_array().into_iter().flatten() {
            let parent = self.tag(&add["parentId"]).to_owned();
            let node = &add["node"];
            if parent == STYLE && node["type"].as_u64() == Some(TEXT) {
                if let Some(id) = node["id"].as_i64() {
                    self.tags.insert(id, STYLE_TEXT.to_owned());
                }
                let text = node["textContent"].as_str().unwrap_or_default();
                attributes.push(
                    json!({ "id": add["parentId"], "attributes": { CSS_TEXT: self.css(text) } }),
                );
                continue;
            }
            if let Some(node) = self.node(node, &parent) {
                let mut clean = Map::new();
                copy_fields(add, &mut clean, &["parentId", "nextId", "previousId"]);
                clean.insert("node".to_owned(), node);
                adds.push(Value::Object(clean));
            }
        }
        let texts: Vec<Value> = data["texts"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|text| {
                let value = text["value"].as_str().unwrap_or_default();
                let value = match self.tag(&text["id"]) == STYLE_TEXT {
                    true => self.css(value),
                    false => value.to_owned(),
                };
                json!({ "id": text["id"], "value": value })
            })
            .collect();
        let removes = data["removes"].as_array().cloned().unwrap_or_default();
        for removed in &removes {
            if let Some(id) = removed["id"].as_i64() {
                self.tags.remove(&id);
            }
        }
        let mut clean = json!({ "source": MUTATION, "texts": texts, "attributes": attributes, "removes": removes, "adds": adds });
        if data["isAttachIframe"].as_bool() == Some(true) {
            clean["isAttachIframe"] = json!(true);
        }
        clean
    }
}

/// A `srcset`'s candidates as URL and descriptor, split the way a browser splits them, so a
/// comma inside a `data:` URL stays in it.
fn candidates(value: &str) -> Vec<(&str, &str)> {
    let mut found = Vec::new();
    let mut rest = value;
    loop {
        rest = rest.trim_start_matches(|character: char| {
            character.is_ascii_whitespace() || character == ','
        });
        if rest.is_empty() {
            return found;
        }
        let end = rest
            .find(|character: char| character.is_ascii_whitespace())
            .unwrap_or(rest.len());
        let url = &rest[..end];
        rest = &rest[end..];
        if let Some(trimmed) = url.strip_suffix(',') {
            found.push((trimmed.trim_end_matches(','), ""));
            continue;
        }
        let descriptor_end = rest.find(',').unwrap_or(rest.len());
        found.push((url, rest[..descriptor_end].trim()));
        rest = &rest[descriptor_end..];
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    const PAGE: &str = "http://a.test/page";
    const RESOURCES: &str = "/res/cap/";
    const FIRST_RESOURCE: &str = "/res/cap/0";
    const BODY: i64 = 3;
    const CHILD: i64 = 10;
    const ADDED: i64 = 30;
    const EVIL: &str = "http://evil.test/";

    fn sanitizer() -> Sanitizer {
        Sanitizer::new(Arc::new(ResourceTable::new(RESOURCES.to_owned())))
    }

    fn parent(tag: &str, attributes: Value, children: Vec<Value>) -> Value {
        json!({ "type": ELEMENT, "id": CHILD, "tagName": tag, "attributes": attributes, "childNodes": children })
    }

    fn el(tag: &str, attributes: Value) -> Value {
        parent(tag, attributes, Vec::new())
    }

    fn text(content: &str) -> Value {
        json!({ "type": TEXT, "id": ADDED, "textContent": content })
    }

    fn snapshot(child: Value) -> Vec<Value> {
        vec![
            json!({ "type": META, "timestamp": 1, "data": { "href": PAGE, "width": 800, "height": 600 } }),
            json!({ "type": FULL_SNAPSHOT, "timestamp": 2, "data": { "initialOffset": { "top": 0, "left": 0 }, "node": {
                "type": DOCUMENT, "id": 1, "childNodes": [{ "type": ELEMENT, "id": 2, "tagName": "html", "attributes": {}, "childNodes": [
                    { "type": ELEMENT, "id": BODY, "tagName": "body", "attributes": {}, "childNodes": [child] },
                ] }],
            } } }),
        ]
    }

    fn copied(child: Value) -> String {
        serde_json::to_string(&sanitizer().events(snapshot(child))).unwrap()
    }

    fn mutated(child: Value, mutation: Value) -> String {
        let mut sanitizer = sanitizer();
        sanitizer.events(snapshot(child));
        let mutation = json!({ "type": INCREMENTAL, "timestamp": 3, "data": mutation });
        serde_json::to_string(&sanitizer.events(vec![mutation])).unwrap()
    }

    fn set_attributes(attributes: Value) -> Value {
        json!({ "source": MUTATION, "texts": [], "removes": [], "adds": [], "attributes": [{ "id": CHILD, "attributes": attributes }] })
    }

    fn add(parent: i64, node: Value) -> Value {
        json!({ "source": MUTATION, "texts": [], "removes": [], "attributes": [], "adds": [{ "parentId": parent, "nextId": null, "node": node }] })
    }

    #[test_case(el("meta", json!({ "http-equiv": "refresh", "content": "0;url=http://evil.test/" })), "refresh" ; "meta_refresh")]
    #[test_case(el("meta", json!({ "HTTP-EQUIV": "refresh", "content": "0;url=http://evil.test/" })), "refresh" ; "meta_refresh_upper_case")]
    #[test_case(el("base", json!({ "href": EVIL })), "\"base\"" ; "base")]
    #[test_case(el("link", json!({ "rel": "prefetch", "href": EVIL })), "prefetch" ; "link_prefetch")]
    #[test_case(el("link", json!({ "rel": "modulepreload", "href": EVIL })), "modulepreload" ; "link_modulepreload")]
    #[test_case(parent("script", json!({}), vec![text("alert(1)")]), "alert" ; "inline_script")]
    #[test_case(el("script", json!({ "type": "importmap" })), "importmap" ; "import_map")]
    #[test_case(el("img", json!({ "src": "x.png", "onerror": "P()" })), "onerror" ; "img_onerror")]
    #[test_case(el("div", json!({ "ONMOUSEOVER": "P()" })), "ONMOUSEOVER" ; "upper_case_handler")]
    #[test_case(el("x-thing", json!({ "ON-click": "P()" })), "ON-click" ; "custom_element_handler")]
    #[test_case(el("div", json!({ "\"><script>": "x" })), "<script>" ; "invalid_attribute_name")]
    #[test_case(el("svg", json!({ "onload": "P()" })), "onload" ; "svg_onload")]
    #[test_case(parent("svg", json!({}), vec![el("script", json!({}))]), "\"script\"" ; "svg_script")]
    #[test_case(el("animate", json!({ "attributeName": "href", "to": "javascript:P()" })), "javascript" ; "svg_animate_href")]
    #[test_case(el("set", json!({ "attributeName": "href", "to": "javascript:P()" })), "javascript" ; "svg_set_href")]
    #[test_case(el("use", json!({ "href": "javascript:P()" })), "javascript" ; "svg_use_javascript")]
    #[test_case(el("use", json!({ "href": "data:image/svg+xml,<svg id='u'><script>P()</script></svg>#u" })), "data:" ; "svg_use_data_document")]
    #[test_case(el("a", json!({ "href": " jav\u{0}ascript:alert(1)" })), "javascript:" ; "javascript_href_with_a_nul")]
    #[test_case(el("a", json!({ "href": "java\tscript:alert(1)" })), "script:alert" ; "javascript_href_with_a_tab")]
    #[test_case(el("a", json!({ "href": "vbscript:msgbox(1)" })), "vbscript" ; "vbscript_href")]
    #[test_case(el("a", json!({ "href": "data:text/html,<script>P()</script>" })), "text/html" ; "data_href")]
    #[test_case(el("a", json!({ "href": "file:///etc/passwd" })), "file:" ; "file_href")]
    #[test_case(el("a", json!({ "href": "http://a.test/x", "target": "_top" })), "_top" ; "link_target")]
    #[test_case(el("iframe", json!({ "srcdoc": "<script>P()</script>" })), "srcdoc" ; "iframe_srcdoc")]
    #[test_case(el("iframe", json!({ "src": "javascript:parent.P()" })), "javascript" ; "iframe_javascript_src")]
    #[test_case(el("iframe", json!({ "src": EVIL })), "evil.test" ; "iframe_src")]
    #[test_case(el("object", json!({ "data": "data:text/html,<script>P()</script>" })), "\"object\"" ; "object")]
    #[test_case(el("embed", json!({ "src": "data:text/html,<script>P()</script>" })), "\"embed\"" ; "embed")]
    #[test_case(el("frameset", json!({})), "frameset" ; "frameset")]
    #[test_case(el("portal", json!({ "src": EVIL })), "portal" ; "portal")]
    #[test_case(el("form", json!({ "action": "javascript:P()" })), "javascript" ; "form_action")]
    #[test_case(el("button", json!({ "formaction": "javascript:P()" })), "formaction" ; "button_formaction")]
    #[test_case(el("input", json!({ "autofocus": "", "onfocus": "P()" })), "autofocus" ; "autofocus")]
    #[test_case(el("details", json!({ "open": "", "ontoggle": "P()" })), "ontoggle" ; "details_ontoggle")]
    #[test_case(el("div", json!({ "style": "background: url(\"javascript:P()\")" })), "javascript" ; "style_url_javascript")]
    #[test_case(el("div", json!({ "style": "background: \\75 rl(http://evil.test/esc)" })), "evil.test" ; "style_escaped_url")]
    #[test_case(el("div", json!({ "style": "width: expression(P())" })), "expression" ; "style_expression")]
    #[test_case(el("div", json!({ "style": "-moz-binding: url(http://evil.test/b.xml)" })), "binding" ; "style_moz_binding")]
    #[test_case(el("style", json!({ "_cssText": "@import 'http://evil.test/i.css'; b { background: image-set('http://evil.test/x.png' 1x) }" })), "evil.test" ; "style_import_and_image_set")]
    #[test_case(parent("style", json!({}), vec![text("@import url(http://evil.test/i.css)")]), "evil.test" ; "style_text_import")]
    #[test_case(el("rect", json!({ "fill": "url(http://evil.test/f)" })), "evil.test" ; "svg_presentation_url")]
    #[test_case(el("img", json!({ "src": "file:///etc/hostname" })), "file:" ; "img_file")]
    #[test_case(el("img", json!({ "src": "chrome://version/" })), "chrome:" ; "img_chrome")]
    #[test_case(el("img", json!({ "src": "data:text/html,<script>P()</script>" })), "text/html" ; "img_data_html")]
    #[test_case(el("img", json!({ "srcset": "javascript:P() 1x" })), "javascript" ; "img_srcset_javascript")]
    #[test_case(el("img", json!({ "src": "x.png", "ping": EVIL, "attributionsrc": EVIL })), "evil.test" ; "img_beacons")]
    #[test_case(el("div", json!({ "data-x": "javascript:P()" })), "javascript" ; "scripted_data_attribute")]
    fn a_vector_never_reaches_the_copy(node: Value, leak: &str) {
        let copy = copied(node);
        assert!(!copy.contains(leak), "{leak} in {copy}");
        assert!(copy.contains("\"body\""), "{copy}");
    }

    #[test_case(el("a", json!({})), set_attributes(json!({ "href": "javascript:alert(1)" })), "javascript" ; "href_set_later")]
    #[test_case(el("div", json!({})), set_attributes(json!({ "onclick": "P()" })), "onclick" ; "handler_set_later")]
    #[test_case(el("div", json!({})), set_attributes(json!({ "style": { "background": "url(http://evil.test/s)" } })), "evil.test" ; "style_object_url")]
    #[test_case(el("link", json!({ "rel": "stylesheet" })), set_attributes(json!({ "rel": "prefetch" })), "prefetch" ; "link_rel_changed")]
    #[test_case(el("meta", json!({})), set_attributes(json!({ "http-equiv": "refresh" })), "refresh" ; "meta_http_equiv_set_later")]
    #[test_case(el("div", json!({})), add(CHILD, el("meta", json!({ "http-equiv": "Refresh", "content": "0" }))), "Refresh" ; "meta_added")]
    #[test_case(el("div", json!({})), add(CHILD, parent("script", json!({}), vec![text("P()")])), "script" ; "script_added")]
    #[test_case(el("div", json!({})), add(CHILD, el("iframe", json!({ "src": EVIL }))), "evil.test" ; "iframe_added")]
    #[test_case(el("style", json!({})), add(CHILD, text("@import url(http://evil.test/hmr.css)")), "evil.test" ; "style_text_added")]
    #[test_case(el("div", json!({})), add(BODY, el("img", json!({ "src": "x.png", "onerror": "P()" }))), "onerror" ; "inner_html_handler")]
    fn a_mutation_vector_never_reaches_the_copy(node: Value, mutation: Value, leak: &str) {
        let copy = mutated(node, mutation);
        assert!(!copy.contains(leak), "{leak} in {copy}");
    }

    #[test_case(el("img", json!({ "src": "pic.png" })) ; "relative_src")]
    #[test_case(el("img", json!({ "srcset": "javascript:a 1x, http://ok.test/b.png 2x" })) ; "srcset_candidate")]
    #[test_case(el("link", json!({ "rel": "stylesheet", "href": "/site.css" })) ; "stylesheet_link")]
    #[test_case(el("video", json!({ "poster": "poster.jpg" })) ; "video_poster")]
    #[test_case(el("div", json!({ "style": "background: \\75 rl(http://evil.test/esc)" })) ; "escaped_css_url")]
    #[test_case(el("image", json!({ "href": "blob:http://a.test/9f2c" })) ; "svg_image_blob")]
    fn a_fetch_becomes_a_capability_url(node: Value) {
        let copy = copied(node);
        assert!(copy.contains(FIRST_RESOURCE), "{copy}");
    }

    #[test_case("#top", "#top" ; "fragment")]
    #[test_case("http://a.test/page#top", "#top" ; "fragment_of_the_page")]
    #[test_case("/docs", "http://a.test/docs" ; "relative_link")]
    #[test_case("mailto:a@a.test", "mailto:a@a.test" ; "mailto")]
    fn a_link_keeps_a_target_to_show(href: &str, shown: &str) {
        let copy = copied(el("a", json!({ "href": href })));
        assert!(copy.contains(&format!("\"href\":\"{shown}\"")), "{copy}");
        assert!(!copy.contains(RESOURCES), "{copy}");
    }

    #[test_case(json!({ "type": 6, "timestamp": 5, "data": { "plugin": "rrweb/console@1", "payload": {} } }) ; "plugin")]
    #[test_case(json!({ "type": CUSTOM, "timestamp": 5, "data": { "tag": "navigate", "payload": { "url": EVIL } } }) ; "unknown_custom_tag")]
    #[test_case(json!({ "type": INCREMENTAL, "timestamp": 5, "data": { "source": 1, "positions": [] } }) ; "mouse_move")]
    #[test_case(json!({ "type": INCREMENTAL, "timestamp": 5, "data": { "source": 2, "type": 2, "id": 1 } }) ; "mouse_interaction")]
    #[test_case(json!({ "type": INCREMENTAL, "timestamp": 5, "data": { "source": 99 } }) ; "unknown_source")]
    #[test_case(json!({ "type": 99, "timestamp": 5, "data": {} }) ; "unknown_type")]
    #[test_case(json!({ "type": META, "data": { "href": PAGE } }) ; "no_timestamp")]
    fn an_event_off_the_allow_list_is_dropped(event: Value) {
        assert_eq!(sanitizer().events(vec![event]), Vec::<Value>::new());
    }

    #[test]
    fn meta_keeps_only_its_page_and_size() {
        let meta = json!({ "type": META, "timestamp": 1, "data": { "href": PAGE, "width": 800, "height": 600, "script": "P()" } });
        assert_eq!(
            sanitizer().events(vec![meta]),
            vec![
                json!({ "type": META, "timestamp": 1.0, "data": { "href": PAGE, "width": 800.0, "height": 600.0 } })
            ]
        );
    }

    #[test]
    fn a_style_text_swap_becomes_a_css_text_change() {
        let copy = mutated(
            el("style", json!({ "_cssText": "a{}" })),
            add(CHILD, text("b{background:url(x.png)}")),
        );
        let events: Vec<Value> = serde_json::from_str(&copy).unwrap();
        let css_text = format!("b{{background:url(\"{FIRST_RESOURCE}\")}}");
        assert_eq!(
            events[0]["data"]["attributes"],
            json!([{ "id": CHILD, "attributes": { CSS_TEXT: css_text } }])
        );
        assert_eq!(events[0]["data"]["adds"], json!([]));
    }
}
