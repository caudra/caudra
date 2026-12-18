//! Upstream's back ends for `statechart SPEC.tla`: the chart as Mermaid `stateDiagram-v2` text,
//! escaped so any label draws as written, and `report.md`.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::iter;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value as Json;

use super::passes::{Bug, Chart, ChartState, Graph, Region, Rule, RuleKind, Story, list};

/// The model checker that `report.md` names.
pub const CHECKER: &str = "tla-checker";
/// Above this many states, the chart draws only the bug paths.
pub const CHART_STATES: usize = 500;

const KEPT: u8 = 0;
const BLANKED: u8 = 1;
const DROPPED: u8 = 2;
const CODED: u8 = 3;
const JOINS: u8 = 4;
const WORD_JOINER: u32 = 0x2060;
/// Character pairs that Mermaid's renderer turns into something else, so the second is coded.
const REWRITTEN: [(char, char); 2] = [('\u{fb02}', '\u{b0}'), ('\u{b6}', '\u{df}')];
const SAFE_PUNCTUATION: &str = " !'()+,-./=?[]\"_|@{}:\\^%<>";
const TITLE_OPEN: &str = "\u{fb02}\u{b0}\u{b0}";
const TITLE_CLOSE: &str = "\u{b6}\u{df}";
const LESS_THAN: u32 = 60;
const BREAKS: &str = "breaks";
const MAY_BREAK: &str = "mayBreak";
const BUG_PATH: &str = "bugPath";
const REPEATS: &str = "repeats";
const MARK_STYLES: [(&str, &str); 2] = [
    (
        BREAKS,
        "fill:#ffecee,stroke:#e72e3b,stroke-width:2.5px,color:#cd2834",
    ),
    (
        MAY_BREAK,
        "fill:#fff3e6,stroke:#e8730c,stroke-width:2.5px,color:#b85a06",
    ),
];

static LETTER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\p{L}$").expect("valid regex"));
static NUMBER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\p{N}$").expect("valid regex"));
static DIRECTION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)(direction)\s+(LR|RL|TB|BT)").expect("valid regex"));
static C4: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"C4(Container|Component|Dynamic|Deployment)").expect("valid regex")
});

fn is_class(c: char, class: &Regex) -> bool {
    class.is_match(c.encode_utf8(&mut [0; 4]))
}

fn letter_or_number(c: char) -> bool {
    is_class(c, &LETTER) || is_class(c, &NUMBER)
}

fn kind_of(c: char) -> u8 {
    let kind = if c == ' ' {
        KEPT
    } else if c.is_whitespace() {
        BLANKED
    } else if c == '\0' || ('\u{80}'..='\u{9f}').contains(&c) {
        DROPPED
    } else if letter_or_number(c) || SAFE_PUNCTUATION.contains(c) {
        KEPT
    } else {
        CODED
    };
    if REWRITTEN.iter().any(|&(_, second)| second == c) {
        kind | JOINS
    } else {
        kind
    }
}

