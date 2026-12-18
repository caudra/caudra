use std::collections::{HashMap, HashSet};

use cssparser::{ParseError, ParseErrorKind, Parser, Token};
use roxmltree::{Attribute, Document, Error as XmlError, Node, NodeId, ParsingOptions};

const SVG_NAMESPACE: &str = "http://www.w3.org/2000/svg";
const XLINK_NAMESPACE: &str = "http://www.w3.org/1999/xlink";
const XML_NAMESPACE: &str = "http://www.w3.org/XML/1998/namespace";
const ROOT_TAG: &str = "<svg";
const XML_DECLARATION: &str = "<?xml";
const BYTE_ORDER_MARK: char = '\u{feff}';
const MAX_NODES: u32 = 250_000;
const MAX_RENDERED_ELEMENTS: u64 = 500_000;
const MAX_COORDINATE: f64 = 1e9;
const MAX_ASPECT_RATIO: f64 = 100.0;
const MAX_EXCERPT_CHARS: usize = 60;
const ELEMENTS: [&str; 55] = [
    "a",
    "circle",
    "clipPath",
    "defs",
    "desc",
    "ellipse",
    "feBlend",
    "feColorMatrix",
    "feComponentTransfer",
    "feComposite",
    "feConvolveMatrix",
    "feDiffuseLighting",
    "feDisplacementMap",
    "feDistantLight",
    "feDropShadow",
    "feFlood",
    "feFuncA",
    "feFuncB",
    "feFuncG",
    "feFuncR",
    "feGaussianBlur",
    "feImage",
    "feMerge",
    "feMergeNode",
    "feMorphology",
    "feOffset",
    "fePointLight",
    "feSpecularLighting",
    "feSpotLight",
    "feTile",
    "feTurbulence",
    "filter",
    "g",
    "image",
    "line",
    "linearGradient",
    "marker",
    "mask",
    "metadata",
    "path",
    "pattern",
    "polygon",
    "polyline",
    "radialGradient",
    "rect",
    "stop",
    "style",
    "svg",
    "switch",
    "symbol",
    "text",
    "textPath",
    "title",
    "tspan",
    "use",
];
const IMAGE_ELEMENTS: [&str; 2] = ["image", "feImage"];
const ANIMATION_ELEMENTS: [&str; 6] = [
    "animate",
    "animateColor",
    "animateMotion",
    "animateTransform",
    "discard",
    "set",
];
const URL_FUNCTIONS: [&str; 2] = ["url", "src"];
const TEXT_ATTRIBUTES: [&str; 4] = ["id", "class", "role", "lang"];
const ARIA_PREFIX: &str = "aria-";
const EVENT_PREFIX: &str = "on";
const RESPONSIVE_SIZE: &str = "auto";
const RASTER_TYPES: [&str; 6] = [
    "image/png",
    "image/jpeg",
    "image/jpg",
    "image/gif",
    "image/webp",
    "image/avif",
];
const AT_RULES: [&str; 8] = [
    "media",
    "supports",
    "keyframes",
    "layer",
    "container",
    "property",
    "scope",
    "starting-style",
];
const IMAGE_FUNCTIONS: [&str; 6] = [
    "image",
    "image-set",
    "cross-fade",
    "element",
    "expression",
    "paint",
];
const VENDOR_PREFIXES: [&str; 4] = ["-webkit-", "-moz-", "-ms-", "-o-"];

const NOT_AT_START: &str =
    "Start the document with <svg or an XML declaration, and move leading comments inside the root";
const NOT_SVG_ROOT: &str =
    "The root element must be an unprefixed <svg xmlns=\"http://www.w3.org/2000/svg\">";
const NOT_WELL_FORMED: &str = "The SVG is not well-formed XML";
const DOCTYPE: &str = "Remove the <!DOCTYPE>: DTDs and entity declarations are not allowed";
const TOO_MANY_NODES: &str = "nodes; simplify the drawing or reuse shapes with <use>";
const MISSING_VIEW_BOX: &str =
    "Add a viewBox to the root <svg>, such as viewBox=\"0 0 800 450\", so the viewer can scale it";
const INVALID_VIEW_BOX: &str = "viewBox must be four finite numbers, min-x min-y width height, with a positive width and height";
const EXTREME_VIEW_BOX: &str =
    "viewBox is too wide or too tall to show; split the drawing or give it a moderate aspect ratio";
