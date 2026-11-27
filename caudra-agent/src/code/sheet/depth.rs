//! How deep IronCalc's evaluation of a formula can go, read from IronCalc's own parse, for the
//! web viewer's engine: IronCalc compiled to WebAssembly on a fixed stack, which one formula past
//! [`BROWSER_FORMULA_DEPTH`] or one recursive LAMBDA overruns, stopping every workbook the page
//! shows with it.
//!
//! The depth is the heaviest path from a formula's root, each node weighing what evaluating it
//! costs that stack in units of one `+`: a function or a LAMBDA call [`CALL_WEIGHT`], any other
//! node [`NODE_WEIGHT`]. A call of a defined name, or of a LET variable bound to a LAMBDA, adds the
//! depth of that LAMBDA, and so does such a name or variable in the lambda slot of MAP, REDUCE,
//! SCAN, BYROW, BYCOL or MAKEARRAY. A reference to a defined name adds the depth of its formula.
//!
//! Every LAMBDA a formula invokes has to be one its text names: a literal LAMBDA, a LET variable
//! bound to one before, or a defined name. Anything else can recurse without bound: a call
//! through a LAMBDA parameter, any other value in a lambda slot, a LET variable inside its own
//! value, a cycle of names, and a chain of more than [`MAX_LAMBDA_NAME_CHAIN`] names.

use std::collections::HashMap;
use std::ptr;
use std::rc::Rc;

use ironcalc::base::Model;
use ironcalc::base::expressions::parser::stringify::to_rc_format;
use ironcalc::base::expressions::parser::{NamedVariable, Node, Parser, new_parser_english};
use ironcalc::base::expressions::types::CellReferenceRC;
use ironcalc::base::language::{Language, get_default_language};

use super::book::rule_formulas;
use super::formula::FORMULA_START;

/// The deepest formula the web viewer's engine takes. IronCalc 0.9.1's wasm build overruns its
/// stack at a depth of 877 between cells and 1175 within one formula, so this keeps over twice
/// that margin.
pub const BROWSER_FORMULA_DEPTH: u32 = 400;
/// The longest chain of defined names calling each other that a formula may go through. The
/// wasm build overruns its stack at 600.
pub const MAX_LAMBDA_NAME_CHAIN: usize = 64;
const CALL_WEIGHT: u32 = 8;
const NODE_WEIGHT: u32 = 1;
const LET: &str = "LET";
const LAMBDA: &str = "LAMBDA";
/// The functions whose last argument is a LAMBDA they call.
const LAMBDA_SLOTS: [&str; 6] = ["MAP", "REDUCE", "SCAN", "BYROW", "BYCOL", "MAKEARRAY"];
/// What a LAMBDA parameter's name may start with in a file: `_xlop.` for an optional one.
const PARAMETER_PREFIXES: [&str; 2] = ["_xlop.", "_xlpm."];
const OPTIONAL_PARAMETER: [char; 2] = ['[', ']'];
const ARGUMENT_SEPARATOR: char = ',';
/// What IronCalc prints a LAMBDA as, up to its parameters.
const LAMBDA_PRINTED: &str = "LAMBDA(";

/// How deep a formula's evaluation can go.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Depth {
    Bounded(u32),
    /// It can recurse without bound.
    Unbounded,
}

impl Depth {
    /// Whether the web viewer's engine refuses it.
    pub fn refused(self) -> bool {
        match self {
            Self::Bounded(depth) => depth > BROWSER_FORMULA_DEPTH,
            Self::Unbounded => true,
        }
    }

    fn max(self, other: Self) -> Self {
        match (self, other) {
            (Self::Bounded(one), Self::Bounded(other)) => Self::Bounded(one.max(other)),
            _ => Self::Unbounded,
        }
    }
}