/// Upstream's `code`: each character Mermaid would misread, as `reference` writes its code point.
fn code(text: &str, reference: &dyn Fn(u32) -> String) -> String {
    let mut encoded = String::with_capacity(text.len());
    let mut last: Option<char> = None;
    for c in text.chars() {
        let kind = kind_of(c);
        if kind == DROPPED {
            continue;
        }
        let joined = kind & JOINS != 0
            && REWRITTEN
                .iter()
                .any(|&(first, second)| second == c && last == Some(first));
        if joined {
            encoded.push_str(&reference(WORD_JOINER));
        }
        match kind & !JOINS {
            KEPT => encoded.push(c),
            BLANKED => encoded.push(' '),
            _ => encoded.push_str(&reference(u32::from(c))),
        }
        last = Some(c);
    }
    let encoded = encoded.replace(
        "marker-end=\"",
        &format!("marker-end={}\"", reference(WORD_JOINER)),
    );
    let chars: Vec<char> = encoded.chars().collect();
    let mut out = String::with_capacity(encoded.len());
    for (at, &c) in chars.iter().enumerate() {
        let next = chars.get(at + 1).copied();
        let before = at.checked_sub(1).map(|before| chars[before]);
        let hazard = match c {
            ':' => match next {
                None | Some(':') => true,
                Some(_) => chars[at + 1..]
                    .iter()
                    .take_while(|c| !c.is_whitespace())
                    .any(|&c| c == '#'),
            },
            '\\' => next.is_some_and(|next| next.eq_ignore_ascii_case(&'n')),
            '%' => next == Some('%'),
            '<' => next.is_some_and(|next| is_class(next, &LETTER) || "/!?".contains(next)),
            '_' => !next.is_some_and(letter_or_number) || !before.is_some_and(letter_or_number),
            _ => false,
        };
        if hazard {
            out.push_str(&reference(u32::from(c)));
        } else {
            out.push(c);
        }
    }
    out
}

/// Upstream's `esc`: a label as Mermaid text that draws as written.
pub fn esc(text: &str, quoted: bool) -> String {
    let plain = code(text, &|point| format!("#{point};"));
    let out = if quoted {
        plain.replace('"', "#34;")
    } else {
        plain
    };
    if out.trim().is_empty() {
        return "#32;".to_owned();
    }
    let turned = DIRECTION.replace_all(&out, "${1}#32;${2}");
    let mut opened = String::with_capacity(turned.len());
    let mut chars = turned.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '[' && chars.peek() == Some(&'[') {
            opened.push_str("#91;");
        } else {
            opened.push(c);
        }
    }
    C4.replace_all(&opened, "C#52;${1}").into_owned()
}

fn coded_title(title: &str) -> String {
    code(title, &|point| format!("{TITLE_OPEN}{point}{TITLE_CLOSE}"))
        .replace('<', &format!("{TITLE_OPEN}{LESS_THAN}{TITLE_CLOSE}"))
}

fn or(names: impl IntoIterator<Item = String>) -> String {
    let mut names: Vec<String> = names.into_iter().collect();
    names.sort();
    names.join(" or ")
}

#[derive(Debug, Clone)]
struct Edge {
    from: Vec<String>,
    start: bool,
    to: Vec<String>,
    label: Option<String>,
}

fn within(parent: &[String], path: &[String]) -> bool {
    path.starts_with(parent)
}

/// Upstream's `drawnEdges`: the region's arrows, with the arrows into a parent state that all
/// come the same way drawn to the parent, and from the parent's start to each state they reach.
fn drawn_edges(region: &Region) -> Vec<Edge> {
    let mut out: Vec<Edge> = region
        .states
        .iter()
        .filter(|state| state.start)
        .map(|state| Edge {
            from: Vec::new(),
            start: true,
            to: state.path.clone(),
            label: None,
        })
        .collect();
    out.extend(region.steps.iter().map(|step| Edge {
        from: step.from.clone(),
        start: false,
        to: step.to.clone(),
        label: Some(match &step.when {
            Some(when) => format!("{} [{when}]", step.label),
            None => step.label.clone(),
        }),
    }));
    let mut parents: Vec<Vec<String>> = Vec::new();
    for state in &region.states {
        for end in 1..state.path.len() {
            let prefix = state.path[..end].to_vec();
            if !parents.contains(&prefix) {
                parents.push(prefix);
            }
        }
    }
    parents.sort_by_key(Vec::len);
    for parent in parents {
        let into: Vec<usize> = (0..out.len())
            .filter(|&at| {
                let edge = &out[at];
                edge.to.len() > parent.len()
                    && within(&parent, &edge.to)
                    && !within(&parent, &edge.from)
            })
            .collect();
        let Some(&first) = into.first() else {
            continue;
        };
        let way_in = |edge: &Edge| (edge.start, edge.from.clone());
        if into
            .iter()
            .any(|&at| way_in(&out[at]) != way_in(&out[first]))
        {
            continue;
        }
        let one = into.len() == 1;
        let entering: Vec<Edge> = into.iter().map(|&at| out[at].clone()).collect();
        let mut kept: Vec<Edge> = out
            .iter()
            .enumerate()
            .filter(|(at, _)| !into.contains(at))
            .map(|(_, edge)| edge.clone())
            .collect();
        let replaced = iter::once(Edge {
            to: parent.clone(),
            label: if one { entering[0].label.clone() } else { None },
            ..entering[0].clone()
        })
        .chain(entering.iter().map(|edge| Edge {
            from: parent.clone(),
            start: true,
            to: edge.to.clone(),
            label: if one { None } else { edge.label.clone() },
        }));
        kept.splice(first..first, replaced);
        out = kept;
    }
    out
}