const FIXED_SIZE: &str = "a fixed size crops the drawing in narrow views. Remove it or use 100%; the viewBox sets the aspect ratio and the viewer scales the drawing to fit";
const PROCESSING_INSTRUCTION: &str =
    "Remove processing instructions such as <?xml-stylesheet?>; put CSS in a <style> element";
const SCRIPT: &str =
    "<script> is not allowed: SVGs are static. Use render.html for interactive content";
const FOREIGN_OBJECT: &str = "<foreignObject> is not allowed: draw labels with <text> and <tspan>";
const FOREIGN_ELEMENT: &str =
    "only SVG elements are allowed; remove embedded HTML, MathML and other XML";
const UNSUPPORTED_ELEMENT: &str = "is not supported; use shapes, paths, text, gradients, patterns, markers, masks, clip paths and filters";
const NAMESPACED_ATTRIBUTE: &str = "is not supported; use plain SVG attributes";
const EVENT_HANDLER: &str = "event handler attributes run scripts and are not allowed";
const PING: &str = "ping sends requests when clicked and is not allowed";
const ANIMATION: &str =
    "SMIL animation is not allowed: SVGs are static. Use render.html for animation";
const EXTERNAL_REFERENCE: &str = "loads an external resource. Reference an element in this SVG with #id, or embed a PNG, JPEG, GIF, WebP or AVIF image as a data: URI";
const MISSING_TARGET: &str = "no element in this SVG has that id";
const IMPORT: &str = "@import loads an external stylesheet; put all CSS in this SVG";
const FONT_FACE: &str =
    "@font-face loads fonts; use system font stacks such as system-ui, sans-serif";
const UNSUPPORTED_AT_RULE: &str =
    "is not supported in SVG styles; use @media, @supports or @keyframes";
const IMAGE_FUNCTION: &str =
    "loads images or runs code; use url(#id) references to elements in this SVG";
const QUOTED_REFERENCE: &str = "needs a quoted #id reference";
const MALFORMED_URL: &str = "url() is malformed; write url(#id)";
const UNREADABLE_CSS: &str = "the CSS nests blocks too deeply to check; flatten it";
const USE_CYCLE: &str = "<use> references form a cycle";
const USE_EXPANSION: &str = "<use> references expand to too many elements; simplify the drawing";

type Ids<'a, 'input> = HashMap<&'a str, Node<'a, 'input>>;

pub(super) fn validate(svg: &str) -> Result<[f64; 4], String> {
    let text = svg.trim_start_matches(BYTE_ORDER_MARK);
    if !text.starts_with(XML_DECLARATION) && !text.trim_start().starts_with(ROOT_TAG) {
        return Err(NOT_AT_START.into());
    }
    let options = ParsingOptions {
        nodes_limit: MAX_NODES,
        ..ParsingOptions::default()
    };
    let document = Document::parse_with_options(svg, options).map_err(|error| match error {
        XmlError::DtdDetected => DOCTYPE.into(),
        XmlError::NodesLimitReached => {
            format!("The SVG has more than {MAX_NODES} {TOO_MANY_NODES}")
        }
        error => format!("{NOT_WELL_FORMED}: {error}"),
    })?;
    let root = document.root_element();
    let tag = root.tag_name();
    if tag.namespace() != Some(SVG_NAMESPACE)
        || tag.name() != "svg"
        || !svg[root.range().start..].starts_with(ROOT_TAG)
    {
        return Err(NOT_SVG_ROOT.into());
    }
    let view_box = view_box(root)?;
    for name in ["width", "height"] {
        if let Some(value) = root.attribute(name)
            && !is_responsive(value)
        {
            return Err(format!("Root {name}=\"{}\": {FIXED_SIZE}", excerpt(value)));
        }
    }
    let mut ids = Ids::new();
    for node in document.descendants() {
        if let Some(id) = node.attribute("id") {
            ids.entry(id).or_insert(node);
        }
    }
    for node in document.descendants() {
        check_node(node, &ids).map_err(|error| format!("Line {}: {error}", line(node)))?;
    }
    check_expansion(root, &ids)?;
    Ok(view_box)
}