/// A formula of a workbook that the web viewer's engine refuses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refused {
    /// A cell's, by the index of its sheet.
    Cell { sheet: u32, row: i32, column: i32 },
    /// A defined name's, with the id of the sheet it is local to.
    Name { name: String, sheet_id: Option<u32> },
    /// A conditional format's, by the index of its sheet and its own there.
    Format { sheet: u32, index: usize },
}

/// Every formula of `model` that the web viewer's engine refuses: its cells', defined names' and
/// conditional formats'. A cell's comes as IronCalc parsed it; the others are parsed again, as
/// IronCalc keeps their parse to itself.
pub fn refused(model: &Model) -> Vec<Refused> {
    let workbook = &model.workbook;
    let (mut parser, mut depths) = measuring(model);
    let mut refused = Vec::new();
    for defined in &workbook.defined_names {
        if depths.name(&defined.name).is_some_and(Depth::refused) {
            refused.push(Refused::Name {
                name: defined.name.clone(),
                sheet_id: defined.sheet_id,
            });
        }
    }
    for (index, sheet) in workbook.worksheets.iter().enumerate() {
        let Ok(sheet_index) = u32::try_from(index) else {
            continue;
        };
        let formulas: Vec<bool> = model
            .parsed_formulas
            .get(index)
            .into_iter()
            .flatten()
            .map(|(node, _)| depths.of(node).refused())
            .collect();
        for (row, column, cell) in sheet.sheet_data.cells() {
            let formula = cell
                .get_formula()
                .and_then(|formula| usize::try_from(formula).ok());
            if formula.and_then(|formula| formulas.get(formula)) == Some(&true) {
                refused.push(Refused::Cell {
                    sheet: sheet_index,
                    row,
                    column,
                });
            }
        }
        for (format_index, format) in sheet.conditional_formatting.iter().enumerate() {
            if rule_formulas(&format.cf_rule)
                .into_iter()
                .any(|text| depths.of(&parse(&mut parser, text, &sheet.name)).refused())
            {
                refused.push(Refused::Format {
                    sheet: sheet_index,
                    index: format_index,
                });
            }
        }
    }
    refused
}

/// A parser for the formulas of `model`, and the depths of formulas there, its defined names
/// parsed as IronCalc parses them, on its first sheet.
fn measuring(model: &Model) -> (Parser<'static>, Depths) {
    let workbook = &model.workbook;
    let sheets: Vec<String> = workbook
        .worksheets
        .iter()
        .map(|sheet| sheet.name.clone())
        .collect();
    let first = sheets.first().cloned().unwrap_or_default();
    let mut parser = new_parser_english(
        sheets,
        workbook.get_defined_names_with_scope(),
        workbook.tables.clone(),
    );
    let names: Vec<(&str, Node)> = workbook
        .defined_names
        .iter()
        .map(|defined| {
            let node = parse(&mut parser, &defined.formula, &first);
            (defined.name.as_str(), node)
        })
        .collect();
    (parser, Depths::new(names))
}

/// `formula`, with or without its leading `=`, as IronCalc parses it on the sheet `sheet`.
fn parse(parser: &mut Parser, formula: &str, sheet: &str) -> Node {
    let context = CellReferenceRC {
        sheet: sheet.to_owned(),
        row: 1,
        column: 1,
    };
    parser.parse(
        formula.strip_prefix(FORMULA_START).unwrap_or(formula),
        &context,
    )
}

/// The depth of the formula of the cell at `row` and `column` of the sheet `sheet` of `model`, as
/// IronCalc parsed it.
#[cfg(test)]
pub fn of_cell(model: &Model, sheet: u32, row: i32, column: i32) -> Depth {
    let index = model.workbook.worksheets[sheet as usize]
        .cell(row, column)
        .and_then(|cell| cell.get_formula())
        .expect("a formula cell");
    let (_, mut depths) = measuring(model);
    depths.of(&model.parsed_formulas[sheet as usize][index as usize].0)
}