struct Writer<'a> {
    chart: &'a Chart,
    next: usize,
    marks: Vec<String>,
    used: HashSet<&'static str>,
    used_colors: HashSet<String>,
    breaks: BTreeSet<String>,
    may_break: BTreeSet<String>,
}

impl Writer<'_> {
    fn id(&mut self, ids: &mut HashMap<Vec<String>, String>, path: &[String]) -> String {
        if let Some(id) = ids.get(path) {
            return id.clone();
        }
        let id = format!("s{}", self.next);
        self.next += 1;
        ids.insert(path.to_vec(), id.clone());
        id
    }

    fn line(
        &mut self,
        edge: &Edge,
        indent: &str,
        ids: &mut HashMap<Vec<String>, String>,
    ) -> String {
        let from = if edge.start {
            "[*]".to_owned()
        } else {
            self.id(ids, &edge.from)
        };
        let to = self.id(ids, &edge.to);
        let label = edge
            .label
            .as_deref()
            .map_or_else(String::new, |label| format!(": {}", esc(label, false)));
        format!("{indent}{from} --> {to}{label}")
    }

    fn region(&mut self, region: &Region) -> Vec<String> {
        let mut ids = HashMap::new();
        let mut out = Vec::new();
        let drawn = drawn_edges(region);
        let below: Vec<&ChartState> = region.states.iter().collect();
        self.tree(&[], "  ", &below, &drawn, &mut ids, &mut out);
        for edge in &drawn {
            if !edge.start || edge.from.is_empty() {
                let line = self.line(edge, "  ", &mut ids);
                out.push(line);
            }
        }
        out
    }

    fn tree(
        &mut self,
        prefix: &[String],
        indent: &str,
        below: &[&ChartState],
        drawn: &[Edge],
        ids: &mut HashMap<Vec<String>, String>,
        out: &mut Vec<String>,
    ) {
        let mut heads: Vec<(&str, Vec<&ChartState>)> = Vec::new();
        for &state in below {
            let head = state.path[prefix.len()].as_str();
            match heads.iter_mut().find(|(known, _)| *known == head) {
                Some((_, under)) => under.push(state),
                None => heads.push((head, vec![state])),
            }
        }
        for (head, under) in heads {
            let path = [prefix, &[head.to_owned()]].concat();
            let (inner, leaves): (Vec<&ChartState>, Vec<&ChartState>) = under
                .into_iter()
                .partition(|state| state.path.len() > path.len());
            if !inner.is_empty() {
                let id = self.id(ids, &path);
                out.push(format!("{indent}state \"{}\" as {id} {{", esc(head, true)));
                let deeper = format!("{indent}  ");
                self.tree(&path, &deeper, &inner, drawn, ids, out);
                for edge in drawn.iter().filter(|edge| edge.start && edge.from == path) {
                    let line = self.line(edge, &deeper, ids);
                    out.push(line);
                }
                out.push(format!("{indent}}}"));
            } else if let Some(leaf) = leaves.last() {
                let id = self.id(ids, &leaf.path);
                out.push(format!("{indent}{id}: {}", esc(head, false)));
                self.mark(&id, leaf);
            }
        }
    }

    fn mark(&mut self, id: &str, leaf: &ChartState) {
        let mark = (!leaf.breaks.is_empty() && !leaf.works).then(|| {
            if leaf.breaks.iter().any(|(_, always)| *always) {
                BREAKS
            } else {
                MAY_BREAK
            }
        });
        if let Some(mark) = mark {
            let rules = if mark == BREAKS {
                &mut self.breaks
            } else {
                &mut self.may_break
            };
            rules.extend(leaf.breaks.iter().map(|(rule, _)| rule.name.clone()));
        }
        let color = leaf.group.as_ref().and_then(|group| {
            self.chart
                .colors
                .iter()
                .find(|(name, _)| name == group)
                .map(|(_, color)| color.clone())
        });
        if let Some(color) = color {
            self.marks.push(format!("  class {id} {color}"));
            self.used_colors.insert(color);
        }
        let trail = [
            mark,
            leaf.lead.then_some(BUG_PATH),
            leaf.repeats.then_some(REPEATS),
        ];
        for class in trail.into_iter().flatten() {
            self.used.insert(class);
            self.marks.push(format!("  class {id} {class}"));
        }
    }
}

