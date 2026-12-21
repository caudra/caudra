//! Upstream's chart passes for `statechart SPEC.tla`: walk the checked graph in a fixed order,
//! find each rule's shortest bug path, label states and steps through the view, draw one chart
//! per region, check that the regions tell the model's truth, and lift shared steps to parent
//! states. Each function follows the upstream pass of the same name.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;
use std::{iter, mem};

use regex::Regex;

use super::model::Vars;
use super::view::{Said, Shape, View};

static LABEL_SLIP: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\bundefined\b|\bNaN\b|\[object Object\]").expect("valid regex"));

/// What kind of rule a state breaks, ordered as upstream sorts their names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum RuleKind {
    Deadlock,
    Invariant,
    Property,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Rule {
    pub kind: RuleKind,
    pub name: String,
}

/// One state of the graph the chart draws.
#[derive(Debug, Clone)]
pub struct GraphState {
    pub vars: Vars,
    /// The state's name without a view, as TLC prints it.
    pub name: String,
    /// The state in TLA+, for messages.
    pub text: String,
    pub start: bool,
    pub breaks: Vec<Rule>,
    /// The rules whose path ends here, for a state past a `CONSTRAINT`.
    pub ends: Vec<Rule>,
    /// Reached past a `CONSTRAINT`: checked, but not explored.
    pub past: bool,
}

#[derive(Debug, Clone)]
pub struct GraphStep {
    pub from: usize,
    pub to: usize,
    pub action: String,
}

#[derive(Debug, Default)]
pub struct Graph {
    pub states: Vec<GraphState>,
    pub steps: Vec<GraphStep>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PathStep {
    pub state: usize,
    pub step: usize,
}

/// A rule's bug: the path from a start state to where the rule breaks. A `PROPERTY` bug may
/// repeat its states from `loop_at` on forever.
#[derive(Debug, Clone)]
pub struct Bug {
    pub rule: Rule,
    pub start: usize,
    pub path: Vec<PathStep>,
    pub loop_at: Option<usize>,
    pub stutters: bool,
}

impl Bug {
    pub fn seq(&self) -> Vec<usize> {
        iter::once(self.start)
            .chain(self.path.iter().map(|step| step.state))
            .collect()
    }

    /// The states the bug repeats forever, in path order, each once.
    fn looped(&self) -> Vec<usize> {
        let Some(at) = self.loop_at else {
            return Vec::new();
        };
        let mut states: Vec<usize> = Vec::new();
        for state in self.seq().into_iter().skip(at) {
            if !states.contains(&state) {
                states.push(state);
            }
        }
        states
    }
}

pub struct Walk {
    pub name_rank: Vec<usize>,
    pub action_rank: Vec<usize>,
    pub depth: Vec<Option<usize>>,
    /// The step that first reaches each state.
    pub via: Vec<Option<usize>>,
    pub reached: Vec<usize>,
    pub starts: Vec<usize>,
}

/// Upstream's `walk`: a breadth-first search from the start states by name, taking each state's
/// steps by action name and then by the name of the state they reach.
pub fn walk(graph: &Graph) -> Walk {
    let count = graph.states.len();
    let mut names: Vec<&str> = graph.states.iter().map(|s| s.name.as_str()).collect();
    names.sort_unstable();
    names.dedup();
    let name_rank: Vec<usize> = graph
        .states
        .iter()
        .map(|state| names.partition_point(|name| *name < state.name.as_str()))
        .collect();
    let mut actions: Vec<&str> = graph.steps.iter().map(|s| s.action.as_str()).collect();
    actions.sort_unstable();
    actions.dedup();
    let action_rank: Vec<usize> = graph
        .steps
        .iter()
        .map(|step| actions.partition_point(|action| *action < step.action.as_str()))
        .collect();
    let mut out: Vec<Vec<usize>> = vec![Vec::new(); count];
    for (index, step) in graph.steps.iter().enumerate() {
        out[step.from].push(index);
    }
    for steps in &mut out {
        steps.sort_by_key(|&j| (action_rank[j], name_rank[graph.steps[j].to]));
    }
    let mut starts: Vec<usize> = (0..count).filter(|&i| graph.states[i].start).collect();
    starts.sort_by_key(|&i| name_rank[i]);
    let mut depth = vec![None; count];
    let mut via = vec![None; count];
    let mut reached = Vec::with_capacity(count);
    for &start in &starts {
        depth[start] = Some(0);
        reached.push(start);
    }
    let mut next = 0;
    while let Some(&state) = reached.get(next) {
        next += 1;
        let deeper = depth[state].unwrap_or_default() + 1;
        for &j in &out[state] {
            let to = graph.steps[j].to;
            if depth[to].is_some() {
                continue;
            }
            depth[to] = Some(deeper);
            via[to] = Some(j);
            reached.push(to);
        }
    }
    Walk {
        name_rank,
        action_rank,
        depth,
        via,
        reached,
        starts,
    }
}

/// The order the chart draws states in: by depth from a start state, then by name. `rank` is each
/// state's place in it.
pub struct Order {
    pub order: Vec<usize>,
    pub rank: Vec<usize>,
}

pub fn draw_order(walk: &Walk) -> Order {
    let deepest = walk
        .depth
        .iter()
        .flatten()
        .max()
        .copied()
        .unwrap_or_default();
    let mut order: Vec<usize> = (0..walk.depth.len()).collect();
    order.sort_by_key(|&i| (walk.depth[i].unwrap_or(deepest + 1), walk.name_rank[i]));
    let mut rank = vec![0; order.len()];
    for (place, &state) in order.iter().enumerate() {
        rank[state] = place;
    }
    Order { order, rank }
}

/// Upstream's `bugs`: for each rule, the walk's path to the first state it reaches that breaks it.
pub fn bugs(graph: &Graph, walk: &Walk) -> Vec<Bug> {
    let mut ends: HashMap<&Rule, usize> = HashMap::new();
    for (index, state) in graph.states.iter().enumerate() {
        for rule in &state.ends {
            ends.insert(rule, index);
        }
    }
    let mut first: Vec<(&Rule, usize)> = Vec::new();
    for &index in &walk.reached {
        let state = &graph.states[index];
        let rules = if state.past {
            &state.ends
        } else {
            &state.breaks
        };
        for rule in rules {
            if !first.iter().any(|(known, _)| *known == rule)
                && ends.get(rule).copied().unwrap_or(index) == index
            {
                first.push((rule, index));
            }
        }
    }
    first
        .into_iter()
        .map(|(rule, end)| {
            let mut path = Vec::new();
            let mut start = end;
            while let Some(j) = walk.via[start] {
                let step = &graph.steps[j];
                path.push(PathStep {
                    state: step.to,
                    step: j,
                });
                start = step.from;
            }
            path.reverse();
            Bug {
                rule: rule.clone(),
                start,
                path,
                loop_at: None,
                stutters: false,
            }
        })
        .collect()
}

pub fn is_label(text: &str) -> bool {
    !text.is_empty() && !LABEL_SLIP.is_match(text)
}

/// `items` joined as upstream's `list` does: "a, b and c".
pub fn list(items: &[String], and: &str) -> String {
    match items {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} {and} {last}", rest.join(", ")),
    }
}