/// What a name in scope is bound to.
#[derive(Clone, Copy)]
enum Binding<'n> {
    Parameter,
    /// A LET variable inside its own value, where IronCalc binds it too.
    Pending,
    /// A LET variable bound to anything but a literal LAMBDA.
    Value,
    /// A LET variable bound to this literal LAMBDA.
    Lambda(&'n Node),
}

/// The names bound where a node is, innermost first.
type Scope<'n> = Option<Rc<Bound<'n>>>;

struct Bound<'n> {
    name: String,
    binding: Binding<'n>,
    outer: Scope<'n>,
}

fn bind<'n>(scope: &Scope<'n>, name: Option<String>, binding: Binding<'n>) -> Scope<'n> {
    match name {
        Some(name) => Some(Rc::new(Bound {
            name,
            binding,
            outer: scope.clone(),
        })),
        None => scope.clone(),
    }
}

/// What `name` is bound to in `scope`, matched as IronCalc does, case and all.
fn lookup<'n>(scope: &Scope<'n>, name: &str) -> Option<Binding<'n>> {
    let mut at = scope.as_deref();
    while let Some(bound) = at {
        if bound.name == name {
            return Some(bound.binding);
        }
        at = bound.outer.as_deref();
    }
    None
}

/// A node on the walk, and what is known of the children walked so far.
struct Frame<'n> {
    node: &'n Node,
    children: Vec<(&'n Node, Scope<'n>)>,
    next: usize,
    weight: u32,
    deepest: u32,
}

/// The depths of formulas in a workbook whose defined names it was made with.
struct Depths {
    language: &'static Language,
    /// Each name's parsed formulas, every definition of it, by the name in lowercase.
    names: HashMap<String, Rc<Vec<Node>>>,
    measured: HashMap<String, Depth>,
    /// The names being measured, each called by the one before.
    chain: Vec<String>,
}

impl Depths {
    fn new(names: Vec<(&str, Node)>) -> Self {
        let mut parsed: HashMap<String, Vec<Node>> = HashMap::new();
        for (name, node) in names {
            parsed.entry(name.to_lowercase()).or_default().push(node);
        }
        Self {
            language: get_default_language(),
            names: parsed
                .into_iter()
                .map(|(name, nodes)| (name, Rc::new(nodes)))
                .collect(),
            measured: HashMap::new(),
            chain: Vec::new(),
        }
    }

    /// The depth of the defined name `name`, the deepest of its definitions, or none for a name
    /// the workbook lacks.
    fn name(&mut self, name: &str) -> Option<Depth> {
        let key = name.to_lowercase();
        if let Some(depth) = self.measured.get(&key) {
            return Some(*depth);
        }
        let nodes = Rc::clone(self.names.get(&key)?);
        if self.chain.contains(&key) || self.chain.len() >= MAX_LAMBDA_NAME_CHAIN {
            return Some(Depth::Unbounded);
        }
        self.chain.push(key.clone());
        let depth = nodes.iter().fold(Depth::Bounded(0), |deepest, node| {
            deepest.max(self.of(node))
        });
        self.chain.pop();
        self.measured.insert(key, depth);
        Some(depth)
    }

    /// The depth of the formula `root`, walked without recursion.
    fn of(&mut self, root: &Node) -> Depth {
        let mut lambdas: HashMap<*const Node, u32> = HashMap::new();
        let Some(frame) = self.enter(root, None, &lambdas) else {
            return Depth::Unbounded;
        };
        let mut stack = vec![frame];
        while let Some(frame) = stack.last_mut() {
            if let Some((child, scope)) = frame.children.get(frame.next).cloned() {
                frame.next += 1;
                let Some(child) = self.enter(child, scope, &lambdas) else {
                    return Depth::Unbounded;
                };
                stack.push(child);
                continue;
            }
            let Some(done) = stack.pop() else { break };
            let depth = done.weight.saturating_add(done.deepest);
            if literal_lambda(done.node) {
                lambdas.insert(ptr::from_ref(done.node), depth);
            }
            match stack.last_mut() {
                Some(parent) => parent.deepest = parent.deepest.max(depth),
                None => return Depth::Bounded(depth),
            }
        }
        Depth::Bounded(0)
    }