fn view_box(root: Node) -> Result<[f64; 4], String> {
    let value = root.attribute("viewBox").ok_or(MISSING_VIEW_BOX)?;
    let numbers = value
        .split(|c: char| c == ',' || c.is_ascii_whitespace())
        .filter(|part| !part.is_empty())
        .map(str::parse)
        .collect::<Result<Vec<f64>, _>>()
        .map_err(|_| INVALID_VIEW_BOX)?;
    let [x, y, width, height] = numbers[..] else {
        return Err(INVALID_VIEW_BOX.into());
    };
    if numbers
        .iter()
        .any(|number| !number.is_finite() || number.abs() > MAX_COORDINATE)
        || width <= 0.0
        || height <= 0.0
    {
        return Err(INVALID_VIEW_BOX.into());
    }
    if width / height > MAX_ASPECT_RATIO || height / width > MAX_ASPECT_RATIO {
        return Err(EXTREME_VIEW_BOX.into());
    }
    Ok([x, y, width, height])
}

fn is_responsive(size: &str) -> bool {
    let size = size.trim();
    size == RESPONSIVE_SIZE || size.ends_with('%')
}

fn check_node(node: Node, ids: &Ids) -> Result<(), String> {
    if node.is_pi() {
        return Err(PROCESSING_INSTRUCTION.into());
    }
    if !node.is_element() {
        return Ok(());
    }
    let tag = node.tag_name();
    let name = tag.name();
    if tag.namespace() != Some(SVG_NAMESPACE) {
        return Err(format!("<{name}>: {FOREIGN_ELEMENT}"));
    }
    match name {
        "script" => return Err(SCRIPT.into()),
        "foreignObject" => return Err(FOREIGN_OBJECT.into()),
        _ if ANIMATION_ELEMENTS.contains(&name) => return Err(ANIMATION.into()),
        "style" => {
            let css: String = node
                .children()
                .filter(Node::is_text)
                .filter_map(|child| child.text())
                .collect();
            check_css(&css, ids)?;
        }
        _ if !ELEMENTS.contains(&name) => return Err(format!("<{name}> {UNSUPPORTED_ELEMENT}")),
        _ => (),
    }
    node.attributes()
        .try_for_each(|attribute| check_attribute(node, &attribute, ids))
}

fn check_attribute(element: Node, attribute: &Attribute, ids: &Ids) -> Result<(), String> {
    let name = attribute.name();
    let value = attribute.value();
    match attribute.namespace() {
        None => (),
        Some(XLINK_NAMESPACE) if name == "href" => return check_href(element, value, ids),
        Some(XLINK_NAMESPACE) if name == "title" => return Ok(()),
        Some(XML_NAMESPACE) if matches!(name, "lang" | "space") => return Ok(()),
        Some(_) => {
            let qualified = &element.document().input_text()[attribute.range_qname()];
            return Err(format!("{qualified} {NAMESPACED_ATTRIBUTE}"));
        }
    }
    if is_event_handler(name) {
        return Err(format!("{name}: {EVENT_HANDLER}"));
    }
    match name {
        "href" => check_href(element, value, ids),
        "ping" => Err(PING.into()),
        _ if TEXT_ATTRIBUTES.contains(&name) || name.starts_with(ARIA_PREFIX) => Ok(()),
        _ => check_css(value, ids).map_err(|error| format!("{name}: {error}")),
    }
}

fn is_event_handler(name: &str) -> bool {
    name.get(..EVENT_PREFIX.len())
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(EVENT_PREFIX))
}

fn check_href(element: Node, value: &str, ids: &Ids) -> Result<(), String> {
    let value = value.trim();
    if let Some(id) = value.strip_prefix('#') {
        if ids.contains_key(id) {
            return Ok(());
        }
        return Err(format!("href=\"{}\": {MISSING_TARGET}", excerpt(value)));
    }
    if IMAGE_ELEMENTS.contains(&element.tag_name().name()) && is_raster_data(value) {
        return Ok(());
    }
    Err(format!("href=\"{}\" {EXTERNAL_REFERENCE}", excerpt(value)))
}

fn is_raster_data(value: &str) -> bool {
    let Some((scheme, rest)) = value.split_once(':') else {
        return false;
    };
    let media_type = rest.split([';', ',']).next().unwrap_or_default().trim();
    scheme.eq_ignore_ascii_case("data")
        && rest.contains(',')
        && RASTER_TYPES
            .iter()
            .any(|raster| media_type.eq_ignore_ascii_case(raster))
}

fn check_reference(value: &str, ids: &Ids) -> Result<(), String> {
    let value = value.trim();
    match value.strip_prefix('#') {
        Some(id) if ids.contains_key(id) => Ok(()),
        Some(_) => Err(format!("url({}): {MISSING_TARGET}", excerpt(value))),
        None if is_raster_data(value) => Ok(()),
        None => Err(format!("url({}) {EXTERNAL_REFERENCE}", excerpt(value))),
    }
}