/// Upstream's `mermaidLines`.
pub fn mermaid_lines(chart: &Chart) -> Vec<String> {
    let mut writer = Writer {
        chart,
        next: 0,
        marks: Vec::new(),
        used: HashSet::new(),
        used_colors: HashSet::new(),
        breaks: BTreeSet::new(),
        may_break: BTreeSet::new(),
    };
    let body = match chart.regions.as_slice() {
        [region] => writer.region(region),
        regions => {
            let mut body = vec!["  state \"At the same time\" as all {".to_owned()];
            for (index, region) in regions.iter().enumerate() {
                if index > 0 {
                    body.push("    --".to_owned());
                }
                body.push(format!(
                    "    state \"{}\" as r{index} {{",
                    esc(&region.name, true)
                ));
                body.extend(
                    writer
                        .region(region)
                        .into_iter()
                        .map(|line| format!("    {line}")),
                );
                body.push("    }".to_owned());
            }
            body.push("  }".to_owned());
            body
        }
    };
    let mut legend: Vec<(String, String)> = chart
        .colors
        .iter()
        .filter(|(_, color)| writer.used_colors.contains(color))
        .cloned()
        .collect();
    let marked = [
        (format!("Breaks {}", or(writer.breaks.clone())), BREAKS),
        (
            format!("Breaks {} in some cases", or(writer.may_break.clone())),
            MAY_BREAK,
        ),
        (
            format!("Path to the {} bug", or(chart.paths.clone())),
            BUG_PATH,
        ),
        (
            format!("Repeats forever, so {} breaks", or(chart.loops.clone())),
            REPEATS,
        ),
    ];
    legend.extend(
        marked
            .into_iter()
            .filter(|(_, class)| writer.used.contains(class))
            .map(|(text, class)| (text, class.to_owned())),
    );
    let mut lines = Vec::new();
    let title = chart.title.as_deref().map(coded_title);
    if let Some(title) = title.filter(|title| !title.is_empty()) {
        lines.extend([
            "---".to_owned(),
            format!("title: {}", Json::String(title)),
            "---".to_owned(),
        ]);
    }
    lines.push("stateDiagram-v2".to_owned());
    if chart.regions.len() > 1 {
        lines.push("  direction LR".to_owned());
    }
    if !legend.is_empty() {
        lines.push("  state \"Legend\" as legend {".to_owned());
        for (index, (text, _)) in legend.iter().enumerate() {
            lines.push(format!("    lg{index}: {}", esc(text, false)));
        }
        lines.push("  }".to_owned());
        for (index, (_, class)) in legend.iter().enumerate() {
            lines.push(format!("  class lg{index} {class}"));
        }
    }
    lines.extend(body);
    for (class, style) in MARK_STYLES {
        if writer.used.contains(class) {
            lines.push(format!("  classDef {class} {style}"));
        }
    }
    lines.extend(writer.marks);
    lines
}