/// What the view answers for every state and step: each region's name, each state's path in each
/// region, each step's label, `None` for a hidden step, and each state's group.
#[derive(Clone)]
pub struct Answers {
    pub names: Vec<String>,
    pub shapes: Vec<Vec<Vec<String>>>,
    pub labels: Vec<Option<String>>,
    pub groups: Vec<Option<String>>,
}

/// Upstream's `ask`. The view's states must already be loaded, by index.
pub fn ask(graph: &Graph, view: Option<&View>) -> Result<Answers, String> {
    let state_view = view.filter(|view| view.has_state());
    let mut shapes: Vec<Shape> = Vec::with_capacity(graph.states.len());
    for (index, state) in graph.states.iter().enumerate() {
        let shape = match state_view {
            Some(view) => match view.state(index)? {
                Said::Answer(shape) => shape,
                Said::Bad(bad) => return Err(bad_state(&bad, &state.text)),
            },
            None if is_label(&state.name) => vec![(String::new(), vec![state.name.clone()])],
            None => {
                return Err(bad_state(
                    &serde_json::Value::String(state.name.clone()).to_string(),
                    &state.text,
                ));
            }
        };
        shapes.push(shape);
    }
    let names: Vec<String> = shapes.first().map_or_else(
        || vec![String::new()],
        |shape| shape.iter().map(|(name, _)| name.clone()).collect(),
    );
    for (shape, state) in shapes.iter().zip(&graph.states) {
        let regions: Vec<String> = shape.iter().map(|(name, _)| name.clone()).collect();
        if regions != names {
            return Err(format!(
                "The view's state() returned the regions {} for one state and {} for the state {}. Return the same regions for every state.",
                names.join(", "),
                regions.join(", "),
                state.text
            ));
        }
    }
    let step_view = view.filter(|view| view.has_step());
    let mut labels = Vec::with_capacity(graph.steps.len());
    for step in &graph.steps {
        let label = match step_view {
            Some(view) => match view.step(&step.action, step.from, step.to)? {
                Said::Answer(label) => label,
                Said::Bad(bad) => {
                    return Err(format!(
                        "The view's step() returned {bad} for the step {}.",
                        step.action
                    ));
                }
            },
            None if is_label(&step.action) => Some(step.action.clone()),
            None => {
                return Err(format!(
                    "The view's step() returned {} for the step {}.",
                    serde_json::Value::String(step.action.clone()),
                    step.action
                ));
            }
        };
        labels.push(label);
    }
    let mut groups = vec![None; graph.states.len()];
    if let Some(view) = view.filter(|view| view.has_group()) {
        for (index, group) in groups.iter_mut().enumerate() {
            *group = match view.group(index)? {
                Said::Answer(group) => group,
                Said::Bad(bad) => {
                    return Err(format!(
                        "The view's group() returned {bad}, which colors does not name. Give each group a color in colors."
                    ));
                }
            };
        }
    }
    Ok(Answers {
        names,
        shapes: shapes
            .into_iter()
            .map(|shape| shape.into_iter().map(|(_, path)| path).collect())
            .collect(),
        labels,
        groups,
    })
}

fn bad_state(bad: &str, text: &str) -> String {
    format!(
        "The view's state() returned {bad} for the state {text}. Return a string, an array of strings, or an object of those."
    )
}

/// Upstream's `asParents`: the regions folded into one chart, each region's states one level of
/// parent states, named after the region.
pub fn as_parents(answers: &Answers) -> Answers {
    let shapes = answers
        .shapes
        .iter()
        .map(|shape| {
            vec![
                answers
                    .names
                    .iter()
                    .zip(shape)
                    .flat_map(|(name, path)| {
                        path.iter().map(move |label| format!("{name} {label}"))
                    })
                    .collect(),
            ]
        })
        .collect();
    Answers {
        names: vec![String::new()],
        shapes,
        ..answers.clone()
    }
}

