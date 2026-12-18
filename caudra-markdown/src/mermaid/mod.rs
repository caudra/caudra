//! Mermaid flowchart and state diagram rendering.
//!
//! Terminals cannot run mermaid, so diagrams are laid out here and drawn with
//! box-drawing characters. `flowchart`/`graph` is understood directly, and
//! `stateDiagram`/`stateDiagram-v2` is translated into the same graph so it
//! shares the layout and the drawing. Every other diagram family, and any
//! syntax outside the supported grammar, returns an error so the caller falls
//! back to a plain code block.

pub mod layout;
pub mod paint;
pub mod parse;
mod state;

pub use paint::{CONTINUATION, Canvas, Cell, Role};
pub use parse::{Direction, Edge, EdgeStyle, Graph, Node, ParseError, Shape, Subgraph, parse};

/// Lays out and draws a diagram, or returns why the source was refused so
/// the caller can fall back to rendering it as a code block.
pub fn render(source: &str) -> Result<Canvas, ParseError> {
    let graph = parse(source)?;
    let placed = layout::layout(&graph);
    Ok(paint::paint(&graph, &placed))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};

    use super::*;

    const STATECHARTS: &str = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../caudra-pstack/testdata/statechart"
    );
    const CHART_EXTENSION: &str = "mmd";
    const DECLARATION: &str = "state \"";
    const TRANSITION: &str = " --> ";
    const TRANSITION_LABEL: &str = " : ";
    const DOCS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../docs/content");
    const DOCS_EXTENSION: &str = "md";
    const FENCE: char = '`';
    const MIN_FENCE: usize = 3;
    const MERMAID_INFO: &str = "mermaid";
    const COMMENT: &str = "%%";
    const FRONT_MATTER: &str = "---";
    const DRAWN_FAMILIES: [&str; 3] = ["flowchart", "graph", "stateDiagram"];

    struct Fence {
        width: usize,
        line: usize,
        mermaid: Option<String>,
    }

    /// The top-level mermaid blocks of a page with the line each opens on. A block shown as an
    /// example inside a longer fence is code, not a diagram.
    fn diagrams(page: &str) -> Vec<(usize, String)> {
        let mut found = Vec::new();
        let mut open: Option<Fence> = None;
        for (index, line) in page.lines().enumerate() {
            let trimmed = line.trim_start();
            let ticks = trimmed.chars().take_while(|&ch| ch == FENCE).count();
            let info = trimmed[ticks..].trim();
            if let Some(fence) = &mut open {
                if ticks >= fence.width && info.is_empty() {
                    if let Some(Fence {
                        line,
                        mermaid: Some(body),
                        ..
                    }) = open.take()
                    {
                        found.push((line, body));
                    }
                } else if let Some(body) = &mut fence.mermaid {
                    body.push_str(line);
                    body.push('\n');
                }
            } else if ticks >= MIN_FENCE {
                open = Some(Fence {
                    width: ticks,
                    line: index + 1,
                    mermaid: (info == MERMAID_INFO).then(String::new),
                });
            }
        }
        found
    }

    fn family(body: &str) -> Option<&str> {
        let mut lines = body
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with(COMMENT));
        let mut first = lines.next()?;
        if first == FRONT_MATTER {
            lines.by_ref().find(|line| *line == FRONT_MATTER);
            first = lines.next()?;
        }
        first.split_whitespace().next()
    }

    #[test]
    fn every_docs_flowchart_and_state_diagram_draws_in_the_terminal() {
        let mut found = Vec::new();
        files(Path::new(DOCS), DOCS_EXTENSION, &mut found);
        found.sort();
        let mut drawn = 0;
        let mut refused = Vec::new();
        for path in found {
            let page = fs::read_to_string(&path).expect("docs page is readable");
            for (line, body) in diagrams(&page) {
                let Some(keyword) = family(&body) else {
                    continue;
                };
                if !DRAWN_FAMILIES.iter().any(|name| keyword.starts_with(name)) {
                    continue;
                }
                match render(&body) {
                    Ok(_) => drawn += 1,
                    Err(error) => refused.push(format!("{}:{line}: {error}", path.display())),
                }
            }
        }
        assert!(drawn > 0, "no flowchart or state diagram under {DOCS}");
        assert!(
            refused.is_empty(),
            "the TUI shows these as code:\n{}",
            refused.join("\n")
        );
    }

    fn files(dir: &Path, extension: &str, found: &mut Vec<PathBuf>) {
        for entry in fs::read_dir(dir).expect("fixture directory is readable") {
            let path = entry.expect("directory entry").path();
            match path.is_dir() {
                true => files(&path, extension, found),
                false if path.extension().is_some_and(|ext| ext == extension) => found.push(path),
                false => {}
            }
        }
    }

    /// Every line of every `state "Label" as id`, and every transition label
    /// as the one line it is drawn on.
    fn expected_text(source: &str) -> Vec<String> {
        let states = source
            .split(DECLARATION)
            .skip(1)
            .filter_map(|rest| rest.split_once(parse::QUOTE))
            .flat_map(|(label, _)| parse::split_label(label));
        let transitions = source
            .lines()
            .filter_map(|line| line.split_once(TRANSITION))
            .filter_map(|(_, target)| target.split_once(TRANSITION_LABEL))
            .map(|(_, label)| parse::split_label(label).join(" "));
        states.chain(transitions).collect()
    }

    #[test]
    fn every_pstack_statechart_draws_its_states_and_transitions() {
        let mut found = Vec::new();
        files(Path::new(STATECHARTS), CHART_EXTENSION, &mut found);
        found.sort();
        assert!(!found.is_empty(), "no charts under {STATECHARTS}");
        for path in found {
            let source = fs::read_to_string(&path).expect("chart is readable");
            if source.trim() == "stateDiagram-v2" {
                let report = fs::read_to_string(path.with_file_name("report.md")).unwrap();
                assert!(report.contains("The chart draws 0 states and 0 arrows."));
                assert!(render(&source).is_err());
                continue;
            }
            let art = render(&source)
                .unwrap_or_else(|error| panic!("{} falls back: {error}", path.display()))
                .to_text();
            for text in expected_text(&source) {
                assert!(
                    art.contains(&text),
                    "{} lost {text:?}:\n{art}",
                    path.display()
                );
            }
        }
    }
}
