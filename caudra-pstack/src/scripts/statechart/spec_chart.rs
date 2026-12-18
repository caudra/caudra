//! Upstream's `statechart SPEC.tla [--config FILE] [--view FILE] [--out DIR]`: checks the spec with
//! tla-checker in place of TLC, and writes its state graph as one Mermaid chart, `report.md`, and
//! the counterexample of each broken `PROPERTY`, in a folder that must be new or empty.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::process;
use std::sync::Arc;

use tla_checker::ast::State;

use super::check::split_rules;
use super::cli::{
    CFG_EXTENSION, CONFIG, CannotFinish, NOT_AS_EXPECTED, OUT, Report, SPEC_EXTENSION,
};
use super::model::{Explored, Lasso, ModelError, check_property, explore_view, first_deadlock};
use super::passes::{
    Bug, Graph, GraphState, GraphStep, PathStep, Rule, RuleKind, bugs, project, walk,
};
use super::render::{
    CHART_STATES, Outcome, ReportInput, Verdict, counterexample_file, mermaid_lines, report,
};
use super::view::View;
use crate::host::Host;

pub const USAGE: &str = "statechart SPEC.tla [--config FILE] [--view FILE] [--out DIR]";
pub const HELP: &str = r#"SPEC.tla
  Checks SPEC.tla with tla-checker and draws its state graph as one Mermaid chart. Each INVARIANT
  and PROPERTY in the config is a rule, and so is NoDeadlock unless the config says
  CHECK_DEADLOCK FALSE. Up to 500 states, the chart draws every state and step, and marks the
  states that break a rule and the shortest path to each. Above 500 states, it draws only the
  paths to the broken rules. The command refuses ACTION_CONSTRAINT.

  --config FILE      The config. Default: SPEC.cfg beside the spec.
  --view FILE        A JavaScript module with the reader's words for the chart. It may export
                     state(vars), step(action, from, to), group(vars), colors, and title.
                     state() returns a string for a flat chart, an array of strings for parent
                     states, or an object of those for parallel regions. step() returns the
                     arrow's label, or null to hide the step. colors gives each group blue,
                     orange, purple, yellow, teal, tan, or pink. A sequence in vars is an object
                     keyed from "1", and a set an array. The view runs in a sandbox and cannot
                     import other modules.
  --out DIR          The output folder, which must be new or empty. Default: SPEC-chart beside the
                     spec.

  It writes chart.mmd, report.md, and RULE.out with the counterexample of each broken PROPERTY,
  then prints report.md. A chart is Mermaid source: show it in a ```mermaid block to see it drawn.
  It writes files, so plan mode refuses it.
  Exit codes: 0 when every rule holds, 1 when a rule breaks, 2 when the command cannot finish.
  Only exits 0 and 1 write the output folder."#;

const OUT_SUFFIX: &str = "-chart";
const VIEW: &str = "--view";
const FLAGS: [&str; 3] = [CONFIG, VIEW, OUT];
const CHART_FILE: &str = "chart.mmd";
const REPORT_FILE: &str = "report.md";
const PROPERTY_CFG: &str = ".property.cfg";
const NO_DEADLOCK: &str = "NoDeadlock";
const CHECK_DEADLOCK: &str = "CHECK_DEADLOCK";
/// The action name of a step that tla-checker cannot name.
const UNNAMED_ACTION: &str = "Next";
const VIEW_SECTION: &str = "VIEW";
const SYMMETRY_SECTION: &str = "SYMMETRY";
const SYMMETRY_PROPERTY: &str =
    "Checking PROPERTY with SYMMETRY can give an incorrect verdict. Run without SYMMETRY.";
const STAGE_ATTEMPTS: usize = 1_000;

/// The command line of `statechart SPEC.tla`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpecArgs {
    pub spec: String,
    pub config: String,
    pub view: Option<String>,
    pub out: String,
}

impl SpecArgs {
    /// The files the command reads.
    pub fn reads(&self) -> Vec<String> {
        [Some(&self.spec), Some(&self.config), self.view.as_ref()]
            .into_iter()
            .flatten()
            .cloned()
            .collect()
    }
}

pub fn parse(argv: &[String]) -> Result<SpecArgs, String> {
    let mut spec = None;
    let mut values: HashMap<&str, String> = HashMap::new();
    let mut words = argv.iter();
    while let Some(word) = words.next() {
        if let Some(&flag) = FLAGS.iter().find(|&&flag| flag == word) {
            let value = words
                .next()
                .ok_or_else(|| format!("{flag} needs a value."))?;
            values.insert(flag, value.clone());
        } else if word.starts_with('-') {
            return Err(format!("Unknown option {word}."));
        } else if spec.is_none() {
            spec = Some(word.clone());
        } else {
            return Err("Give one SPEC.tla.".to_owned());
        }
    }
    let spec = spec.ok_or("Give one SPEC.tla.")?;
    let stem = spec.strip_suffix(SPEC_EXTENSION).unwrap_or(&spec);
    Ok(SpecArgs {
        config: values
            .remove(CONFIG)
            .unwrap_or_else(|| format!("{stem}{CFG_EXTENSION}")),
        view: values.remove(VIEW),
        out: values
            .remove(OUT)
            .unwrap_or_else(|| format!("{stem}{OUT_SUFFIX}")),
        spec,
    })
}

pub fn run(host: &dyn Host, args: &SpecArgs, report: &mut Report) -> Result<i32, CannotFinish> {
    if !host.resolve(&args.config).exists() {
        return Err(CannotFinish::new(format!(
            "Cannot find the config {}. Pass {CONFIG} FILE.",
            args.config
        )));
    }
    let dest = output_folder(&host.resolve(&args.out), &args.out)?;
    let view = args
        .view
        .as_deref()
        .map(|shown| View::load(&host.resolve(shown), shown))
        .transpose()
        .map_err(CannotFinish::new)?;
    let stage = Stage::create(&dest)?;
    let (text, code) = write_chart(host, args, view.as_ref(), &stage.path)?;
    stage.publish(&dest, &args.out)?;
    report.say(&format!("{text}\nWrote {}", args.out));
    Ok(code)
}

/// Upstream's output folder check: it must be new or empty, and not a broken link.
fn output_folder(path: &Path, shown: &str) -> Result<PathBuf, CannotFinish> {
    let refused =
        |why: String| CannotFinish::new(format!("{shown} {why} Pass {OUT} with a new folder."));
    match fs::read_dir(path) {
        Ok(entries) => {
            let first = entries
                .filter_map(Result::ok)
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .min();
            match first {
                Some(first) => Err(refused(format!(
                    "is not empty. It has {first}. The command writes only to a new or empty folder."
                ))),
                None => Ok(fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())),
            }
        }
        Err(error) if error.kind() == ErrorKind::NotFound => {
            if fs::symlink_metadata(path).is_ok() {
                return Err(refused(
                    "cannot be the output folder. It is a broken link.".to_owned(),
                ));
            }
            Ok(path.to_path_buf())
        }
        Err(error) => Err(refused(format!("cannot be the output folder. {error}."))),
    }
}

/// The hidden folder a run writes in, beside the output folder, which it removes unless the run
/// renamed it into place.
struct Stage {
    path: PathBuf,
}

impl Stage {
    fn create(dest: &Path) -> Result<Self, CannotFinish> {
        let mut base = dest.parent().unwrap_or(Path::new(""));
        while !base.as_os_str().is_empty() && !base.exists() {
            base = base.parent().unwrap_or(Path::new(""));
        }
        let name = dest
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let cannot = |error: io::Error| {
            CannotFinish::new(format!(
                "cannot make a work folder beside {}: {error}",
                dest.display()
            ))
        };
        for attempt in 0..STAGE_ATTEMPTS {
            let path = base.join(format!(".{name}.statechart-{}-{attempt}", process::id()));
            match fs::create_dir(&path) {
                Ok(()) => return Ok(Self { path }),
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
                Err(error) => return Err(cannot(error)),
            }
        }
        Err(cannot(io::Error::from(ErrorKind::AlreadyExists)))
    }

    fn publish(&self, dest: &Path, shown: &str) -> Result<(), CannotFinish> {
        let cannot = |error: io::Error| CannotFinish::new(format!("cannot write {shown}: {error}"));
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent).map_err(cannot)?;
        }
        match fs::rename(&self.path, dest) {
            Ok(()) => Ok(()),
            Err(error)
                if matches!(
                    error.kind(),
                    ErrorKind::DirectoryNotEmpty | ErrorKind::AlreadyExists
                ) =>
            {
                let first = fs::read_dir(dest)
                    .into_iter()
                    .flatten()
                    .filter_map(Result::ok)
                    .map(|entry| entry.file_name().to_string_lossy().into_owned())
                    .min()
                    .unwrap_or_default();
                Err(CannotFinish::new(format!(
                    "{} appeared while the check ran, so the command wrote nothing. Pass {OUT} with a new folder.",
                    Path::new(shown).join(first).display()
                )))
            }
            Err(error) => Err(cannot(error)),
        }
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Checks the spec, and writes the chart, the report, and the counterexamples in `folder`.
/// Returns the report and the exit code.
fn write_chart(
    host: &dyn Host,
    args: &SpecArgs,
    view: Option<&View>,
    folder: &Path,
) -> Result<(String, i32), CannotFinish> {
    let spec = host.resolve(&args.spec);
    let cfg = host.resolve(&args.config);
    let failed = |error: ModelError| CannotFinish::new(format!("{}: {error}", args.spec));
    let cannot_write = |path: &Path, error: io::Error| {
        CannotFinish::new(format!("cannot write {}: {error}", path.display()))
    };
    let explored = explore_view(&spec, &cfg).map_err(failed)?;
    let written = fs::read_to_string(&cfg)
        .map_err(|error| CannotFinish::new(format!("{}: {error}", args.config)))?;
    let cfg_rules = split_rules(&written);
    if explored.cfg.symmetry.is_some() && !cfg_rules.properties.is_empty() {
        return Err(CannotFinish::new(SYMMETRY_PROPERTY.to_owned()));
    }
    let invariants: Vec<Rule> = explored
        .invariants
        .iter()
        .map(|name| Rule {
            kind: RuleKind::Invariant,
            name: name.to_string(),
        })
        .collect();
    let deadlock = if explored.deadlock {
        let taken = cfg_rules.names().any(|name| name == NO_DEADLOCK);
        let rule = Rule {
            kind: RuleKind::Deadlock,
            name: if taken { CHECK_DEADLOCK } else { NO_DEADLOCK }.to_owned(),
        };
        Some((rule, first_deadlock(&spec, &cfg).map_err(failed)?))
    } else {
        None
    };
    let mut properties = Vec::new();
    if !cfg_rules.properties.is_empty() {
        let property_cfg = folder.join(PROPERTY_CFG);
        for name in &cfg_rules.properties {
            let text = format!("{}PROPERTY {name}\n", cfg_rules.without_rules);
            fs::write(&property_cfg, text).map_err(|error| cannot_write(&property_cfg, error))?;
            let rule = Rule {
                kind: RuleKind::Property,
                name: name.clone(),
            };
            properties.push((rule, check_property(&spec, &property_cfg).map_err(failed)?));
        }
        fs::remove_file(&property_cfg).map_err(|error| cannot_write(&property_cfg, error))?;
    }
    let invariant_paths: Vec<(&Rule, Option<Lasso>)> = invariants
        .iter()
        .enumerate()
        .filter(|&(index, _)| explored.broken[index] > 0)
        .map(|(index, rule)| (rule, first_path(&explored, index)))
        .collect();
    let broken: Vec<(&Rule, Option<&Lasso>)> = invariant_paths
        .iter()
        .map(|(rule, path)| (*rule, path.as_ref()))
        .chain(
            deadlock
                .iter()
                .filter_map(|(rule, path)| path.as_ref().map(|path| (rule, Some(path)))),
        )
        .collect();
    let constrained = !explored.cfg.constraints.is_empty();
    let over_budget = explored.graph.states.len() > CHART_STATES;
    let (graph, found) = if over_budget {
        let mut paths = PathGraph::new(&explored);
        let mut found: Vec<Bug> = broken
            .iter()
            .filter_map(|(rule, path)| path.and_then(|path| paths.bug(rule, path)))
            .collect();
        found.sort_by_key(|bug| bug.path.len());
        for (rule, check) in &properties {
            found.extend(
                check
                    .lasso
                    .as_ref()
                    .and_then(|lasso| paths.trace(rule, lasso)),
            );
        }
        (paths.graph, found)
    } else {
        let mut graph = full_graph(&explored, &invariants);
        let mut past = HashMap::new();
        for (rule, path) in &broken {
            if rule.kind == RuleKind::Deadlock && !constrained {
                dead_ends(&mut graph, rule);
            }
            if let Some(path) = path {
                add_past(&mut graph, &mut past, &explored, &invariants, rule, path);
            }
        }
        let mut found = bugs(&graph, &walk(&graph));
        found.sort_by_key(|bug| bug.path.len());
        for (rule, check) in &properties {
            found.extend(
                check
                    .lasso
                    .as_ref()
                    .and_then(|lasso| graph_lasso(&graph, &explored, rule, lasso)),
            );
        }
        (graph, found)
    };
    let walked = walk(&graph);
    let drawn = if found.is_empty() && over_budget {
        None
    } else {
        if let Some(view) = view {
            let vars: Vec<_> = graph
                .states
                .iter()
                .map(|state| state.vars.clone())
                .collect();
            view.load_states(&vars).map_err(CannotFinish::new)?;
        }
        Some(project(&graph, &walked, view, &found).map_err(CannotFinish::new)?)
    };
    let mut verdicts: Vec<Verdict> = invariants
        .iter()
        .enumerate()
        .map(|(index, rule)| Verdict {
            rule: rule.clone(),
            outcome: if explored.broken[index] > 0 {
                Outcome::Broken(None)
            } else {
                Outcome::Holds
            },
            initial_only: false,
        })
        .collect();
    verdicts.extend(deadlock.iter().map(|(rule, path)| Verdict {
        rule: rule.clone(),
        outcome: match path {
            Some(_) => Outcome::Broken(None),
            None => Outcome::Holds,
        },
        initial_only: false,
    }));
    for (rule, check) in &properties {
        let outcome = match &check.lasso {
            Some(lasso) => {
                let file = counterexample_file(&rule.name);
                let path = folder.join(&file);
                fs::write(&path, behavior(&explored, lasso))
                    .map_err(|error| cannot_write(&path, error))?;
                Outcome::Broken(Some(file))
            }
            None => Outcome::Holds,
        };
        verdicts.push(Verdict {
            rule: rule.clone(),
            outcome,
            initial_only: check.initial_only,
        });
    }
    let merged: Vec<&str> = [
        explored.cfg.view.is_some().then_some(VIEW_SECTION),
        explored.cfg.symmetry.is_some().then_some(SYMMETRY_SECTION),
    ]
    .into_iter()
    .flatten()
    .collect();
    let module = Path::new(&args.spec)
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default();
    let input = ReportInput {
        module: &module,
        graph: &graph,
        over_budget: over_budget.then_some(explored.graph.states.len()),
        verdicts: &verdicts,
        constrained,
        merged: &merged,
    };
    let (chart, stories) = drawn.unzip();
    let text = report(
        &input,
        &found,
        chart.as_ref(),
        stories.as_deref().unwrap_or_default(),
    );
    if let Some(chart) = &chart {
        let path = folder.join(CHART_FILE);
        let mermaid = format!("{}\n", mermaid_lines(chart).join("\n"));
        fs::write(&path, mermaid).map_err(|error| cannot_write(&path, error))?;
    }
    let text = format!("{text}\n");
    let path = folder.join(REPORT_FILE);
    fs::write(&path, &text).map_err(|error| cannot_write(&path, error))?;
    let code = if verdicts
        .iter()
        .any(|verdict| verdict.outcome != Outcome::Holds)
    {
        NOT_AS_EXPECTED
    } else {
        0
    };
    Ok((text, code))
}

fn action_name(action: Option<&Option<Arc<str>>>) -> String {
    action
        .and_then(Option::as_deref)
        .unwrap_or(UNNAMED_ACTION)
        .to_owned()
}

fn add_rule(rules: &mut Vec<Rule>, rule: &Rule) {
    if !rules.contains(rule) {
        rules.push(rule.clone());
    }
}

fn new_state(explored: &Explored, state: &State, start: bool) -> GraphState {
    GraphState {
        vars: explored.vars(state),
        name: explored.name(state),
        text: explored.text(state),
        start,
        breaks: Vec::new(),
        ends: Vec::new(),
        past: false,
    }
}

/// The path to the first state the search found breaking the invariant: tla-checker's trace, or
/// the search's parents when it kept no trace.
fn first_path(explored: &Explored, invariant: usize) -> Option<Lasso> {
    if let Some(trace) = explored
        .traces
        .iter()
        .find(|trace| trace.violated_invariant == invariant)
    {
        return Some(Lasso {
            states: trace.trace.clone(),
            actions: trace.actions.clone(),
            loop_at: None,
        });
    }
    let graph = &explored.graph;
    let &(end, _) = graph
        .violations
        .iter()
        .find(|&&(_, broken)| broken == invariant)?;
    let mut chain = vec![end];
    while let Some(parent) = graph.parents[chain[chain.len() - 1]] {
        chain.push(parent);
    }
    chain.reverse();
    let actions = chain
        .windows(2)
        .map(|pair| {
            graph.edges[pair[0]]
                .iter()
                .find(|(to, _)| *to == pair[1])
                .and_then(|(_, action)| action.clone())
        })
        .collect();
    Some(Lasso {
        states: chain
            .iter()
            .map(|&index| graph.states[index].clone())
            .collect(),
        actions,
        loop_at: None,
    })
}

/// The checker's whole graph, each state marked with the invariants it breaks.
fn full_graph(explored: &Explored, invariants: &[Rule]) -> Graph {
    let explored_graph = &explored.graph;
    let mut states: Vec<GraphState> = explored_graph
        .states
        .iter()
        .zip(&explored_graph.parents)
        .map(|(state, parent)| new_state(explored, state, parent.is_none()))
        .collect();
    for &(state, invariant) in &explored_graph.violations {
        add_rule(&mut states[state].breaks, &invariants[invariant]);
    }
    let mut seen = HashSet::new();
    let mut steps = Vec::new();
    for (from, out) in explored_graph.edges.iter().enumerate() {
        for (to, action) in out {
            let action = action_name(Some(action));
            if seen.insert((from, *to, action.clone())) {
                steps.push(GraphStep {
                    from,
                    to: *to,
                    action,
                });
            }
        }
    }
    Graph { states, steps }
}

/// Upstream's `deadEnds`: every explored state with no step breaks the deadlock rule.
fn dead_ends(graph: &mut Graph, rule: &Rule) {
    let from: HashSet<usize> = graph.steps.iter().map(|step| step.from).collect();
    for (index, state) in graph.states.iter_mut().enumerate() {
        if !state.past && !from.contains(&index) {
            add_rule(&mut state.breaks, rule);
        }
    }
}

/// Upstream's `addPast`: the rule's path ends at the path's last state, which is added past the
/// `CONSTRAINT` when the graph leaves it out.
fn add_past(
    graph: &mut Graph,
    past: &mut HashMap<State, usize>,
    explored: &Explored,
    invariants: &[Rule],
    rule: &Rule,
    path: &Lasso,
) {
    let Some((last, before)) = path.states.split_last() else {
        return;
    };
    let find = |state: &State, past: &HashMap<State, usize>| {
        explored
            .index_of(state)
            .or_else(|| past.get(state).copied())
    };
    let from = before.last().and_then(|state| find(state, past));
    let action = action_name(
        before
            .len()
            .checked_sub(1)
            .and_then(|index| path.actions.get(index)),
    );
    let to = find(last, past).unwrap_or_else(|| {
        let mut state = new_state(explored, last, before.is_empty());
        state.past = true;
        for trace in &explored.traces {
            if trace.trace.last() == Some(last) {
                add_rule(&mut state.breaks, &invariants[trace.violated_invariant]);
            }
        }
        graph.states.push(state);
        past.insert(last.clone(), graph.states.len() - 1);
        graph.states.len() - 1
    });
    let end = &mut graph.states[to];
    add_rule(&mut end.breaks, rule);
    end.ends.push(rule.clone());
    let taken = |graph: &Graph, from: usize| {
        graph
            .steps
            .iter()
            .any(|step| step.from == from && step.to == to && step.action == action)
    };
    if let Some(from) = from
        && graph.states[to].past
        && !taken(graph, from)
    {
        graph.steps.push(GraphStep { from, to, action });
    }
}

fn stutters(path: &Lasso) -> bool {
    path.loop_at.is_some_and(|at| at + 1 == path.states.len())
}

/// Upstream's `lasso`: a `PROPERTY`'s counterexample as a path through the graph, if every state
/// and step of it is there.
fn graph_lasso(graph: &Graph, explored: &Explored, rule: &Rule, path: &Lasso) -> Option<Bug> {
    let ids: Vec<usize> = path
        .states
        .iter()
        .map(|state| explored.index_of(state))
        .collect::<Option<_>>()?;
    let start = *ids.first()?;
    let mut steps = Vec::with_capacity(ids.len().saturating_sub(1));
    for (index, pair) in ids.windows(2).enumerate() {
        let named = path.actions.get(index).and_then(Option::as_deref);
        let step = graph.steps.iter().position(|step| {
            step.from == pair[0]
                && step.to == pair[1]
                && named.is_none_or(|name| step.action == name)
        })?;
        steps.push(PathStep {
            state: pair[1],
            step,
        });
    }
    Some(Bug {
        rule: rule.clone(),
        start,
        path: steps,
        loop_at: path.loop_at,
        stutters: stutters(path),
    })
}

/// Upstream's `pathGraph`: above the chart budget, a graph of only the bug paths.
struct PathGraph<'a> {
    explored: &'a Explored,
    graph: Graph,
    ids: HashMap<State, usize>,
    taken: HashMap<(usize, usize, String), usize>,
}

impl<'a> PathGraph<'a> {
    fn new(explored: &'a Explored) -> Self {
        Self {
            explored,
            graph: Graph::default(),
            ids: HashMap::new(),
            taken: HashMap::new(),
        }
    }

    fn id(&mut self, state: &State, start: bool) -> usize {
        if let Some(&id) = self.ids.get(state) {
            self.graph.states[id].start |= start;
            return id;
        }
        self.graph
            .states
            .push(new_state(self.explored, state, start));
        let id = self.graph.states.len() - 1;
        self.ids.insert(state.clone(), id);
        id
    }

    /// The path as a bug of `rule`, with no state marked.
    fn trace(&mut self, rule: &Rule, path: &Lasso) -> Option<Bug> {
        let (first, rest) = path.states.split_first()?;
        let start = self.id(first, true);
        let mut from = start;
        let mut steps = Vec::with_capacity(rest.len());
        for (index, state) in rest.iter().enumerate() {
            let to = self.id(state, false);
            let action = action_name(path.actions.get(index));
            let next = self.graph.steps.len();
            let step = *self.taken.entry((from, to, action.clone())).or_insert(next);
            if step == next {
                self.graph.steps.push(GraphStep { from, to, action });
            }
            steps.push(PathStep { state: to, step });
            from = to;
        }
        Some(Bug {
            rule: rule.clone(),
            start,
            path: steps,
            loop_at: path.loop_at,
            stutters: stutters(path),
        })
    }

    /// The path as a bug of `rule`, whose last state breaks it.
    fn bug(&mut self, rule: &Rule, path: &Lasso) -> Option<Bug> {
        let bug = self.trace(rule, path)?;
        let end = bug.path.last().map_or(bug.start, |step| step.state);
        add_rule(&mut self.graph.states[end].breaks, rule);
        Some(bug)
    }
}

/// A counterexample as TLC prints one: each state, numbered, with the action that reached it.
fn behavior(explored: &Explored, path: &Lasso) -> String {
    let mut out = String::new();
    let printed = match path.loop_at {
        Some(_) if !stutters(path) => path.states.len() - 1,
        _ => path.states.len(),
    };
    for (index, state) in path.states[..printed].iter().enumerate() {
        let action = match index {
            0 => "Initial predicate".to_owned(),
            _ => action_name(path.actions.get(index - 1)),
        };
        out.push_str(&format!(
            "State {}: <{action}>\n{}\n\n",
            index + 1,
            explored.text(state)
        ));
    }
    match path.loop_at {
        Some(_) if stutters(path) => {
            out.push_str(&format!("State {}: Stuttering\n", path.states.len() + 1));
        }
        Some(at) => out.push_str(&format!(
            "Back to state {}: <{}>\n",
            at + 1,
            action_name(path.actions.get(printed - 1))
        )),
        None => {}
    }
    out
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::Output;
    use crate::host::fake::FakeHost;
    use crate::scripts::statechart::cli::{self, CANNOT_FINISH};
    use crate::scripts::statechart::testing::fixture;

    const CORPUS: &str = "corpus";
    const VIEW_FILE: &str = "view.mjs";
    const OUT_FOLDER: &str = "out";
    const BREAKS: &str = " breaks\n";
    const ACTION_CONSTRAINT_REFUSED: &str = "ACTION_CONSTRAINT NoJump is not supported";
    const NOT_EMPTY: &str = "is not empty. It has notes.md.";

    /// Runs the command on upstream corpus case `case`, writing into a new temporary folder.
    fn chart_case(case: &str, out: &Path) -> Output {
        let dir = fixture(&format!("{CORPUS}/{case}"));
        let mut words = vec![format!("{case}{SPEC_EXTENSION}")];
        if dir.join(VIEW_FILE).exists() {
            words.extend([VIEW.to_owned(), VIEW_FILE.to_owned()]);
        }
        words.extend([OUT.to_owned(), out.display().to_string()]);
        cli::run(&FakeHost::new(&dir), &words)
    }

    #[test_case("Counter"; "counter")]
    #[test_case("CounterInitPast"; "an_initial_state_past_the_constraint")]
    #[test_case("CounterInitPastHolds"; "every_initial_state_past_the_constraint")]
    #[test_case("CounterLoop"; "a_property_loop")]
    #[test_case("CounterStart"; "counter_start")]
    #[test_case("CounterStop"; "counter_stop")]
    #[test_case("DieHard"; "die_hard")]
    #[test_case("FirstRule"; "first_rule")]
    #[test_case("Login"; "a_view")]
    #[test_case("LoginGuarded"; "a_guarded_view")]
    #[test_case("LoginParallel"; "parallel_regions")]
    #[test_case("SpacedNames"; "spaced_names")]
    #[test_case("UserNoDeadlock"; "a_rule_named_no_deadlock")]
    fn upstream_corpus_case_matches(case: &str) {
        let temp = TempDir::new().expect("a temporary folder");
        let out = temp.path().join(OUT_FOLDER);
        let output = chart_case(case, &out);
        let expected = |file: &str| {
            fs::read_to_string(fixture(&format!("{CORPUS}/{case}/{file}")))
                .expect("the expected file reads")
        };
        let written =
            |file: &str| fs::read_to_string(out.join(file)).expect("the command wrote the file");
        let report = expected(REPORT_FILE);
        let code = if report.contains(BREAKS) {
            NOT_AS_EXPECTED
        } else {
            0
        };
        assert_eq!(output.code, code, "{}", output.stderr);
        assert_eq!(written(REPORT_FILE), report);
        assert_eq!(written(CHART_FILE), expected(CHART_FILE));
        assert_eq!(
            output.stdout,
            format!("{report}\nWrote {}\n", out.display())
        );
    }

    #[test]
    fn an_action_constraint_is_refused_before_anything_is_written() {
        let temp = TempDir::new().expect("a temporary folder");
        let out = temp.path().join(OUT_FOLDER);
        let output = chart_case("CounterAction", &out);
        assert_eq!(output.code, CANNOT_FINISH);
        assert!(
            output.stderr.contains(ACTION_CONSTRAINT_REFUSED),
            "{}",
            output.stderr
        );
        assert!(!out.exists());
    }

    #[test]
    fn refuses_temporal_checks_with_symmetry() {
        let temp = TempDir::new().unwrap();
        let out = temp.path().join(OUT_FOLDER);
        let output = chart_case("PickWorker", &out);
        assert_eq!(output.code, CANNOT_FINISH);
        assert!(
            output.stderr.contains(SYMMETRY_PROPERTY),
            "{}",
            output.stderr
        );
        assert!(!out.exists());
    }

    #[test]
    fn an_output_folder_with_files_is_refused() {
        let temp = TempDir::new().expect("a temporary folder");
        let out = temp.path().join(OUT_FOLDER);
        fs::create_dir(&out).expect("the folder creates");
        fs::write(out.join("notes.md"), "kept\n").expect("the note writes");
        let output = chart_case("Counter", &out);
        assert_eq!(output.code, CANNOT_FINISH);
        assert!(output.stderr.contains(NOT_EMPTY), "{}", output.stderr);
        assert_eq!(fs::read_dir(&out).expect("the folder lists").count(), 1);
    }

    #[test_case(&["Pay.tla"], "Pay.cfg", None, "Pay-chart"; "defaults_beside_the_spec")]
    #[test_case(&["dir/Pay.tla", "--config", "x.cfg", "--view", "v.mjs", "--out", "o"], "x.cfg", Some("v.mjs"), "o"; "flags")]
    fn parses(words: &[&str], config: &str, view: Option<&str>, out: &str) {
        let argv: Vec<String> = words.iter().map(|word| (*word).to_owned()).collect();
        let args = parse(&argv).unwrap();
        assert_eq!(args.config, config);
        assert_eq!(args.view.as_deref(), view);
        assert_eq!(args.out, out);
    }

    #[test_case(&["A.tla", "B.tla"], "Give one SPEC.tla."; "two_specs")]
    #[test_case(&["A.tla", "--tactics"], "Unknown option --tactics."; "unknown_flag")]
    #[test_case(&["A.tla", "--out"], "--out needs a value."; "missing_value")]
    fn refuses(words: &[&str], message: &str) {
        let argv: Vec<String> = words.iter().map(|word| (*word).to_owned()).collect();
        assert_eq!(parse(&argv).unwrap_err(), message);
    }
}