    /// The frame of `node`, in `scope`, or none when it can recurse without bound. `lambdas`
    /// holds the depth of each literal LAMBDA walked so far.
    fn enter<'n>(
        &mut self,
        node: &'n Node,
        scope: Scope<'n>,
        lambdas: &HashMap<*const Node, u32>,
    ) -> Option<Frame<'n>> {
        let around = |children: &mut dyn Iterator<Item = &'n Node>| -> Vec<(&'n Node, Scope<'n>)> {
            children.map(|child| (child, scope.clone())).collect()
        };
        let (weight, children) = match node {
            Node::FunctionKind { kind, args } => {
                let name = kind.to_localized_name(self.language);
                match name.as_str() {
                    LET => (CALL_WEIGHT, let_children(args, &scope)),
                    LAMBDA => (CALL_WEIGHT, imported_lambda_children(args, &scope)),
                    slot if LAMBDA_SLOTS.contains(&slot) => {
                        let invoked = match args.last() {
                            Some(last) => self.invoked(last, &scope, lambdas)?,
                            None => 0,
                        };
                        (
                            CALL_WEIGHT.saturating_add(invoked),
                            around(&mut args.iter()),
                        )
                    }
                    _ => (CALL_WEIGHT, around(&mut args.iter())),
                }
            }
            Node::LambdaDefKind { parameters, body } => {
                let mut inner = scope.clone();
                for name in parameter_names(parameters) {
                    inner = bind(&inner, Some(name), Binding::Parameter);
                }
                (NODE_WEIGHT, vec![(&**body, inner)])
            }
            Node::LambdaCallKind { lambda, args } => {
                if !literal_lambda(lambda) {
                    return None;
                }
                (
                    CALL_WEIGHT,
                    around(&mut std::iter::once(&**lambda).chain(args)),
                )
            }
            Node::NamedFunctionKind { name, args, .. } => {
                let called = self.called(name, &scope, lambdas)?;
                (CALL_WEIGHT.saturating_add(called), around(&mut args.iter()))
            }
            Node::DefinedNameKind((name, _, _)) => match self.name(name) {
                Some(Depth::Unbounded) => return None,
                Some(Depth::Bounded(depth)) => (NODE_WEIGHT.saturating_add(depth), Vec::new()),
                None => (NODE_WEIGHT, Vec::new()),
            },
            Node::OpRangeKind { left, right }
            | Node::OpConcatenateKind { left, right }
            | Node::OpSumKind { left, right, .. }
            | Node::OpProductKind { left, right, .. }
            | Node::OpPowerKind { left, right }
            | Node::CompareKind { left, right, .. } => {
                (NODE_WEIGHT, around(&mut [&**left, &**right].into_iter()))
            }
            Node::ImplicitIntersection { child, .. }
            | Node::SpillRangeOperator { child }
            | Node::UnaryKind { right: child, .. } => {
                (NODE_WEIGHT, around(&mut std::iter::once(&**child)))
            }
            _ => (NODE_WEIGHT, Vec::new()),
        };
        Some(Frame {
            node,
            children,
            next: 0,
            weight,
            deepest: 0,
        })
    }

    /// The depth a call of `name` adds: that of the LAMBDA a LET variable is bound to, or of the
    /// defined name, none for a name the workbook lacks, which IronCalc refuses. None when the
    /// target can be any LAMBDA.
    fn called(
        &mut self,
        name: &str,
        scope: &Scope,
        lambdas: &HashMap<*const Node, u32>,
    ) -> Option<u32> {
        match lookup(scope, name) {
            Some(Binding::Lambda(lambda)) => lambdas.get(&ptr::from_ref(lambda)).copied(),
            Some(Binding::Parameter | Binding::Pending | Binding::Value) => None,
            None => match self.name(name) {
                Some(Depth::Bounded(depth)) => Some(depth),
                Some(Depth::Unbounded) => None,
                None => Some(0),
            },
        }
    }

    /// The depth the LAMBDA in a lambda slot adds beyond the slot's own node: none for a literal
    /// one, which is walked as a child, else that of the variable or name holding it. None for
    /// anything else, which can be any LAMBDA.
    fn invoked(
        &mut self,
        slot: &Node,
        scope: &Scope,
        lambdas: &HashMap<*const Node, u32>,
    ) -> Option<u32> {
        match slot {
            _ if literal_lambda(slot) => Some(0),
            Node::NamedVariableKind { name, .. } => match lookup(scope, name) {
                Some(Binding::Lambda(lambda)) => lambdas.get(&ptr::from_ref(lambda)).copied(),
                Some(_) => None,
                None => Some(0),
            },
            Node::DefinedNameKind((name, _, _)) => match self.name(name) {
                Some(Depth::Bounded(depth)) => Some(depth),
                Some(Depth::Unbounded) => None,
                None => Some(0),
            },
            _ => None,
        }
    }
}