fn check_css(css: &str, ids: &Ids) -> Result<(), String> {
    scan_css(&mut Parser::new(css), ids).map_err(|error| match error.kind {
        ParseErrorKind::Custom(message) => message,
        ParseErrorKind::Basic(_) => UNREADABLE_CSS.into(),
    })
}

fn scan_css(parser: &mut Parser, ids: &Ids) -> Result<(), ParseError<String>> {
    while let Ok(token) = parser.next() {
        match token.clone() {
            Token::AtKeyword(name) => check_at_rule(&name).map_err(ParseError::<String>::custom)?,
            Token::UnquotedUrl(url) => {
                check_reference(&url, ids).map_err(ParseError::<String>::custom)?
            }
            Token::BadUrl(_) => return Err(ParseError::custom(MALFORMED_URL)),
            Token::Function(name) => {
                let name = name.to_ascii_lowercase();
                if URL_FUNCTIONS.contains(&name.as_str()) {
                    parser
                        .parse_nested_block(|arguments| quoted_reference(arguments, &name, ids))?;
                } else if IMAGE_FUNCTIONS.contains(&unprefixed(&name)) {
                    return Err(ParseError::custom(format!(
                        "{}() {IMAGE_FUNCTION}",
                        excerpt(&name)
                    )));
                } else {
                    parser.parse_nested_block(|nested| scan_css(nested, ids))?;
                }
            }
            Token::ParenthesisBlock | Token::SquareBracketBlock | Token::CurlyBracketBlock => {
                parser.parse_nested_block(|nested| scan_css(nested, ids))?;
            }
            _ => (),
        }
    }
    Ok(())
}

fn quoted_reference(
    arguments: &mut Parser,
    function: &str,
    ids: &Ids,
) -> Result<(), ParseError<String>> {
    let value = match arguments.next() {
        Ok(Token::QuotedString(value)) => value.clone(),
        _ => {
            return Err(ParseError::custom(format!(
                "{function}() {QUOTED_REFERENCE}"
            )));
        }
    };
    check_reference(&value, ids).map_err(ParseError::<String>::custom)?;
    scan_css(arguments, ids)
}

fn check_at_rule(name: &str) -> Result<(), String> {
    let name = name.to_ascii_lowercase();
    match unprefixed(&name) {
        rule if AT_RULES.contains(&rule) => Ok(()),
        "import" => Err(IMPORT.into()),
        "font-face" => Err(FONT_FACE.into()),
        _ => Err(format!("@{} {UNSUPPORTED_AT_RULE}", excerpt(&name))),
    }
}

fn unprefixed(name: &str) -> &str {
    VENDOR_PREFIXES
        .iter()
        .find_map(|prefix| name.strip_prefix(prefix))
        .unwrap_or(name)
}

fn check_expansion<'a, 'input>(
    root: Node<'a, 'input>,
    ids: &Ids<'a, 'input>,
) -> Result<(), String> {
    let mut sizes: HashMap<NodeId, u64> = HashMap::new();
    let mut open = HashSet::new();
    let mut stack = vec![(root, false)];
    while let Some((node, finished)) = stack.pop() {
        if finished {
            let size = dependencies(node, ids).fold(1, |total: u64, dependency| {
                total.saturating_add(sizes.get(&dependency.id()).copied().unwrap_or_default())
            });
            if size > MAX_RENDERED_ELEMENTS {
                return Err(format!("Line {}: {USE_EXPANSION}", line(node)));
            }
            open.remove(&node.id());
            sizes.insert(node.id(), size);
        } else if !sizes.contains_key(&node.id()) {
            if !open.insert(node.id()) {
                return Err(format!("Line {}: {USE_CYCLE}", line(node)));
            }
            stack.push((node, true));
            stack.extend(dependencies(node, ids).map(|dependency| (dependency, false)));
        }
    }
    Ok(())
}

fn dependencies<'a, 'input>(
    node: Node<'a, 'input>,
    ids: &Ids<'a, 'input>,
) -> impl Iterator<Item = Node<'a, 'input>> {
    let target = (node.tag_name().name() == "use")
        .then(|| {
            node.attribute("href")
                .or_else(|| node.attribute((XLINK_NAMESPACE, "href")))
        })
        .flatten()
        .and_then(|href| href.trim().strip_prefix('#'))
        .and_then(|id| ids.get(id).copied());
    node.children().filter(Node::is_element).chain(target)
}