/// How a rule came out of the checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Holds,
    /// Broken: the file with the counterexample, if the command wrote one.
    Broken(Option<String>),
}

#[derive(Debug, Clone)]
pub struct Verdict {
    pub rule: Rule,
    pub outcome: Outcome,
    /// A `PROPERTY` that tla-checker checks only in the initial states.
    pub initial_only: bool,
}

/// What `report.md` reports on, beside the chart.
pub struct ReportInput<'a> {
    pub module: &'a str,
    pub graph: &'a Graph,
    /// With more states than the chart budget, how many the checker reached: the chart then
    /// draws only the bug paths.
    pub over_budget: Option<usize>,
    pub verdicts: &'a [Verdict],
    pub constrained: bool,
    /// `VIEW` and `SYMMETRY`, where the config has them.
    pub merged: &'a [&'a str],
}

/// The count as upstream's `toLocaleString("en-US")` writes it: 12,345.
pub fn grouped(count: usize) -> String {
    let digits = count.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (at, digit) in digits.chars().enumerate() {
        if at > 0 && (digits.len() - at).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

fn forever(path: &[(Option<String>, String)], stutters: bool) -> String {
    let mut quoted: Vec<String> = Vec::new();
    for (_, state) in path {
        let state = format!("\"{state}\"");
        if !quoted.contains(&state) {
            quoted.push(state);
        }
    }
    let first = quoted.first().cloned().unwrap_or_default();
    if stutters {
        return format!("The run stops in {first} forever.");
    }
    match quoted.as_slice() {
        [one] => format!("The run stays in {one} forever."),
        runs => format!("The run loops through {} forever.", list(runs, "and")),
    }
}

/// Upstream's `report`.
pub fn report(
    input: &ReportInput,
    found: &[Bug],
    chart: Option<&Chart>,
    stories: &[Story],
) -> String {
    let graph = input.graph;
    let (size, arrows) = chart.map_or((0, 0), |chart| {
        chart
            .regions
            .iter()
            .fold((0, 0), |(states, arrows), region| {
                (states + region.states.len(), arrows + region.steps.len())
            })
    });
    let past = graph.states.iter().filter(|state| state.past).count();
    let past_steps = graph
        .steps
        .iter()
        .filter(|step| graph.states[step.to].past)
        .count();
    let includes = |count: usize| match (chart, count) {
        (None, _) => "",
        (Some(_), 1) => ", and the chart includes it",
        (Some(_), _) => ", and the chart includes them",
    };
    let mut out = vec![format!("# {}", input.module), String::new()];
    out.push(match input.over_budget {
        Some(distinct) => format!(
            "{CHECKER} reached {} states, more than the chart budget of {CHART_STATES}, so {}.",
            grouped(distinct),
            if chart.is_some() {
                format!("the chart draws only the bug paths: {size} states and {arrows} arrows")
            } else {
                "the command wrote no chart.mmd".to_owned()
            }
        ),
        None => format!(
            "{CHECKER} reached {} states and {} steps. The chart draws {size} states and {arrows} arrows.",
            graph.states.len() - past,
            graph.steps.len() - past_steps
        ),
    });
    if input.over_budget.is_none() && graph.states.len() == past {
        out.push(format!(
            "Every initial state is outside the constraints, so {CHECKER} explores none of them."
        ));
    }
    if past > 0 {
        let ends = if past == 1 {
            "1 state outside the constraints ends".to_owned()
        } else {
            format!("{past} states outside the constraints each end")
        };
        out.push(format!(
            "{ends} a rule's path{}. {CHECKER} checks the rules in a state outside the constraints, but it does not explore past it.",
            includes(past)
        ));
    }
    if let Some(chart) = chart {
        if chart.inside > 0 {
            out.push(format!(
                "The chart does not draw {} steps that stay in one chart state.",
                chart.inside
            ));
        }
        if chart.quiet > 0 {
            out.push(format!(
                "The view hides {} steps, so the chart does not draw them.",
                chart.quiet
            ));
        }
    }
    let deadlock_broken = input.verdicts.iter().any(|verdict| {
        verdict.rule.kind == RuleKind::Deadlock && verdict.outcome != Outcome::Holds
    });
    if input.over_budget.is_none() && input.constrained && deadlock_broken {
        out.push(format!(
            "The chart marks only the deadlock that {CHECKER} reports. Under a CONSTRAINT, a state with no step in the chart can still have steps that the constraint leaves out, and {CHECKER} does not count it as a deadlock."
        ));
    }
    if let Some(chart) = chart {
        if let Some(lie) = &chart.lie {
            out.push(format!(
                "{lie} So the chart draws parent states in place of regions."
            ));
        }
        out.extend(chart.notes.iter().cloned());
        if !input.merged.is_empty() {
            let merged: Vec<String> = input.merged.iter().map(|&key| key.to_owned()).collect();
            out.push(format!(
                "With {}, {CHECKER} keeps one representative for each group of states that it counts as the same. An arrow can lead to the representative rather than to the state that the step reaches.",
                list(&merged, "and")
            ));
        }
    }
    for (bug, story) in found.iter().zip(stories) {
        let steps = match bug.path.len() {
            1 => "1 step".to_owned(),
            count => format!("{count} steps"),
        };
        out.push(String::new());
        out.push(format!("## {} breaks", bug.rule.name));
        out.push(if bug.rule.kind == RuleKind::Property {
            format!(
                "{CHECKER}'s counterexample is in {}. It has {steps}:",
                counterexample_file(&bug.rule.name)
            )
        } else {
            format!("The shortest path has {steps}:")
        });
        for (index, (step, state)) in story.iter().enumerate() {
            match step {
                Some(step) => out.push(format!("{index}. {step}: {state}")),
                None => out.push(format!("{index}. {state}")),
            }
        }
        if let Some(at) = bug.loop_at {
            out.push(forever(story.get(at..).unwrap_or_default(), bug.stutters));
        }
    }
    let drawn: Vec<&Rule> = found.iter().map(|bug| &bug.rule).collect();
    let mut holds = Vec::new();
    for verdict in input.verdicts {
        match &verdict.outcome {
            Outcome::Holds => holds.push(verdict.rule.name.clone()),
            Outcome::Broken(_) if drawn.contains(&&verdict.rule) => {}
            Outcome::Broken(Some(file)) => out.extend([
                String::new(),
                format!("## {} breaks", verdict.rule.name),
                format!("{CHECKER} found a counterexample. It is in {file}."),
            ]),
            Outcome::Broken(None) => out.extend([
                String::new(),
                format!("## {} breaks", verdict.rule.name),
                format!(
                    "{CHECKER} found states outside the constraints that break it, but kept no path to one. Shrink the model or loosen the CONSTRAINT to see one."
                ),
            ]),
        }
    }
    if !holds.is_empty() {
        out.extend([
            String::new(),
            "## Rules that hold".to_owned(),
            holds.join(", "),
        ]);
    }
    for verdict in input.verdicts {
        if verdict.outcome == Outcome::Holds && verdict.initial_only {
            out.push(format!(
                "{CHECKER} checked {} only in the initial states, because it has no [], <>, or ~>. List it as an INVARIANT to check every state.",
                verdict.rule.name
            ));
        }
    }
    out.join("\n")
}

/// The file a `PROPERTY`'s counterexample goes in.
pub fn counterexample_file(rule: &str) -> String {
    format!("{rule}.out")
}