/// Whether `node` is a LAMBDA written out, as typed or as a file names it.
fn literal_lambda(node: &Node) -> bool {
    match node {
        Node::LambdaDefKind { .. } => true,
        Node::FunctionKind { kind, .. } => kind.to_localized_name(get_default_language()) == LAMBDA,
        _ => false,
    }
}

/// The values and body of a LET with `args`, each in the scope IronCalc evaluates it in: a value
/// with the variables before it bound, its own too, and the body with all of them.
fn let_children<'n>(args: &'n [Node], scope: &Scope<'n>) -> Vec<(&'n Node, Scope<'n>)> {
    let Some((body, pairs)) = args.split_last() else {
        return Vec::new();
    };
    let mut scope = scope.clone();
    let mut children = Vec::new();
    for pair in pairs.chunks(2) {
        let (name, value) = match pair {
            [declared, value] => (variable_name(declared), value),
            [value] => (None, value),
            _ => continue,
        };
        children.push((value, bind(&scope, name.clone(), Binding::Pending)));
        let binding = match literal_lambda(value) {
            true => Binding::Lambda(value),
            false => Binding::Value,
        };
        scope = bind(&scope, name, binding);
    }
    children.push((body, scope));
    children
}

/// The body of a LAMBDA a file wrote as a function, with its parameters bound.
fn imported_lambda_children<'n>(args: &'n [Node], scope: &Scope<'n>) -> Vec<(&'n Node, Scope<'n>)> {
    let Some((body, parameters)) = args.split_last() else {
        return Vec::new();
    };
    let mut inner = scope.clone();
    for parameter in parameters {
        inner = bind(&inner, variable_name(parameter), Binding::Parameter);
    }
    vec![(body, inner)]
}

fn variable_name(node: &Node) -> Option<String> {
    match node {
        Node::NamedVariableKind { name, .. } => Some(
            PARAMETER_PREFIXES
                .iter()
                .find_map(|prefix| name.strip_prefix(prefix))
                .unwrap_or(name)
                .to_owned(),
        ),
        _ => None,
    }
}

/// The names of a LAMBDA's `parameters`, which IronCalc shows only in the LAMBDA it prints.
fn parameter_names(parameters: &[NamedVariable]) -> Vec<String> {
    let printed = to_rc_format(&Node::LambdaDefKind {
        parameters: parameters.to_vec(),
        body: Box::new(Node::EmptyArgKind),
    });
    let Some(inner) = printed.strip_prefix(LAMBDA_PRINTED) else {
        return Vec::new();
    };
    let mut names: Vec<String> = inner
        .split(ARGUMENT_SEPARATOR)
        .map(|name| name.trim_matches(OPTIONAL_PARAMETER).to_owned())
        .collect();
    names.pop();
    names
}

#[cfg(test)]
mod tests;