fn line(node: Node) -> u32 {
    node.document().text_pos_at(node.range().start).row
}

fn excerpt(value: &str) -> String {
    match value.char_indices().nth(MAX_EXCERPT_CHARS) {
        Some((end, _)) => format!("{}…", &value[..end]),
        None => value.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    const OPEN: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 50">"#;
    const CLOSE: &str = "</svg>";
    const ARTWORK: &str = r##"<?xml version="1.0" encoding="UTF-8"?>
<!-- Cross-section -->
<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" viewBox="-10,-5 200 100" width="100%" role="img" aria-labelledby="title">
  <title id="title">Lens</title>
  <desc>A ray bending through glass</desc>
  <style><![CDATA[
    :root { color-scheme: light dark; --ink: #1f2328; font-family: system-ui, sans-serif; }
    @media (prefers-color-scheme: dark) { :root { --ink: #e6edf3; } }
    @keyframes pulse { from { opacity: 1 } to { opacity: .5 } }
    .ray { stroke: var(--ink, CanvasText); marker-end: url("#arrow"); fill: url(#glass) }
    text { font: 12px/1.4 system-ui; content: "https://example.com"; }
  ]]></style>
  <defs>
    <linearGradient id="glass" x1="0" x2="1"><stop offset="0" stop-color="#9cf"/><stop offset="1" stop-color="#36c" stop-opacity=".4"/></linearGradient>
    <marker id="arrow" viewBox="0 0 10 10" refX="5" refY="5" markerWidth="6" markerHeight="6" orient="auto-start-reverse"><path d="M0 0L10 5L0 10z"/></marker>
    <mask id="fade"><rect width="200" height="100" fill="white"/></mask>
    <clipPath id="clip"><circle cx="50" cy="50" r="40"/></clipPath>
    <filter id="shadow"><feDropShadow dx="1" dy="1" stdDeviation="1"/></filter>
    <pattern id="hatch" width="4" height="4" patternUnits="userSpaceOnUse"><path d="M0 4L4 0" stroke="currentColor"/></pattern>
    <symbol id="dot" viewBox="0 0 2 2"><circle cx="1" cy="1" r="1"/></symbol>
  </defs>
  <g mask="url(#fade)" clip-path="url(#clip)" filter="url(#shadow)" transform="rotate(5 50 50)">
    <rect class="ray" width="80" height="40" style="fill: url('#hatch'); stroke-width: 2"/>
    <use href="#dot" x="10" y="10" width="4" height="4"/>
    <use xlink:href="#dot" x="20" y="10" width="4" height="4"/>
    <text x="10" y="90" xml:space="preserve">n<tspan dy="-4" font-size="8">2</tspan> &gt; n<tspan dy="-4">1</tspan></text>
    <image href="data:image/png;base64,iVBORw0KGgo=" width="4" height="4"/>
    <a href="#title"><circle class="pulse" cx="5" cy="5" r="2"/></a>
  </g>
</svg>
"##;

    fn document(body: &str) -> String {
        format!("{OPEN}{body}{CLOSE}")
    }

    fn nested_uses(depth: usize) -> String {
        let mut body = String::from(r#"<defs><rect id="l0" width="1" height="1"/>"#);
        for level in 1..=depth {
            let previous = level - 1;
            body.push_str(&format!(
                r##"<g id="l{level}"><use href="#l{previous}"/><use href="#l{previous}"/></g>"##
            ));
        }
        body.push_str(&format!(r##"</defs><use href="#l{depth}"/>"##));
        document(&body)
    }

    #[test]
    fn accepts_freeform_artwork() {
        assert_eq!(validate(ARTWORK), Ok([-10.0, -5.0, 200.0, 100.0]));
    }

    #[test_case(&format!("\u{feff}  {OPEN}<rect width=\"1\" height=\"1\"/>{CLOSE}") ; "byte order mark and whitespace")]
    #[test_case(&document("<!-- note --><g/>") ; "inner comment")]
    #[test_case(&nested_uses(8) ; "bounded use reuse")]
    #[test_case(&document(r##"<image href=" DATA:image/JPEG;base64,/9j/" width="1" height="1"/>"##) ; "raster data image")]
    #[test_case(r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 50" width="auto" height="100%"/>"# ; "responsive size")]
    #[test_case(&document(r#"<text font-family="'Helvetica Neue', Arial" aria-label="see url(http://x)">url(http://x)</text>"#) ; "text is inert")]
    #[test_case(&document(r#"<style>.a { fill: \75 rl(\23 g) }</style><linearGradient id="g"/>"#) ; "escaped local reference")]
    fn accepts(svg: &str) {
        assert_eq!(validate(svg), Ok([0.0, 0.0, 100.0, 50.0]));
    }

    #[test_case("<svg" ; "unclosed")]
    #[test_case(r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1 1"><g></svg>"# ; "mismatched")]
    #[test_case(r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1 1">&ent;</svg>"# ; "unknown entity")]
    fn rejects_malformed_xml(svg: &str) {
        let error = validate(svg).unwrap_err();
        assert!(error.starts_with(NOT_WELL_FORMED), "{error}");
    }

    #[test_case(r#"<!-- lead --><svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1 1"/>"#, NOT_AT_START ; "leading comment")]
    #[test_case(r#"  <?xml version="1.0"?><svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1 1"/>"#, NOT_AT_START ; "space before declaration")]
    #[test_case(r#"<html><svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1 1"/></html>"#, NOT_AT_START ; "html wrapper")]
    #[test_case(r#"<?xml version="1.0"?><!DOCTYPE svg [<!ENTITY x SYSTEM "file:///etc/passwd">]><svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1 1">&x;</svg>"#, DOCTYPE ; "external entity")]
    #[test_case(r#"<?xml version="1.0"?><!DOCTYPE svg PUBLIC "-//W3C//DTD SVG 1.1//EN" "http://www.w3.org/Graphics/SVG/1.1/DTD/svg11.dtd"><svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1 1"/>"#, DOCTYPE ; "public doctype")]
    #[test_case(r#"<svg viewBox="0 0 1 1"/>"#, NOT_SVG_ROOT ; "no namespace")]
    #[test_case(r#"<svgx xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1 1"/>"#, NOT_SVG_ROOT ; "other root")]
    #[test_case(r#"<?xml version="1.0"?><s:svg xmlns:s="http://www.w3.org/2000/svg" viewBox="0 0 1 1"/>"#, NOT_SVG_ROOT ; "prefixed root")]
    #[test_case(r#"<?xml version="1.0"?><?xml-stylesheet href="https://example.com/a.css"?><svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1 1"/>"#, PROCESSING_INSTRUCTION ; "stylesheet instruction")]
    fn rejects_document_shape(svg: &str, expected: &str) {
        let error = validate(svg).unwrap_err();
        assert!(error.contains(expected), "{error}");
    }

    #[test_case(None, MISSING_VIEW_BOX ; "missing")]
    #[test_case(Some("0 0 100"), INVALID_VIEW_BOX ; "three numbers")]
    #[test_case(Some("0 0 100 50 1"), INVALID_VIEW_BOX ; "five numbers")]
    #[test_case(Some("0 0 0 50"), INVALID_VIEW_BOX ; "zero width")]
    #[test_case(Some("0 0 100 -5"), INVALID_VIEW_BOX ; "negative height")]
    #[test_case(Some("0 0 NaN 50"), INVALID_VIEW_BOX ; "not a number")]
    #[test_case(Some("0 0 inf 50"), INVALID_VIEW_BOX ; "infinite")]
    #[test_case(Some("0 0 1e300 1e300"), INVALID_VIEW_BOX ; "huge")]
    #[test_case(Some("0 0 10px 5"), INVALID_VIEW_BOX ; "units")]
    #[test_case(Some("0 0 10000 1"), EXTREME_VIEW_BOX ; "too wide")]
    #[test_case(Some("0 0 1 10000"), EXTREME_VIEW_BOX ; "too tall")]
    fn rejects_view_box(view_box: Option<&str>, expected: &str) {
        let attribute = view_box.map_or_else(String::new, |value| format!(r#" viewBox="{value}""#));
        let svg = format!(r#"<svg xmlns="http://www.w3.org/2000/svg"{attribute}/>"#);
        assert_eq!(validate(&svg), Err(expected.to_owned()));
    }

    #[test_case(r#"width="800""# ; "pixel width")]
    #[test_case(r#"height="10cm""# ; "absolute height")]
    fn rejects_fixed_size(size: &str) {
        let svg = format!(r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1 1" {size}/>"#);
        let error = validate(&svg).unwrap_err();
        assert!(error.contains(FIXED_SIZE), "{error}");
    }

    #[test_case("<script>alert(1)</script>", SCRIPT ; "script")]
    #[test_case(r#"<svg:script xmlns:svg="http://www.w3.org/2000/svg">alert(1)</svg:script>"#, SCRIPT ; "prefixed script")]
    #[test_case(r#"<foreignObject><div xmlns="http://www.w3.org/1999/xhtml"/></foreignObject>"#, FOREIGN_OBJECT ; "foreign object")]
    #[test_case(r#"<g xmlns="http://www.w3.org/1999/xhtml"><script>alert(1)</script></g>"#, FOREIGN_ELEMENT ; "xhtml namespace")]
    #[test_case(r#"<h:iframe xmlns:h="http://www.w3.org/1999/xhtml" src="https://example.com"/>"#, FOREIGN_ELEMENT ; "xhtml iframe")]
    #[test_case(r#"<metadata><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"/></metadata>"#, FOREIGN_ELEMENT ; "foreign metadata")]
    #[test_case(r#"<font-face-uri href="https://example.com/f.svg"/>"#, UNSUPPORTED_ELEMENT ; "font face uri")]
    #[test_case("<handler>alert(1)</handler>", UNSUPPORTED_ELEMENT ; "tiny handler")]
    #[test_case(r#"<rect onload="alert(1)"/>"#, EVENT_HANDLER ; "onload")]
    #[test_case(r#"<rect ONCLICK="alert(1)"/>"#, EVENT_HANDLER ; "uppercase handler")]
    #[test_case(r##"<a ping="https://example.com/track" href="#t"><title id="t">x</title></a>"##, PING ; "ping")]
    #[test_case(r#"<a href="javascript:alert(1)"><text>x</text></a>"#, EXTERNAL_REFERENCE ; "javascript link")]
    #[test_case(r#"<a href="https://example.com"><text>x</text></a>"#, EXTERNAL_REFERENCE ; "remote link")]
    #[test_case(r#"<image href="https://example.com/a.png"/>"#, EXTERNAL_REFERENCE ; "remote image")]
    #[test_case(r#"<image href="data:image/svg+xml;base64,PHN2Zy8+"/>"#, EXTERNAL_REFERENCE ; "svg data image")]
    #[test_case(r#"<image href="data:text/html,&lt;script>alert(1)&lt;/script>"/>"#, EXTERNAL_REFERENCE ; "html data")]
    #[test_case(r#"<use href="data:image/png;base64,AA=="/>"#, EXTERNAL_REFERENCE ; "use data")]
    #[test_case(r#"<use href="other.svg#a"/>"#, EXTERNAL_REFERENCE ; "external use")]
    #[test_case(r#"<use xmlns:x="http://www.w3.org/1999/xlink" x:href="https://example.com/a.svg#b"/>"#, EXTERNAL_REFERENCE ; "xlink use")]
    #[test_case(r##"<use href="#missing"/>"##, MISSING_TARGET ; "missing target")]
    #[test_case(r#"<g xml:base="https://example.com/"/>"#, NAMESPACED_ATTRIBUTE ; "xml base")]
    #[test_case(r#"<a xmlns:x="http://www.w3.org/1999/xlink" x:show="new"/>"#, NAMESPACED_ATTRIBUTE ; "xlink show")]
    #[test_case(r#"<set attributeName="href" to="javascript:alert(1)"/>"#, ANIMATION ; "set")]
    #[test_case(r#"<animate attributeName="r" values="1;2" dur="1s"/>"#, ANIMATION ; "animate")]
    #[test_case(r#"<animateTransform attributeName="transform" type="rotate" to="90"/>"#, ANIMATION ; "animate transform")]
    #[test_case(r#"<animateMotion path="M0 0L1 1"/>"#, ANIMATION ; "animate motion")]
    #[test_case(r#"<discard begin="1s"/>"#, ANIMATION ; "discard")]
    #[test_case(r#"<mpath/>"#, UNSUPPORTED_ELEMENT ; "motion path")]
    #[test_case(r#"<rect fill="url(https://example.com/p.svg#g)"/>"#, EXTERNAL_REFERENCE ; "remote paint")]
    #[test_case(r#"<rect cursor="url(https://example.com/c.cur), auto"/>"#, EXTERNAL_REFERENCE ; "remote cursor")]
    #[test_case(r#"<rect fill="u&#114;l(//example.com/g)"/>"#, EXTERNAL_REFERENCE ; "entity encoded url")]
    #[test_case(r#"<rect style="background: url('https://example.com/a.png')"/>"#, EXTERNAL_REFERENCE ; "style attribute")]
    #[test_case(r#"<rect style="mask: URL(  //example.com/m )"/>"#, EXTERNAL_REFERENCE ; "uppercase url")]
    #[test_case(r#"<style>@import url(https://example.com/a.css);</style>"#, IMPORT ; "import url")]
    #[test_case(r#"<style>@IMPORT "https://example.com/a.css";</style>"#, IMPORT ; "import string")]
    #[test_case(r#"<style>@\69mport "a.css";</style>"#, IMPORT ; "escaped import")]
    #[test_case(r#"<style>@font-face { font-family: x; src: local(Arial) }</style>"#, FONT_FACE ; "font face")]
    #[test_case(r#"<style>@namespace svg url(http://www.w3.org/2000/svg);</style>"#, UNSUPPORTED_AT_RULE ; "namespace rule")]
    #[test_case(r#"<style>a { fill: \75 rl(https://example.com/a) }</style>"#, EXTERNAL_REFERENCE ; "escaped url")]
    #[test_case(r#"<style>a { fill: url("\68ttps://example.com/a") }</style>"#, EXTERNAL_REFERENCE ; "escaped string url")]
    #[test_case(r#"<style>a { fill: url(&quot;https://example.com/a&quot;) }</style>"#, EXTERNAL_REFERENCE ; "entity quoted url")]
    #[test_case(r#"<style>a { fill: u<!-- -->rl(https://example.com/a) }</style>"#, EXTERNAL_REFERENCE ; "comment split url")]
    #[test_case(r#"<style>a { mask-image: url(a b) }</style>"#, MALFORMED_URL ; "bad url")]
    #[test_case(r#"<style>a { background: image-set("https://example.com/a.png" 1x) }</style>"#, IMAGE_FUNCTION ; "image set")]
    #[test_case(r#"<style>a { background: -webkit-image-set(url(#a) 1x) }</style>"#, IMAGE_FUNCTION ; "prefixed image set")]
    #[test_case(r#"<style>a { width: expression(alert(1)) }</style>"#, IMAGE_FUNCTION ; "expression")]
    #[test_case(r#"<style>a { background: src(var(--u)) }</style>"#, QUOTED_REFERENCE ; "src function")]
    #[test_case(r#"<style>a { fill: var(--x, url(https://example.com/a)) }</style>"#, EXTERNAL_REFERENCE ; "nested url")]
    #[test_case(r##"<title id="t">t</title><style>a { src: url("#t" format("x")) url(//example.com/f) }</style>"##, EXTERNAL_REFERENCE ; "second url")]
    #[test_case(r##"<style>a { fill: url(#nope) }</style>"##, MISSING_TARGET ; "missing css target")]
    fn rejects_active_content(body: &str, expected: &str) {
        let error = validate(&document(body)).unwrap_err();
        assert!(error.starts_with("Line "), "{error}");
        assert!(error.contains(expected), "{error}");
    }

    #[test_case(r##"<g id="a"><use href="#a"/></g>"## ; "ancestor")]
    #[test_case(r##"<use id="u" href="#u"/>"## ; "self")]
    #[test_case(r##"<defs><use id="a" href="#b"/><use id="b" href="#a"/></defs>"## ; "mutual")]
    fn rejects_use_cycles(body: &str) {
        let error = validate(&document(body)).unwrap_err();
        assert!(error.contains(USE_CYCLE), "{error}");
    }

    #[test]
    fn rejects_use_expansion() {
        let error = validate(&nested_uses(30)).unwrap_err();
        assert!(error.contains(USE_EXPANSION), "{error}");
    }

    #[test]
    fn rejects_too_many_nodes() {
        let shapes = "<g/>".repeat(usize::try_from(MAX_NODES).unwrap());
        let error = validate(&document(&shapes)).unwrap_err();
        assert!(error.contains(TOO_MANY_NODES), "{error}");
    }

    #[test]
    fn reports_line() {
        let svg = format!("{OPEN}\n<g>\n<script/>\n</g>{CLOSE}");
        assert_eq!(validate(&svg), Err(format!("Line 3: {SCRIPT}")));
    }
}