/// The view's answers arranged for drawing: per region, each state's kind, the index of its
/// distinct path, and the drawn steps in drawing order.
pub struct Labels {
    pub names: Vec<String>,
    /// Per region, each kind's path.
    pub paths: Vec<Vec<Vec<String>>>,
    /// Per region, each state's kind.
    pub kinds: Vec<Vec<usize>>,
    pub drawn: Vec<Option<String>>,
    pub groups: Vec<Option<String>>,
    /// The steps the chart draws, by where they leave from, where they go, and their action.
    pub sorted: Vec<usize>,
    pub path_steps: Vec<bool>,
    /// The labels of steps that change more than one region at once.
    pub together: HashSet<String>,
    pub notes: Vec<String>,
}

impl Labels {
    fn combo(&self, state: usize) -> Vec<usize> {
        self.kinds.iter().map(|kinds| kinds[state]).collect()
    }

    fn label(&self, step: usize) -> &str {
        self.drawn[step].as_deref().unwrap_or_default()
    }
}

/// Upstream's `labelGraph`.
pub fn label_graph(
    graph: &Graph,
    walk: &Walk,
    answers: &Answers,
    rank: &[usize],
    found: &[Bug],
) -> Result<Labels, String> {
    let regions = answers.names.len();
    let mut paths: Vec<Vec<Vec<String>>> = vec![Vec::new(); regions];
    let mut kinds: Vec<Vec<usize>> = vec![Vec::with_capacity(graph.states.len()); regions];
    for (region, (paths, kinds)) in paths.iter_mut().zip(&mut kinds).enumerate() {
        let mut seen: HashMap<&[String], usize> = HashMap::new();
        for shape in &answers.shapes {
            let path = shape[region].as_slice();
            let kind = *seen.entry(path).or_insert_with(|| {
                paths.push(path.to_vec());
                paths.len() - 1
            });
            kinds.push(kind);
        }
    }
    let mut path_steps = vec![false; graph.steps.len()];
    for bug in found {
        for step in &bug.path {
            path_steps[step.step] = true;
        }
    }
    for bug in found {
        let mut hidden = bug
            .path
            .iter()
            .map(|step| step.step)
            .find(|&j| answers.labels[j].is_none());
        if hidden.is_none() {
            let looped = bug.looped();
            hidden = (0..graph.steps.len()).find(|&j| {
                let step = &graph.steps[j];
                looped.contains(&step.from)
                    && !looped.contains(&step.to)
                    && answers.labels[j].is_none()
            });
        }
        if let Some(j) = hidden {
            return Err(unlabeled(graph, j, bug));
        }
    }
    let mut sorted: Vec<usize> = (0..graph.steps.len())
        .filter(|&j| answers.labels[j].is_some())
        .collect();
    sorted.sort_by_key(|&j| {
        let step = &graph.steps[j];
        (rank[step.from], rank[step.to], walk.action_rank[j])
    });
    let mut changes: Vec<(String, Vec<bool>, Vec<String>)> = Vec::new();
    if regions > 1 {
        for &j in &sorted {
            let step = &graph.steps[j];
            let text = answers.labels[j].clone().unwrap_or_default();
            let at = match changes.iter().position(|(known, ..)| *known == text) {
                Some(at) => at,
                None => {
                    changes.push((text, vec![false; regions], Vec::new()));
                    changes.len() - 1
                }
            };
            let (_, changed, sets) = &mut changes[at];
            let mut names = Vec::new();
            for region in 0..regions {
                if kinds[region][step.from] != kinds[region][step.to] {
                    names.push(answers.names[region].clone());
                    changed[region] = true;
                }
            }
            if names.len() > 1 {
                let set = list(&names, "and");
                if !sets.contains(&set) {
                    sets.push(set);
                }
            }
        }
    }
    let together: HashSet<String> = changes
        .iter()
        .filter(|(_, _, sets)| !sets.is_empty())
        .map(|(text, ..)| text.clone())
        .collect();
    let mut notes = Vec::new();
    for (text, changed, sets) in &changes {
        let names: Vec<String> = (0..regions)
            .filter(|&region| changed[region])
            .map(|region| answers.names[region].clone())
            .collect();
        if names.len() < 2 {
            continue;
        }
        if sets.is_empty() {
            notes.push(format!(
                "The step {text} changes only one of {} at a time.",
                list(&names, "and")
            ));
            continue;
        }
        let sets = if sets.len() > 1 {
            format!("{},", sets.join(", or "))
        } else {
            sets[0].clone()
        };
        notes.push(format!("The step {text} changes {sets} at the same time."));
    }
    Ok(Labels {
        names: answers.names.clone(),
        paths,
        kinds,
        drawn: answers.labels.clone(),
        groups: answers.groups.clone(),
        sorted,
        path_steps,
        together,
        notes,
    })
}

fn unlabeled(graph: &Graph, step: usize, bug: &Bug) -> String {
    let step = &graph.steps[step];
    let (before, after) = (&graph.states[step.from].vars, &graph.states[step.to].vars);
    let changed: Vec<&str> = after
        .iter()
        .filter(|(name, value)| before.get(name.as_str()) != Some(value))
        .map(|(name, _)| name.as_str())
        .collect();
    let changed = if changed.is_empty() {
        "nothing".to_owned()
    } else {
        changed.join(", ")
    };
    let leaves = if bug.loop_at.is_some() {
        " or leaves its loop"
    } else {
        ""
    };
    format!(
        "The view's step() returned null for the step {} that changes {changed}. It is on the path to the {} bug{leaves}, so label it.",
        step.action, bug.rule.name
    )
}

/// When an arrow of one region can be taken, by the kinds of the other regions in their order.
#[derive(Debug, Clone)]
pub enum Condition {
    And(Vec<HashSet<usize>>),
    Or(Vec<HashSet<usize>>),
    Tuples(HashSet<Vec<usize>>),
}

impl Condition {
    fn holds(&self, others: &[usize]) -> bool {
        match self {
            Self::And(sets) => others
                .iter()
                .zip(sets)
                .all(|(kind, set)| set.contains(kind)),
            Self::Or(sets) => others
                .iter()
                .zip(sets)
                .any(|(kind, set)| set.contains(kind)),
            Self::Tuples(tuples) => tuples.contains(others),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Arrow {
    pub from: usize,
    pub to: usize,
    pub label: String,
    pub condition: Condition,
}

#[derive(Debug, Clone)]
pub struct ChartState {
    pub kind: usize,
    pub path: Vec<String>,
    pub start: bool,
    pub members: Vec<usize>,
    pub works: bool,
    pub lead: bool,
    pub repeats: bool,
    /// Each rule a member breaks, and whether every member breaks it.
    pub breaks: Vec<(Rule, bool)>,
    pub group: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ChartStep {
    pub from: Vec<String>,
    pub to: Vec<String>,
    pub label: String,
    pub when: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Region {
    pub name: String,
    pub states: Vec<ChartState>,
    pub steps: Vec<ChartStep>,
    pub arrows: Vec<Arrow>,
}

#[derive(Debug, Clone)]
pub struct Chart {
    pub title: Option<String>,
    pub regions: Vec<Region>,
    pub notes: Vec<String>,
    /// Steps that stay in one chart state, which the chart does not draw.
    pub inside: usize,
    /// Steps the view hides.
    pub quiet: usize,
    pub colors: Vec<(String, String)>,
    pub paths: Vec<String>,
    pub loops: Vec<String>,
    /// Why the regions could not be drawn, so the chart draws parent states instead.
    pub lie: Option<String>,
}

struct Move {
    from: usize,
    to: usize,
    text: String,
    steps: Vec<usize>,
}

/// Upstream's `drawRegions`.
pub fn draw_regions(
    graph: &Graph,
    labels: &Labels,
    order: &[usize],
    found: &[Bug],
    view: Option<&View>,
) -> Result<Chart, String> {
    let count = graph.states.len();
    let regions_count = labels.names.len();
    let mut lead = vec![false; count];
    let mut looped = vec![false; count];
    for bug in found {
        let seq = bug.seq();
        let lead_end = bug.loop_at.unwrap_or(seq.len()).min(seq.len());
        for &state in &seq[..lead_end] {
            lead[state] = true;
        }
        for state in bug.looped() {
            looped[state] = true;
        }
    }
    let is_loop = |j: usize| regions_count == 1 && labels.path_steps[j];
    let stays = |j: usize| {
        let step = &graph.steps[j];
        labels
            .kinds
            .iter()
            .all(|kinds| kinds[step.from] == kinds[step.to])
    };
    let inside = labels
        .sorted
        .iter()
        .filter(|&&j| stays(j) && !is_loop(j))
        .count();
    let mut dirty: Vec<(Vec<usize>, usize)> = Vec::new();
    let mut dirty_combos: HashSet<Vec<usize>> = HashSet::new();
    for &state in order {
        if !graph.states[state].breaks.is_empty() {
            let combo = labels.combo(state);
            if dirty_combos.insert(combo.clone()) {
                dirty.push((combo, state));
            }
        }
    }
    let clean: Vec<bool> = (0..count)
        .map(|state| dirty.is_empty() || !dirty_combos.contains(&labels.combo(state)))
        .collect();
    let mut regions: Vec<Region> = Vec::with_capacity(regions_count);
    let mut positions: Vec<Vec<usize>> = Vec::with_capacity(regions_count);
    for (region, name) in labels.names.iter().enumerate() {
        let kinds = &labels.kinds[region];
        let paths = &labels.paths[region];
        let mut states: Vec<ChartState> = Vec::new();
        let mut position: Vec<Option<usize>> = vec![None; paths.len()];
        for &state in order {
            let kind = kinds[state];
            let at = *position[kind].get_or_insert_with(|| {
                states.push(ChartState {
                    kind,
                    path: paths[kind].clone(),
                    start: false,
                    members: Vec::new(),
                    works: false,
                    lead: false,
                    repeats: false,
                    breaks: Vec::new(),
                    group: None,
                });
                states.len() - 1
            });
            let drawn = &mut states[at];
            drawn.start |= graph.states[state].start;
            drawn.works |= clean[state];
            drawn.lead |= lead[state];
            drawn.repeats |= looped[state];
            drawn.members.push(state);
        }
        refuse_parent_states(&states, name)?;
        for drawn in &mut states {
            let mut rules: Vec<Rule> = Vec::new();
            for &member in &drawn.members {
                for rule in &graph.states[member].breaks {
                    if !rules.contains(rule) {
                        rules.push(rule.clone());
                    }
                }
            }
            rules.sort_by(|a, b| a.name.cmp(&b.name).then(a.kind.cmp(&b.kind)));
            drawn.breaks = rules
                .into_iter()
                .map(|rule| {
                    let always = drawn
                        .members
                        .iter()
                        .all(|&member| graph.states[member].breaks.contains(&rule));
                    (rule, always)
                })
                .collect();
            let mut groups: Vec<&Option<String>> = Vec::new();
            for &member in &drawn.members {
                let group = &labels.groups[member];
                if !groups.contains(&group) {
                    groups.push(group);
                }
            }
            drawn.group = match groups.as_slice() {
                [group] => (*group).clone(),
                _ => None,
            };
        }
        let mut moves: Vec<Move> = Vec::new();
        for &j in &labels.sorted {
            let step = &graph.steps[j];
            let (from, to) = (kinds[step.from], kinds[step.to]);
            if from == to && !is_loop(j) {
                continue;
            }
            let text = labels.label(j);
            let at = match moves
                .iter()
                .position(|known| known.from == from && known.to == to && known.text == text)
            {
                Some(at) => at,
                None => {
                    moves.push(Move {
                        from,
                        to,
                        text: text.to_owned(),
                        steps: Vec::new(),
                    });
                    moves.len() - 1
                }
            };
            if regions_count > 1 {
                moves[at].steps.push(j);
            }
        }
        let place: Vec<usize> = position
            .into_iter()
            .map(Option::unwrap_or_default)
            .collect();
        let (arrows, whens) = arrows_of(graph, labels, region, &states, &place, &moves);
        let steps = arrows
            .iter()
            .zip(whens)
            .map(|(arrow, when)| ChartStep {
                from: paths[arrow.from].clone(),
                to: paths[arrow.to].clone(),
                label: arrow.label.clone(),
                when: if arrow.label.ends_with(']') {
                    None
                } else {
                    when
                },
            })
            .collect();
        regions.push(Region {
            name: name.clone(),
            states,
            steps,
            arrows,
        });
        positions.push(place);
    }
    let mut hidden: Vec<(usize, usize)> = Vec::new();
    for (combo, _) in &dirty {
        let drawn: Vec<(usize, usize)> = combo
            .iter()
            .enumerate()
            .map(|(region, &kind)| (region, positions[region][kind]))
            .collect();
        if drawn
            .iter()
            .all(|&(region, at)| regions[region].states[at].works)
        {
            hidden.extend(drawn);
        }
    }
    for (region, at) in hidden {
        regions[region].states[at].works = false;
    }
    let mut paths = Vec::new();
    let mut loops = Vec::new();
    for bug in found {
        if bug.loop_at != Some(0) {
            paths.push(bug.rule.name.clone());
        }
        if bug.loop_at.is_some() {
            loops.push(bug.rule.name.clone());
        }
    }
    Ok(Chart {
        title: view.and_then(|view| view.title.clone()),
        regions,
        notes: labels.notes.clone(),
        inside,
        quiet: graph.steps.len() - labels.sorted.len(),
        colors: view.map(|view| view.colors.clone()).unwrap_or_default(),
        paths,
        loops,
        lie: None,
    })
}

fn refuse_parent_states(states: &[ChartState], name: &str) -> Result<(), String> {
    let parents: HashSet<&[String]> = states
        .iter()
        .flat_map(|state| (1..state.path.len()).map(move |end| &state.path[..end]))
        .collect();
    match states
        .iter()
        .find(|state| parents.contains(state.path.as_slice()))
    {
        Some(state) => Err(format!(
            "The view's state() returned {} both as a state and as a parent state{}. Give that state a child name of its own.",
            state.path.join(" / "),
            if name.is_empty() {
                String::new()
            } else {
                format!(" in {name}")
            }
        )),
        None => Ok(()),
    }
}

/// Each move of one region as an arrow, with the condition on the other regions that it needs,
/// and that condition in words.
fn arrows_of(
    graph: &Graph,
    labels: &Labels,
    region: usize,
    states: &[ChartState],
    place: &[usize],
    moves: &[Move],
) -> (Vec<Arrow>, Vec<Option<String>>) {
    let others: Vec<usize> = (0..labels.names.len())
        .filter(|&other| other != region)
        .collect();
    if others.is_empty() {
        let arrows = moves
            .iter()
            .map(|step| Arrow {
                from: step.from,
                to: step.to,
                label: step.text.clone(),
                condition: Condition::And(Vec::new()),
            })
            .collect();
        return (arrows, vec![None; moves.len()]);
    }
    let two = others.len() == 1;
    let tuple = |state: usize| -> Vec<usize> {
        others
            .iter()
            .map(|&other| labels.kinds[other][state])
            .collect()
    };
    let words = |other: usize, kinds: &[usize]| {
        let mut texts: Vec<String> = kinds
            .iter()
            .map(|&kind| labels.paths[other][kind].join(" / "))
            .collect();
        texts.sort();
        texts.join(if two { " or " } else { ", " })
    };
    let is = |other: usize, kinds: &[usize]| {
        if two {
            format!("when {}", words(other, kinds))
        } else {
            let one_of = if kinds.len() > 1 { "one of " } else { "" };
            format!("{} is {one_of}{}", labels.names[other], words(other, kinds))
        }
    };
    let is_not = |other: usize, kinds: &[usize]| {
        if two {
            format!("unless {}", words(other, kinds))
        } else {
            let not = if kinds.len() > 1 { "none of" } else { "not" };
            format!("{} is {not} {}", labels.names[other], words(other, kinds))
        }
    };
    let mut arrows = Vec::with_capacity(moves.len());
    let mut whens = Vec::with_capacity(moves.len());
    for step in moves {
        let ok: HashSet<Vec<usize>> = step
            .steps
            .iter()
            .map(|&j| tuple(graph.steps[j].from))
            .collect();
        let mut seen: Vec<Vec<usize>> = Vec::new();
        for &member in &states[place[step.from]].members {
            let found = tuple(member);
            if !seen.contains(&found) {
                seen.push(found);
            }
        }
        let mut all: Vec<Vec<usize>> = vec![Vec::new(); others.len()];
        let mut and: Vec<HashSet<usize>> = vec![HashSet::new(); others.len()];
        let mut untaken: Vec<HashSet<usize>> = vec![HashSet::new(); others.len()];
        for found in &seen {
            let taken = ok.contains(found);
            for (at, &kind) in found.iter().enumerate() {
                if !all[at].contains(&kind) {
                    all[at].push(kind);
                }
                if taken {
                    and[at].insert(kind);
                } else {
                    untaken[at].insert(kind);
                }
            }
        }
        let or: Vec<Vec<usize>> = all
            .iter()
            .zip(&untaken)
            .map(|(values, untaken)| {
                values
                    .iter()
                    .copied()
                    .filter(|kind| !untaken.contains(kind))
                    .collect()
            })
            .collect();
        let fits = |condition: &Condition| {
            seen.iter()
                .all(|found| condition.holds(found) == ok.contains(found))
        };
        let and_holds = Condition::And(and.clone());
        let or_holds = Condition::Or(
            or.iter()
                .map(|kinds| kinds.iter().copied().collect())
                .collect(),
        );
        let (condition, when) = if fits(&and_holds) {
            let mut parts = Vec::new();
            for (at, &other) in others.iter().enumerate() {
                let no: Vec<usize> = all[at]
                    .iter()
                    .copied()
                    .filter(|kind| !and[at].contains(kind))
                    .collect();
                if no.is_empty() {
                    continue;
                }
                let mut taken: Vec<usize> = and[at].iter().copied().collect();
                taken.sort_unstable();
                parts.push(if taken.len() <= no.len() {
                    is(other, taken.as_slice())
                } else {
                    is_not(other, no.as_slice())
                });
            }
            let when = match parts.as_slice() {
                [] => None,
                [part] if two => Some(part.clone()),
                parts => Some(format!("when {}", parts.join(" and "))),
            };
            (and_holds, when)
        } else if fits(&or_holds) {
            let parts: Vec<String> = others
                .iter()
                .zip(&or)
                .filter(|(_, kinds)| !kinds.is_empty())
                .map(|(&other, kinds)| is(other, kinds.as_slice()))
                .collect();
            (or_holds, Some(format!("when {}", parts.join(" or "))))
        } else {
            (Condition::Tuples(ok), None)
        };
        arrows.push(Arrow {
            from: step.from,
            to: step.to,
            label: step.text.clone(),
            condition,
        });
        whens.push(when);
    }
    (arrows, whens)
}

/// Upstream's `regionsLie`: why the regions do not combine back into exactly the model's steps,
/// or `None` when they do.
pub fn regions_lie(
    regions: &[Region],
    labels: &Labels,
    graph: &Graph,
    walk: &Walk,
    order: &[usize],
) -> Option<String> {
    if labels.names.len() < 2 {
        return None;
    }
    let words = |combo: &[usize]| {
        combo
            .iter()
            .enumerate()
            .map(|(region, &kind)| {
                format!(
                    "{} {}",
                    labels.names[region],
                    labels.paths[region][kind].join(" / ")
                )
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mut product: Vec<Vec<usize>> = vec![Vec::new()];
    for region in regions {
        product = product
            .iter()
            .flat_map(|combo| {
                region
                    .states
                    .iter()
                    .filter(|state| state.start)
                    .map(move |state| [combo.as_slice(), &[state.kind]].concat())
            })
            .collect();
    }
    let real_starts: HashSet<Vec<usize>> = walk.starts.iter().map(|&s| labels.combo(s)).collect();
    if let Some(combo) = product.iter().find(|combo| !real_starts.contains(*combo)) {
        return Some(format!(
            "The regions chart starts at {}, where the model never starts.",
            words(combo.as_slice())
        ));
    }
    for (region, drawn) in regions.iter().enumerate() {
        if let Some(arrow) = drawn
            .arrows
            .iter()
            .find(|arrow| matches!(arrow.condition, Condition::Tuples(_)))
        {
            return Some(format!(
                "In {}, {} from {} depends on the other regions in a way that one \"and\" or \"or\" condition cannot say.",
                labels.names[region],
                arrow.label,
                labels.paths[region][arrow.from].join(" / ")
            ));
        }
    }
    type Moved = (Vec<usize>, String, Vec<usize>);
    let add = |moves: &mut Vec<Moved>, known: &mut HashSet<Moved>, moved: Moved| {
        if known.insert(moved.clone()) {
            moves.push(moved);
        }
    };
    let (mut real, mut real_known) = (Vec::new(), HashSet::new());
    for &j in &labels.sorted {
        let step = &graph.steps[j];
        let (before, after) = (labels.combo(step.from), labels.combo(step.to));
        if before != after {
            add(
                &mut real,
                &mut real_known,
                (before, labels.label(j).to_owned(), after),
            );
        }
    }
    let mut combos: Vec<Vec<usize>> = Vec::new();
    let mut combos_known: HashSet<Vec<usize>> = HashSet::new();
    for &state in order {
        let combo = labels.combo(state);
        if combos_known.insert(combo.clone()) {
            combos.push(combo);
        }
    }
    let (mut drawn, mut drawn_known) = (Vec::new(), HashSet::new());
    for combo in &combos {
        let mut enabled: Vec<(&str, Vec<(usize, &Arrow)>)> = Vec::new();
        for (region, chart) in regions.iter().enumerate() {
            let rest: Vec<usize> = combo
                .iter()
                .enumerate()
                .filter(|&(other, _)| other != region)
                .map(|(_, &kind)| kind)
                .collect();
            for arrow in &chart.arrows {
                if arrow.from != combo[region] || !arrow.condition.holds(&rest) {
                    continue;
                }
                match enabled.iter_mut().find(|(text, _)| *text == arrow.label) {
                    Some((_, list)) => list.push((region, arrow)),
                    None => enabled.push((arrow.label.as_str(), vec![(region, arrow)])),
                }
            }
        }
        for (text, list) in enabled {
            let groups: Vec<Vec<(usize, &Arrow)>> = if labels.together.contains(text) {
                let mut by_region: Vec<(usize, Vec<(usize, &Arrow)>)> = Vec::new();
                for &(region, arrow) in &list {
                    match by_region.iter_mut().find(|(known, _)| *known == region) {
                        Some((_, options)) => options.push((region, arrow)),
                        None => by_region.push((region, vec![(region, arrow)])),
                    }
                }
                let mut groups: Vec<Vec<(usize, &Arrow)>> = vec![Vec::new()];
                for (_, options) in &by_region {
                    groups = groups
                        .iter()
                        .flat_map(|group| {
                            options
                                .iter()
                                .map(move |&option| [group.as_slice(), &[option]].concat())
                        })
                        .collect();
                }
                groups
            } else {
                list.iter().map(|&moved| vec![moved]).collect()
            };
            for group in groups {
                let mut to = combo.clone();
                for (region, arrow) in group {
                    to[region] = arrow.to;
                }
                add(
                    &mut drawn,
                    &mut drawn_known,
                    (combo.clone(), text.to_owned(), to),
                );
            }
        }
    }
    if let Some((from, text, to)) = drawn.iter().find(|moved| !real_known.contains(*moved)) {
        return Some(format!(
            "The regions chart lets {} go to {} by {text}, which the model never does.",
            words(from.as_slice()),
            words(to.as_slice())
        ));
    }
    real.iter()
        .find(|moved| !drawn_known.contains(*moved))
        .map(|(from, text, to)| {
            format!(
                "The model goes from {} to {} by {text}, which the regions chart cannot show.",
                words(from.as_slice()),
                words(to.as_slice())
            )
        })
}

/// Upstream's `loopCheck`: refuses a chart that draws a step out of a bug's loop that the loop
/// cannot take there.
pub fn loop_check(
    chart: &Chart,
    labels: &Labels,
    graph: &Graph,
    found: &[Bug],
) -> Result<(), String> {
    if chart.loops.is_empty() {
        return Ok(());
    }
    let mut steps_from: HashMap<usize, Vec<usize>> = HashMap::new();
    for &j in &labels.sorted {
        steps_from.entry(graph.steps[j].from).or_default().push(j);
    }
    let arrows_from: Vec<HashMap<usize, Vec<&Arrow>>> = chart
        .regions
        .iter()
        .map(|region| {
            let mut out: HashMap<usize, Vec<&Arrow>> = HashMap::new();
            for arrow in &region.arrows {
                out.entry(arrow.from).or_default().push(arrow);
            }
            out
        })
        .collect();
    for bug in found.iter().filter(|bug| bug.loop_at.is_some()) {
        let looped = bug.looped();
        let in_loop: HashSet<Vec<usize>> = looped.iter().map(|&s| labels.combo(s)).collect();
        let mut twins_of: HashMap<Vec<usize>, Vec<usize>> = HashMap::new();
        for &state in &looped {
            twins_of.entry(labels.combo(state)).or_default().push(state);
        }
        for &state in &looped {
            let combo = labels.combo(state);
            let twins = twins_of.get(&combo).map(Vec::as_slice).unwrap_or_default();
            for (region, name) in labels.names.iter().enumerate() {
                let takes = |arrow: &Arrow| {
                    twins.iter().any(|twin| {
                        steps_from.get(twin).is_some_and(|steps| {
                            steps.iter().any(|&j| {
                                labels.label(j) == arrow.label
                                    && labels.kinds[region][graph.steps[j].to] == arrow.to
                            })
                        })
                    })
                };
                let rest: Vec<usize> = combo
                    .iter()
                    .enumerate()
                    .filter(|&(other, _)| other != region)
                    .map(|(_, &kind)| kind)
                    .collect();
                let arrows = arrows_from[region]
                    .get(&combo[region])
                    .map(Vec::as_slice)
                    .unwrap_or_default();
                for &arrow in arrows {
                    if !arrow.condition.holds(&rest) {
                        continue;
                    }
                    let mut next = combo.clone();
                    next[region] = arrow.to;
                    if !in_loop.contains(&next) && !takes(arrow) {
                        let name = if name.is_empty() {
                            String::new()
                        } else {
                            format!("{name} ")
                        };
                        return Err(format!(
                            "The chart draws the step {} out of {name}{}, but the {} loop cannot take it there. Show in a label what stops it.",
                            arrow.label,
                            labels.paths[region][arrow.from].join(" / "),
                            bug.rule.name
                        ));
                    }
                }
            }
        }
    }
    Ok(())
}

/// Upstream's `liftToParents`: a step that leaves every state under a parent state the same way
/// leaves from the parent instead.
fn lift_to_parents(states: &[ChartState], steps: Vec<ChartStep>) -> Vec<ChartStep> {
    let mut prefixes: Vec<(Vec<String>, usize)> = Vec::new();
    let mut leaves: HashMap<Vec<String>, usize> = HashMap::new();
    for state in states {
        for depth in 1..state.path.len() {
            let prefix = state.path[..depth].to_vec();
            let under = leaves.entry(prefix.clone()).or_default();
            if *under == 0 {
                prefixes.push((prefix, depth));
            }
            *under += 1;
        }
    }
    if prefixes.is_empty() {
        return steps;
    }
    let mut leaving: HashMap<&[String], Vec<usize>> = HashMap::new();
    for (index, step) in steps.iter().enumerate() {
        let same = step
            .from
            .iter()
            .zip(&step.to)
            .take_while(|(from, to)| from == to)
            .count();
        for depth in 1..step.from.len() {
            if depth <= same && depth < step.to.len() {
                continue;
            }
            let prefix = &step.from[..depth];
            if leaves.contains_key(prefix) {
                leaving.entry(prefix).or_default().push(index);
            }
        }
    }
    prefixes.sort_by_key(|(_, depth)| *depth);
    let mut removed = vec![false; steps.len()];
    let mut lifted: Vec<ChartStep> = Vec::new();
    for (prefix, _) in &prefixes {
        let mut groups: Vec<Vec<usize>> = Vec::new();
        for &index in leaving
            .get(prefix.as_slice())
            .map(Vec::as_slice)
            .unwrap_or_default()
        {
            if removed[index] {
                continue;
            }
            let step = &steps[index];
            match groups.iter_mut().find(|group| {
                let first = &steps[group[0]];
                first.label == step.label && first.when == step.when && first.to == step.to
            }) {
                Some(group) => group.push(index),
                None => groups.push(vec![index]),
            }
        }
        let under = leaves.get(prefix).copied().unwrap_or_default();
        for group in groups {
            if under < 2 || group.len() < under {
                continue;
            }
            for &index in &group {
                removed[index] = true;
            }
            lifted.push(ChartStep {
                from: prefix.clone(),
                ..steps[group[0]].clone()
            });
        }
    }
    steps
        .iter()
        .zip(&removed)
        .filter(|(_, removed)| !**removed)
        .map(|(step, _)| step.clone())
        .chain(lifted)
        .collect()
}

/// Upstream's `lift`: lifts steps to parent states, then merges the steps between the same two
/// states into one arrow, "a or b".
pub fn lift(mut chart: Chart) -> Chart {
    for region in &mut chart.regions {
        let steps = mem::take(&mut region.steps);
        let mut merged: Vec<ChartStep> = Vec::new();
        for step in lift_to_parents(&region.states, steps) {
            match merged.iter_mut().find(|known| {
                known.from == step.from && known.to == step.to && known.when == step.when
            }) {
                Some(known) => {
                    known.label.push_str(" or ");
                    known.label.push_str(&step.label);
                }
                None => merged.push(step),
            }
        }
        region.steps = merged;
    }
    chart
}

/// One bug's story: each step's label, `None` for the start, and the state it reaches, in words.
pub type Story = Vec<(Option<String>, String)>;

/// Upstream's `storiesOf`, with each state as `report.md` words it.
pub fn stories_of(graph: &Graph, found: &[Bug], labels: &Labels) -> Result<Vec<Story>, String> {
    let words = |state: usize| {
        labels
            .names
            .iter()
            .enumerate()
            .map(|(region, name)| {
                let path = labels.paths[region][labels.kinds[region][state]].join(" / ");
                if name.is_empty() {
                    path
                } else {
                    format!("{name} {path}")
                }
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    found
        .iter()
        .map(|bug| {
            let mut story = vec![(None, words(bug.start))];
            for step in &bug.path {
                let Some(label) = labels.drawn[step.step].clone() else {
                    return Err(unlabeled(graph, step.step, bug));
                };
                story.push((Some(label), words(step.state)));
            }
            Ok(story)
        })
        .collect()
}

/// Upstream's `project`: the chart of the graph, in regions when they tell the truth and as parent
/// states when they do not, and each bug's story.
pub fn project(
    graph: &Graph,
    walk: &Walk,
    view: Option<&View>,
    found: &[Bug],
) -> Result<(Chart, Vec<Story>), String> {
    let order = draw_order(walk);
    let answers = ask(graph, view)?;
    let first = label_graph(graph, walk, &answers, &order.rank, found)?;
    let first_chart = draw_regions(graph, &first, &order.order, found, view)?;
    let lie = regions_lie(&first_chart.regions, &first, graph, walk, &order.order);
    let stories = stories_of(graph, found, &first)?;
    let (labels, mut chart) = match &lie {
        Some(_) => {
            let parents = label_graph(graph, walk, &as_parents(&answers), &order.rank, found)?;
            let chart = draw_regions(graph, &parents, &order.order, found, view)?;
            (parents, chart)
        }
        None => (first, first_chart),
    };
    loop_check(&chart, &labels, graph, found)?;
    chart.lie = lie;
    Ok((lift(chart), stories))
}
