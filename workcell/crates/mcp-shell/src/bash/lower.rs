use std::{
    mem::{replace, take},
    ops::Range,
    time::Instant,
};

use workcell_syntax_runtime::Node;

use super::reading::{assigned_name, descriptor, read};
use super::{
    BASH_ANALYSIS_VERSION, BASH_GRAMMAR_VERSION, BashAssignment, BashCommand, BashCommandPart,
    BashCoverage, BashCoverageKind, BashDiagnostic, BashDiagnosticKind, BashFragmentValue,
    BashNode, BashNodeId, BashNodeKind, BashOperator, BashOperatorKind, BashParseError,
    BashPayload, BashPayloadKind, BashProgram, BashQuoting, BashRedirect, BashRedirectKind,
    BashRegionCommand, BashRegionInventory, BashSpan, BashWord, BashWordFragment,
    MAX_BASH_REGION_ARGV_BYTES, MAX_BASH_REGION_ARGV_WORDS, MAX_BASH_REGION_COMMANDS,
    parse_tree_range,
};

const HEREDOC_OPERATORS: [&str; 2] = ["<<", "<<-"];
const TAB_STRIPPING_OPERATOR: &str = "<<-";
const HERESTRING_OPERATOR: &str = "<<<";
const DELIMITER_QUOTES: [char; 3] = ['\'', '"', '\\'];
const BODY_EXPANSIONS: [char; 3] = ['$', '`', '\\'];
const BACKTICK: char = '`';
const NEWLINE: &str = "\n";
/// Braces with nothing between them, which Bash never expands, as `find -exec` takes them.
const EMPTY_BRACES: &str = "{}";
/// Builtins the grammar parses as statements of their own rather than as commands. The keyword is
/// their command name, and every operand an argument, an assignment included, because the builtin
/// rather than the shell reads it.
const BUILTIN_STATEMENTS: [&str; 2] = ["declaration_command", "unset_command"];
/// The grammar's node for `[ … ]`, `[[ … ]]`, and `(( … ))`, whose operands it parses as an
/// expression.
const TEST_COMMAND: &str = "test_command";
const BRACKET_TEST: &str = "[";

/// Lowers the tree of `source`, refusing one that leaves source unaccounted for, a nested parse
/// that fails or outlasts `deadline`, and a tree whose comments, words, operators, heredocs or
/// command names are not where Bash reads them, or a source whose reading this crate does not
/// follow.
pub(super) fn lower(
    source: &str,
    root: Node<'_>,
    deadline: Instant,
) -> Result<BashProgram, BashParseError> {
    let reading = read(source).ok_or(BashParseError::UnaccountedSource)?;
    let mut program = BashProgram {
        analysis_version: BASH_ANALYSIS_VERSION,
        grammar_version: BASH_GRAMMAR_VERSION,
        source: source.to_owned(),
        root: BashNodeId(0),
        nodes: Vec::new(),
        coverage: Vec::new(),
        diagnostics: Vec::new(),
        regions: BashRegionInventory {
            commands: Vec::new(),
            complete: true,
        },
        reading,
        failure: None,
        deadline: Some(deadline),
    };
    program.root = program.lower_node(root);
    program.finish_coverage();
    program.deadline = None;
    match program.failure {
        Some(failure) => Err(failure),
        None => Ok(program),
    }
}

fn children(node: Node<'_>) -> Vec<Node<'_>> {
    let mut cursor = node.walk();
    node.children(&mut cursor).collect()
}

fn command_statement(kind: &str) -> bool {
    matches!(kind, "command" | "redirected_statement" | TEST_COMMAND)
        || BUILTIN_STATEMENTS.contains(&kind)
}

/// `[ … ]`, which Bash runs as a builtin like `test`, unlike the `[[ … ]]` keyword.
fn bracket_test(node: Node<'_>) -> bool {
    node.child(0)
        .is_some_and(|open| open.kind() == BRACKET_TEST)
}

fn unsupported(node: Node<'_>) -> BashDiagnosticKind {
    BashDiagnosticKind::UnsupportedSyntax(node.kind().to_owned())
}

fn new_command() -> BashCommand {
    BashCommand {
        complete: true,
        words: Vec::new(),
        assignments: Vec::new(),
        redirects: Vec::new(),
        payloads: Vec::new(),
        parts: Vec::new(),
    }
}

fn part_span<'a>(command: &'a BashCommand, part: &BashCommandPart) -> &'a BashSpan {
    match part {
        BashCommandPart::Word(index) => &command.words[*index].span,
        BashCommandPart::Assignment(index) => &command.assignments[*index].span,
        BashCommandPart::Redirect(index) => &command.redirects[*index].span,
        BashCommandPart::Payload(index) => &command.payloads[*index].span,
    }
}

/// The line a command occupies. A heredoc body follows it, outside this span.
fn command_line(command: &BashCommand) -> BashSpan {
    let spans = || command.parts.iter().map(|part| part_span(command, part));
    BashSpan {
        start: spans().map(|span| span.start).min().unwrap_or_default(),
        end: spans().map(|span| span.end).max().unwrap_or_default(),
    }
}

fn heredoc_redirect(statement: Node<'_>) -> Option<Node<'_>> {
    children(statement)
        .into_iter()
        .find(|child| child.kind() == "heredoc_redirect")
}

/// Whether the rest of a heredoc's list or pipeline sits inside the heredoc's own node.
fn heredoc_tail(redirect: Node<'_>) -> bool {
    children(redirect).iter().enumerate().any(|(index, child)| {
        child.kind() == "pipeline"
            || matches!(
                redirect.field_name_for_child(index as u32),
                Some("operator" | "right")
            )
    })
}

/// Whether a redirected statement continues a list or pipeline. The grammar attaches the
/// redirects written after `a && b` to the whole list, though they belong to `b`, and a heredoc's
/// node holds the rest of its line.
fn chained(statement: Node<'_>) -> bool {
    statement
        .child_by_field_name("body")
        .is_some_and(|body| matches!(body.kind(), "list" | "pipeline"))
        || heredoc_redirect(statement).is_some_and(heredoc_tail)
}

/// Whether redirects written after `parent` belong to `node`, the command that ends it.
fn ends(parent: Node<'_>, node: Node<'_>) -> bool {
    match parent.kind() {
        "redirected_statement" => parent.child_by_field_name("body") == Some(node),
        "list" | "pipeline" => children(parent).last() == Some(&node),
        _ => false,
    }
}

fn field_children<'tree>(node: Node<'tree>, field: &str) -> Vec<Node<'tree>> {
    let mut cursor = node.walk();
    node.children_by_field_name(field, &mut cursor).collect()
}

fn strip_leading_tabs(text: &str) -> String {
    text.split_inclusive('\n')
        .map(|line| line.trim_start_matches('\t'))
        .collect()
}

impl BashProgram {
    fn claim(&mut self, span: BashSpan, owner: BashNodeId, role: BashCoverageKind) {
        if span.start < span.end {
            self.coverage.push(BashCoverage { span, owner, role });
        }
    }

    fn add_node(&mut self, span: BashSpan, structure: BashNodeKind) -> BashNodeId {
        let id = BashNodeId(self.nodes.len());
        self.nodes.push(BashNode { span, structure });
        id
    }

    fn span_between(&self, first: BashNodeId, last: BashNodeId) -> BashSpan {
        BashSpan {
            start: self.nodes[first.0].span.start,
            end: self.nodes[last.0].span.end,
        }
    }

    /// Whether `source[start..end]` holds only blanks, newlines when `lines`, and line
    /// continuations Bash reads as such.
    fn trivia(&self, start: usize, end: usize, lines: bool) -> bool {
        self.reading
            .trivia(self.source.as_bytes(), start, end, lines)
    }

    /// Whether only trivia lies around `node`'s children, newlines only when `lines`.
    fn gaps_are_trivia(&self, node: Node<'_>, lines: bool) -> bool {
        let mut offset = node.start_byte();
        for child in children(node) {
            if child.start_byte() < offset || !self.trivia(offset, child.start_byte(), lines) {
                return false;
            }
            offset = child.end_byte();
        }
        self.trivia(offset, node.end_byte(), lines)
    }

    /// A command, a redirection or an assignment, whose children only blanks and line
    /// continuations may separate.
    fn one_line(&mut self, node: Node<'_>) -> Result<(), BashDiagnosticKind> {
        if self.gaps_are_trivia(node, false) {
            Ok(())
        } else {
            Err(self.untrusted())
        }
    }

    /// Records that the tree does not describe what Bash reads, which fails the whole lowering.
    fn untrusted(&mut self) -> BashDiagnosticKind {
        self.failure
            .get_or_insert(BashParseError::UnaccountedSource);
        BashDiagnosticKind::SourceGap
    }

    fn read_word(&mut self, node: Node<'_>) -> Result<(), BashDiagnosticKind> {
        if self.reading.is_word(node.start_byte(), node.end_byte()) {
            Ok(())
        } else {
            Err(self.untrusted())
        }
    }

    /// Finishes a command whose first word must be where Bash reads a command's name.
    fn finished(
        &mut self,
        node: Node<'_>,
        mut command: BashCommand,
    ) -> Result<BashCommand, BashDiagnosticKind> {
        let Some(name) = command.words.iter().map(|word| word.span.start).min() else {
            return Err(unsupported(node));
        };
        if !self.reading.names_command(name) {
            return Err(self.untrusted());
        }
        let mut parts = take(&mut command.parts);
        parts.sort_by_key(|part| part_span(&command, part).start);
        command.parts = parts;
        Ok(command)
    }

    fn lower_node(&mut self, node: Node<'_>) -> BashNodeId {
        let id = self.add_node(
            BashSpan::of(node),
            BashNodeKind::Unknown {
                reason: unsupported(node),
            },
        );
        let diagnostics_start = self.diagnostics.len();
        let coverage_start = self.coverage.len();
        let regions_start = self.regions.commands.len();
        let regions_complete = self.regions.complete;
        let result = if node.has_error() || node.is_missing() {
            Err(BashDiagnosticKind::SyntaxError)
        } else {
            self.lower_structure(node, id)
        };
        match result {
            Ok(structure) => self.nodes[id.0].structure = structure,
            Err(reason) => {
                let span = BashSpan::of(node);
                self.nodes.truncate(id.0 + 1);
                self.diagnostics.truncate(diagnostics_start);
                self.coverage.truncate(coverage_start);
                self.regions.commands.truncate(regions_start);
                self.regions.complete = regions_complete;
                if matches!(reason, BashDiagnosticKind::UnsupportedSyntax(_)) {
                    self.record_region(node, id);
                }
                self.diagnostics.push(BashDiagnostic {
                    span: span.clone(),
                    kind: reason.clone(),
                });
                self.nodes[id.0].structure = BashNodeKind::Unknown { reason };
                self.claim_unknown_with_payloads(node, id);
            }
        }
        id
    }

    fn lower_structure(
        &mut self,
        node: Node<'_>,
        id: BashNodeId,
    ) -> Result<BashNodeKind, BashDiagnosticKind> {
        match node.kind() {
            "program" => self.sequence(node, id, false),
            "redirected_statement" if chained(node) => self.chain(node, id),
            "redirected_statement" if heredoc_redirect(node).is_some() => {
                let (command, _) = self.statement_command(node, node.start_byte(), id)?;
                self.nodes[id.0].span = command_line(&command);
                Ok(BashNodeKind::Command { command })
            }
            kind if command_statement(kind) => {
                let mut command = new_command();
                self.command_parts(node, id, &mut command)?;
                Ok(BashNodeKind::Command {
                    command: self.finished(node, command)?,
                })
            }
            "list" | "pipeline" => self.chain(node, id),
            "subshell" | "compound_statement" => {
                let direct = children(node);
                let (Some(first), Some(last)) = (direct.first(), direct.last()) else {
                    return Err(unsupported(node));
                };
                if !matches!((first.kind(), last.kind()), ("(", ")") | ("{", "}")) {
                    return Err(unsupported(node));
                }
                let Some(open) = self.operator(*first, id) else {
                    return Err(unsupported(node));
                };
                let Some(close) = self.operator(*last, id) else {
                    return Err(unsupported(node));
                };
                let structure = self.sequence(node, id, true)?;
                let body = self.add_node(
                    BashSpan {
                        start: first.end_byte(),
                        end: last.start_byte(),
                    },
                    structure,
                );
                if node.kind() == "subshell" {
                    Ok(BashNodeKind::Subshell { body, open, close })
                } else {
                    Ok(BashNodeKind::BraceGroup { body, open, close })
                }
            }
            "variable_assignment" => Ok(BashNodeKind::Assignments {
                assignments: vec![self.assignment(node, id)?],
            }),
            "variable_assignments" => {
                self.one_line(node)?;
                let assignments = children(node)
                    .into_iter()
                    .map(|child| self.assignment(child, id))
                    .collect::<Result<_, _>>()?;
                Ok(BashNodeKind::Assignments { assignments })
            }
            _ => Err(unsupported(node)),
        }
    }

    fn sequence(
        &mut self,
        node: Node<'_>,
        id: BashNodeId,
        delimited: bool,
    ) -> Result<BashNodeKind, BashDiagnosticKind> {
        if !self.gaps_are_trivia(node, true) {
            return Err(BashDiagnosticKind::SourceGap);
        }
        let mut items: Vec<BashNodeId> = Vec::new();
        let mut separators = Vec::new();
        let mut offset = node.start_byte();
        let direct = children(node);
        for (index, child) in direct.iter().enumerate() {
            self.newlines(offset, child.start_byte(), id, &mut separators);
            offset = child.end_byte();
            if delimited && (index == 0 || index + 1 == direct.len()) {
                continue;
            }
            if child.kind() == "comment" {
                self.claim(BashSpan::of(*child), id, BashCoverageKind::Trivia);
                continue;
            }
            if let Some(operator) = self.operator(*child, id) {
                if operator.kind == BashOperatorKind::Background {
                    let Some(body) = items.pop() else {
                        return Err(unsupported(node));
                    };
                    let span = BashSpan {
                        start: self.nodes[body.0].span.start,
                        end: operator.span.end,
                    };
                    items.push(self.add_node(
                        span,
                        BashNodeKind::Background {
                            body,
                            operator: operator.clone(),
                        },
                    ));
                } else if !matches!(
                    operator.kind,
                    BashOperatorKind::Semicolon | BashOperatorKind::Newline
                ) {
                    return Err(unsupported(*child));
                }
                separators.push(operator);
            } else if child.is_named() {
                items.push(self.lower_node(*child));
            } else {
                return Err(unsupported(*child));
            }
        }
        self.newlines(offset, node.end_byte(), id, &mut separators);
        Ok(BashNodeKind::Sequence { items, separators })
    }

    /// Lowers an and-or list with Bash's precedence, in which pipelines bind tighter. The grammar
    /// can nest a list inside a pipeline, as in `a | b | c && cd x`, and a heredoc's node holds the
    /// rest of its line, so elements and operators are read in source order and grouped again.
    fn chain(
        &mut self,
        node: Node<'_>,
        id: BashNodeId,
    ) -> Result<BashNodeKind, BashDiagnosticKind> {
        let mut elements = Vec::new();
        let mut operators = Vec::new();
        self.links(node, id, &mut elements, &mut operators)?;
        if elements.len() != operators.len() + 1 {
            return Err(unsupported(node));
        }
        let mut elements = elements.into_iter();
        let Some(first) = elements.next() else {
            return Err(unsupported(node));
        };
        let mut pipeline = (vec![first], Vec::new());
        let mut pipelines = Vec::new();
        let mut joins = Vec::new();
        for (operator, element) in operators.into_iter().zip(elements) {
            if matches!(
                operator.kind,
                BashOperatorKind::Pipe | BashOperatorKind::PipeStderr
            ) {
                pipeline.0.push(element);
                pipeline.1.push(operator);
            } else {
                pipelines.push(replace(&mut pipeline, (vec![element], Vec::new())));
                joins.push(operator);
            }
        }
        if joins.is_empty() {
            let (commands, operators) = pipeline;
            return Ok(BashNodeKind::Pipeline {
                commands,
                operators,
            });
        }
        pipelines.push(pipeline);
        let mut pipelines = pipelines
            .into_iter()
            .map(|(commands, operators)| self.pipeline(commands, operators))
            .collect::<Vec<_>>()
            .into_iter();
        let mut joins = joins.into_iter();
        let (Some(mut left), Some(operator), Some(right)) =
            (pipelines.next(), joins.next_back(), pipelines.next_back())
        else {
            return Err(unsupported(node));
        };
        for (join, next) in joins.zip(pipelines) {
            let span = self.span_between(left, next);
            left = self.add_node(
                span,
                BashNodeKind::AndOr {
                    left,
                    operator: join,
                    right: next,
                },
            );
        }
        Ok(BashNodeKind::AndOr {
            left,
            operator,
            right,
        })
    }

    fn pipeline(&mut self, commands: Vec<BashNodeId>, operators: Vec<BashOperator>) -> BashNodeId {
        if let [single] = commands[..] {
            return single;
        }
        let span = self.span_between(commands[0], commands[commands.len() - 1]);
        self.add_node(
            span,
            BashNodeKind::Pipeline {
                commands,
                operators,
            },
        )
    }

    fn links(
        &mut self,
        node: Node<'_>,
        owner: BashNodeId,
        elements: &mut Vec<BashNodeId>,
        operators: &mut Vec<BashOperator>,
    ) -> Result<(), BashDiagnosticKind> {
        if matches!(node.kind(), "list" | "pipeline") {
            if !self.gaps_are_trivia(node, true) {
                return Err(BashDiagnosticKind::SourceGap);
            }
            return self.link_parts(children(node), owner, elements, operators);
        }
        if node.kind() == "redirected_statement" && chained(node) {
            let Some(body) = node.child_by_field_name("body") else {
                return Err(unsupported(node));
            };
            let start = self.link_body(body, owner, elements, operators)?;
            let id = self.add_node(
                BashSpan::of(node),
                BashNodeKind::Unknown {
                    reason: unsupported(node),
                },
            );
            let (command, tail) = self.statement_command(node, start, id)?;
            self.nodes[id.0] = BashNode {
                span: command_line(&command),
                structure: BashNodeKind::Command { command },
            };
            elements.push(id);
            return self.link_parts(tail, owner, elements, operators);
        }
        elements.push(self.lower_node(node));
        Ok(())
    }

    /// Links a redirected statement's list or pipeline up to the command that ends it, and
    /// returns where that command starts.
    fn link_body(
        &mut self,
        body: Node<'_>,
        owner: BashNodeId,
        elements: &mut Vec<BashNodeId>,
        operators: &mut Vec<BashOperator>,
    ) -> Result<usize, BashDiagnosticKind> {
        if !matches!(body.kind(), "list" | "pipeline") {
            return Ok(body.start_byte());
        }
        if !self.gaps_are_trivia(body, true) {
            return Err(BashDiagnosticKind::SourceGap);
        }
        let mut parts = children(body);
        let Some(last) = parts.pop() else {
            return Err(unsupported(body));
        };
        self.link_parts(parts, owner, elements, operators)?;
        self.link_body(last, owner, elements, operators)
    }

    fn link_parts(
        &mut self,
        parts: Vec<Node<'_>>,
        owner: BashNodeId,
        elements: &mut Vec<BashNodeId>,
        operators: &mut Vec<BashOperator>,
    ) -> Result<(), BashDiagnosticKind> {
        for part in parts {
            if part.kind() == "comment" {
                self.claim(BashSpan::of(part), owner, BashCoverageKind::Trivia);
            } else if let Some(operator) = self.operator(part, owner) {
                if !matches!(
                    operator.kind,
                    BashOperatorKind::And
                        | BashOperatorKind::Or
                        | BashOperatorKind::Pipe
                        | BashOperatorKind::PipeStderr
                ) {
                    return Err(unsupported(part));
                }
                operators.push(operator);
            } else if part.is_named() {
                self.links(part, owner, elements, operators)?;
            } else {
                return Err(unsupported(part));
            }
        }
        Ok(())
    }

    /// The command starting at `start` that a redirected statement's redirects belong to, and the
    /// nodes after a heredoc on its line that continue the command's list or pipeline.
    fn statement_command<'tree>(
        &mut self,
        statement: Node<'tree>,
        start: usize,
        id: BashNodeId,
    ) -> Result<(BashCommand, Vec<Node<'tree>>), BashDiagnosticKind> {
        if let Some(redirect) = heredoc_redirect(statement) {
            return self.heredoc_command(statement, redirect, start, id);
        }
        let mut command = new_command();
        self.range_command(start, statement.end_byte(), id, &mut command)?;
        Ok((self.finished(statement, command)?, Vec::new()))
    }

    fn heredoc_command<'tree>(
        &mut self,
        statement: Node<'tree>,
        redirect: Node<'tree>,
        start: usize,
        id: BashNodeId,
    ) -> Result<(BashCommand, Vec<Node<'tree>>), BashDiagnosticKind> {
        if children(statement).last() != Some(&redirect) {
            return Err(unsupported(statement));
        }
        if !self.gaps_are_trivia(redirect, true) {
            return Err(BashDiagnosticKind::SourceGap);
        }
        let direct = children(redirect);
        let find = |kind: &str| direct.iter().copied().find(|child| child.kind() == kind);
        let (Some(operator), Some(delimiter), Some(body), Some(end)) = (
            direct
                .iter()
                .copied()
                .find(|child| HEREDOC_OPERATORS.contains(&child.kind())),
            find("heredoc_start"),
            find("heredoc_body"),
            find("heredoc_end"),
        ) else {
            return Err(unsupported(redirect));
        };
        let operator_span = BashSpan {
            start: operator.end_byte().saturating_sub(operator.kind().len()),
            end: operator.end_byte(),
        };
        if self.text(&operator_span) != Some(operator.kind()) {
            return Err(BashDiagnosticKind::SourceGap);
        }
        let Some(heredoc) = self
            .reading
            .heredoc(operator_span.start)
            .filter(|heredoc| heredoc.operator.end == operator_span.end)
            .cloned()
        else {
            return Err(self.untrusted());
        };
        let descriptor = self.descriptor(redirect, operator_span.start)?;
        let line_start = descriptor
            .as_ref()
            .map_or(operator_span.start, |span| span.start);
        let mut command = new_command();
        self.range_command(start, line_start, id, &mut command)?;
        let mut tail = Vec::new();
        for (index, child) in direct.iter().copied().enumerate() {
            match (child.kind(), redirect.field_name_for_child(index as u32)) {
                ("pipeline", _) | (_, Some("operator" | "right")) => tail.push(child),
                ("file_redirect", _) => {
                    reject_substitutions(child)?;
                    self.redirect(child, id, &mut command)?;
                }
                ("herestring_redirect", _) => {
                    reject_substitutions(child)?;
                    self.herestring(child, id, &mut command)?;
                }
                (_, Some("argument")) => {
                    reject_substitutions(child)?;
                    self.command_word(child, id, &mut command)?;
                }
                ("comment", _) => self.claim(BashSpan::of(child), id, BashCoverageKind::Trivia),
                ("heredoc_start" | "heredoc_body" | "heredoc_end", _) | (_, Some("descriptor")) => {
                }
                _ if child == operator => {}
                _ => return Err(unsupported(child)),
            }
        }
        let strip_tabs = operator.kind() == TAB_STRIPPING_OPERATOR;
        let (Some(body_start), Some(body_end)) = (
            self.line_start(body.start_byte(), strip_tabs),
            self.line_start(end.start_byte(), strip_tabs),
        ) else {
            return Err(BashDiagnosticKind::SourceGap);
        };
        if delimiter.byte_range() != heredoc.delimiter
            || (body_start..body_end) != heredoc.body
            || !self.terminates(end, &heredoc.terminator)
        {
            return Err(self.untrusted());
        }
        reject_substitutions(body)?;
        let quoted = heredoc.quoted;
        let text = &self.source[body_start..body_end];
        if !quoted && text.contains(BACKTICK) {
            return Err(unsupported(body));
        }
        let literal = (quoted || !text.contains(BODY_EXPANSIONS)).then(|| {
            if strip_tabs {
                strip_leading_tabs(text)
            } else {
                text.to_owned()
            }
        });
        let span = BashSpan {
            start: line_start,
            end: delimiter.end_byte(),
        };
        let body = BashSpan {
            start: body_start,
            end: body_end,
        };
        self.claim(span.clone(), id, BashCoverageKind::Redirect);
        self.claim(body.clone(), id, BashCoverageKind::Payload);
        self.claim(BashSpan::of(end), id, BashCoverageKind::Redirect);
        command
            .parts
            .push(BashCommandPart::Payload(command.payloads.len()));
        command.payloads.push(BashPayload {
            span,
            operator: operator_span,
            descriptor,
            body,
            kind: BashPayloadKind::Heredoc { quoted },
            literal,
        });
        Ok((self.finished(statement, command)?, tail))
    }

    /// Lowers the source between `start` and `end` as one command from a parse of its own, which
    /// shares the deadline of the first and is never made once lowering failed.
    /// tree-sitter-bash leaves a bare `-` written just before a heredoc, as in `python3 - <<EOF`,
    /// out of the statement's tree, and attaches a list's redirects to the whole list.
    fn range_command(
        &mut self,
        start: usize,
        end: usize,
        id: BashNodeId,
        command: &mut BashCommand,
    ) -> Result<(), BashDiagnosticKind> {
        let (Some(deadline), None) = (self.deadline, &self.failure) else {
            return Err(BashDiagnosticKind::SourceGap);
        };
        let tree = parse_tree_range(&self.source, start, end, deadline).map_err(|error| {
            self.failure.get_or_insert(error);
            BashDiagnosticKind::SourceGap
        })?;
        let root = tree.root_node();
        if root.has_error() {
            return Err(BashDiagnosticKind::SyntaxError);
        }
        let [statement] = children(root)[..] else {
            return Err(BashDiagnosticKind::SourceGap);
        };
        if !self.trivia(start, statement.start_byte(), false)
            || !self.trivia(statement.end_byte(), end, false)
        {
            return Err(BashDiagnosticKind::SourceGap);
        }
        if !command_statement(statement.kind()) {
            return Err(unsupported(statement));
        }
        self.command_parts(statement, id, command)
    }

    /// Whether a heredoc's end node is its terminator, with the newline that ends the terminator's
    /// line or without, as the grammar gives either.
    fn terminates(&self, end: Node<'_>, terminator: &Range<usize>) -> bool {
        end.start_byte() == terminator.start
            && (end.end_byte() == terminator.end
                || end.end_byte() == terminator.end + NEWLINE.len()
                    && self.source[terminator.end..].starts_with(NEWLINE))
    }

    /// Where the line holding `offset` starts, allowing only the tabs `<<-` strips before it.
    fn line_start(&self, offset: usize, strip_tabs: bool) -> Option<usize> {
        let before = self.source.get(..offset)?;
        let start = if strip_tabs {
            before.trim_end_matches('\t').len()
        } else {
            offset
        };
        before[..start].ends_with('\n').then_some(start)
    }

    fn delimiter_quoted(&self, heredoc: Node<'_>) -> bool {
        children(heredoc).iter().any(|child| {
            child.kind() == "heredoc_start"
                && self.source[child.byte_range()].contains(DELIMITER_QUOTES)
        })
    }

    /// Bash runs backticks in an unquoted heredoc body, but the grammar leaves them in its text.
    fn hides_commands(&self, heredoc: Node<'_>) -> bool {
        !self.delimiter_quoted(heredoc)
            && children(heredoc).iter().any(|child| {
                child.kind() == "heredoc_body" && self.source[child.byte_range()].contains(BACKTICK)
            })
    }

    fn herestring(
        &mut self,
        node: Node<'_>,
        id: BashNodeId,
        command: &mut BashCommand,
    ) -> Result<(), BashDiagnosticKind> {
        self.one_line(node)?;
        let direct = children(node);
        let (Some(operator), Some(body)) = (direct.iter().rev().nth(1), direct.last()) else {
            return Err(unsupported(node));
        };
        let descriptor = self.descriptor(node, operator.start_byte())?;
        if operator.kind() != HERESTRING_OPERATOR
            || direct.len() != usize::from(descriptor.is_some()) + 2
        {
            return Err(unsupported(node));
        }
        self.read_operator(*operator)?;
        self.read_word(*body)?;
        let span = BashSpan::of(node);
        let operator = BashSpan::of(*operator);
        let literal = decode_static_word(&self.source[body.byte_range()]).map(|mut value| {
            value.push('\n');
            value
        });
        self.claim(
            BashSpan {
                start: span.start,
                end: operator.end,
            },
            id,
            BashCoverageKind::Redirect,
        );
        self.claim(BashSpan::of(*body), id, BashCoverageKind::Payload);
        command
            .parts
            .push(BashCommandPart::Payload(command.payloads.len()));
        command.payloads.push(BashPayload {
            span,
            operator,
            descriptor,
            body: BashSpan::of(*body),
            kind: BashPayloadKind::HereString,
            literal,
        });
        Ok(())
    }

    /// Lists the commands inside a region left unlowered, so a consumer can still find a command
    /// that always needs review there.
    fn record_region(&mut self, node: Node<'_>, region: BashNodeId) {
        let mut stack = vec![node];
        while let Some(current) = stack.pop() {
            match current.kind() {
                kind if kind == "command" || BUILTIN_STATEMENTS.contains(&kind) => {
                    self.record_region_command(current, region)
                }
                TEST_COMMAND if bracket_test(current) => self.record_region_test(current, region),
                "heredoc_redirect" if self.hides_commands(current) => {
                    self.regions.complete = false;
                }
                _ => {}
            }
            stack.extend(children(current).into_iter().rev());
        }
    }

    fn record_region_command(&mut self, node: Node<'_>, region: BashNodeId) {
        if self.regions.commands.len() == MAX_BASH_REGION_COMMANDS {
            self.regions.complete = false;
            return;
        }
        let (words, omitted) = self.region_words(node);
        let hides_words = !omitted.is_empty();
        let hides_commands = omitted
            .iter()
            .any(|text| decode_static_word(text.trim()).is_none());
        let bounded = words.len() <= MAX_BASH_REGION_ARGV_WORDS
            && words
                .iter()
                .map(|word| word.byte_range().len())
                .sum::<usize>()
                <= MAX_BASH_REGION_ARGV_BYTES;
        self.regions.complete &= bounded && !hides_commands;
        let words =
            (bounded && !hides_words).then(|| words.iter().map(|word| self.word(*word)).collect());
        let name = if BUILTIN_STATEMENTS.contains(&node.kind()) {
            node.child(0)
        } else {
            node.child_by_field_name("name")
        };
        let executable = name.and_then(|name| decode_static_word(&self.source[name.byte_range()]));
        self.regions.commands.push(BashRegionCommand {
            region,
            span: BashSpan::of(node),
            executable,
            words,
        });
    }

    /// A `[ … ]` inside a region, which Bash runs as a builtin, with each part of the expression
    /// it reads as one word.
    fn record_region_test(&mut self, node: Node<'_>, region: BashNodeId) {
        if self.regions.commands.len() == MAX_BASH_REGION_COMMANDS {
            self.regions.complete = false;
            return;
        }
        let mut words = Vec::new();
        let listed = self.test_word_nodes(node, &mut words);
        let bounded = words.len() <= MAX_BASH_REGION_ARGV_WORDS
            && words
                .iter()
                .map(|word| word.byte_range().len())
                .sum::<usize>()
                <= MAX_BASH_REGION_ARGV_BYTES;
        self.regions.complete &= bounded;
        let words =
            (listed && bounded).then(|| words.iter().map(|word| self.word(*word)).collect());
        self.regions.commands.push(BashRegionCommand {
            region,
            span: BashSpan::of(node),
            executable: Some(BRACKET_TEST.to_owned()),
            words,
        });
    }

    /// The parts of a test expression Bash reads as one word each, as `test_words` lowers them,
    /// or `false` when a part holds none.
    fn test_word_nodes<'tree>(&self, node: Node<'tree>, words: &mut Vec<Node<'tree>>) -> bool {
        if self.reading.is_word(node.start_byte(), node.end_byte()) {
            words.push(node);
            return true;
        }
        let parts = children(node);
        !parts.is_empty()
            && parts
                .into_iter()
                .all(|part| self.test_word_nodes(part, words))
    }

    /// A region command's words in source order, with those the grammar attaches to redirects
    /// written after the statements the command ends, and the source the tree leaves out there.
    fn region_words<'tree>(&self, command: Node<'tree>) -> (Vec<Node<'tree>>, Vec<&str>) {
        let mut words = Vec::new();
        let mut omitted = Vec::new();
        let mut node = command;
        loop {
            omitted.extend(self.omitted(node));
            let builtin = BUILTIN_STATEMENTS.contains(&node.kind());
            for (index, child) in children(node).into_iter().enumerate() {
                match child.kind() {
                    "file_redirect" => {
                        words.extend(field_children(child, "destination").into_iter().skip(1));
                    }
                    "heredoc_redirect" => words.extend(field_children(child, "argument")),
                    "comment" => continue,
                    _ if builtin
                        || matches!(
                            node.field_name_for_child(index as u32),
                            Some("name" | "argument")
                        ) =>
                    {
                        words.push(child);
                        continue;
                    }
                    _ => continue,
                }
                omitted.extend(self.omitted(child));
            }
            match node.parent() {
                Some(parent) if ends(parent, node) => node = parent,
                _ => break,
            }
        }
        words.sort_by_key(Node::start_byte);
        (words, omitted)
    }

    /// The source between a node's children that is neither in the tree nor trivia.
    fn omitted(&self, node: Node<'_>) -> Vec<&str> {
        let mut offset = node.start_byte();
        let mut omitted = Vec::new();
        for (start, end) in children(node)
            .iter()
            .map(|child| (child.start_byte(), child.end_byte()))
            .chain([(node.end_byte(), node.end_byte())])
        {
            if let Some(text) = self
                .source
                .get(offset..start)
                .filter(|_| !self.trivia(offset, start, true))
            {
                omitted.push(text);
            }
            offset = offset.max(end);
        }
        omitted
    }

    fn newlines(
        &mut self,
        start: usize,
        end: usize,
        owner: BashNodeId,
        operators: &mut Vec<BashOperator>,
    ) {
        let mut offset = start;
        while offset < end {
            if self.source.as_bytes()[offset..end].starts_with(b"\\\n") {
                offset += 2;
                continue;
            }
            if self.source.as_bytes()[offset] == b'\n' {
                let span = BashSpan {
                    start: offset,
                    end: offset + 1,
                };
                self.claim(
                    span.clone(),
                    owner,
                    BashCoverageKind::Operator(BashOperatorKind::Newline),
                );
                operators.push(BashOperator {
                    span,
                    kind: BashOperatorKind::Newline,
                });
            }
            offset += 1;
        }
    }

    fn operator(&mut self, node: Node<'_>, owner: BashNodeId) -> Option<BashOperator> {
        if node.is_named() {
            return None;
        }
        let kind = match node.kind() {
            ";" => BashOperatorKind::Semicolon,
            "\n" => BashOperatorKind::Newline,
            "&&" => BashOperatorKind::And,
            "||" => BashOperatorKind::Or,
            "|" => BashOperatorKind::Pipe,
            "|&" => BashOperatorKind::PipeStderr,
            "&" => BashOperatorKind::Background,
            "(" => BashOperatorKind::OpenSubshell,
            ")" => BashOperatorKind::CloseSubshell,
            "{" => BashOperatorKind::OpenBrace,
            "}" => BashOperatorKind::CloseBrace,
            _ => return None,
        };
        if self.source.get(node.byte_range()) != Some(node.kind()) {
            return None;
        }
        let span = BashSpan::of(node);
        let read = if matches!(
            kind,
            BashOperatorKind::OpenBrace | BashOperatorKind::CloseBrace
        ) {
            self.reading.is_word(span.start, span.end) && self.reading.is_brace(span.start)
        } else {
            self.reading.is_operator(span.start, span.end)
        };
        if !read {
            self.untrusted();
            return None;
        }
        self.claim(
            span.clone(),
            owner,
            BashCoverageKind::Operator(kind.clone()),
        );
        Some(BashOperator { span, kind })
    }

    fn command_parts(
        &mut self,
        node: Node<'_>,
        id: BashNodeId,
        command: &mut BashCommand,
    ) -> Result<(), BashDiagnosticKind> {
        let test = node.kind() == TEST_COMMAND;
        if test && !bracket_test(node) {
            return Err(unsupported(node));
        }
        self.one_line(node)?;
        reject_substitutions(node)?;
        if test {
            return self.test_words(node, id, command);
        }
        let builtin = BUILTIN_STATEMENTS.contains(&node.kind());
        for (index, child) in children(node).into_iter().enumerate() {
            match child.kind() {
                "comment" => self.claim(BashSpan::of(child), id, BashCoverageKind::Trivia),
                _ if builtin => self.command_word(child, id, command)?,
                kind if command_statement(kind) && node.kind() == "redirected_statement" => {
                    self.command_parts(child, id, command)?
                }
                "command_name" => self.command_word(child, id, command)?,
                "variable_assignment" => {
                    command
                        .parts
                        .push(BashCommandPart::Assignment(command.assignments.len()));
                    command.assignments.push(self.assignment(child, id)?);
                }
                "file_redirect" => self.redirect(child, id, command)?,
                "herestring_redirect" => self.herestring(child, id, command)?,
                _ if node.field_name_for_child(index as u32) == Some("argument") => {
                    self.command_word(child, id, command)?
                }
                _ => return Err(unsupported(child)),
            }
        }
        Ok(())
    }

    /// The words of `[ … ]`: each part of the expression the grammar parses that Bash reads as one
    /// word, `[` and `]` included.
    fn test_words(
        &mut self,
        node: Node<'_>,
        id: BashNodeId,
        command: &mut BashCommand,
    ) -> Result<(), BashDiagnosticKind> {
        if self.reading.is_word(node.start_byte(), node.end_byte()) {
            return self.command_word(node, id, command);
        }
        self.one_line(node)?;
        let parts = children(node);
        if parts.is_empty() {
            return Err(unsupported(node));
        }
        for part in parts {
            self.test_words(part, id, command)?;
        }
        Ok(())
    }

    fn command_word(
        &mut self,
        node: Node<'_>,
        id: BashNodeId,
        command: &mut BashCommand,
    ) -> Result<(), BashDiagnosticKind> {
        self.read_word(node)?;
        if self.reads_as_descriptor(node) {
            return Err(self.untrusted());
        }
        self.claim(BashSpan::of(node), id, BashCoverageKind::Word);
        command
            .parts
            .push(BashCommandPart::Word(command.words.len()));
        command.words.push(self.word(node));
        Ok(())
    }

    fn word(&self, node: Node<'_>) -> BashWord {
        let span = BashSpan::of(node);
        let source = &self.source[span.start..span.end];
        let literal = decode_static_word(source);
        let mut fragments = Vec::new();
        self.fragments(node, &mut fragments);
        BashWord {
            span,
            literal,
            fragments,
        }
    }

    fn fragments(&self, node: Node<'_>, fragments: &mut Vec<BashWordFragment>) {
        if matches!(node.kind(), "concatenation" | "command_name") && node.child_count() > 0 {
            for child in children(node) {
                self.fragments(child, fragments);
            }
            return;
        }
        let span = BashSpan::of(node);
        let source = &self.source[span.start..span.end];
        let quoting = if source.starts_with("$'") {
            BashQuoting::AnsiC
        } else if source.starts_with("$\"") {
            BashQuoting::Translated
        } else if source.starts_with('\'') {
            BashQuoting::Single
        } else if source.starts_with('"') {
            BashQuoting::Double
        } else {
            BashQuoting::Unquoted
        };
        let value = decode_static_word(source).map_or_else(
            || BashFragmentValue::Dynamic(node.kind().to_owned()),
            BashFragmentValue::Literal,
        );
        fragments.push(BashWordFragment {
            span,
            quoting,
            value,
        });
    }

    fn assignment(
        &mut self,
        node: Node<'_>,
        id: BashNodeId,
    ) -> Result<BashAssignment, BashDiagnosticKind> {
        reject_substitutions(node)?;
        let Some(name) = node.child_by_field_name("name") else {
            return Err(unsupported(node));
        };
        if name.kind() != "variable_name" {
            return Err(unsupported(node));
        }
        self.one_line(node)?;
        self.read_word(node)?;
        let assigned = self
            .source
            .get(node.byte_range())
            .and_then(|text| assigned_name(text.as_bytes()));
        if name.start_byte() != node.start_byte()
            || assigned.map(<[u8]>::len) != Some(name.byte_range().len())
        {
            return Err(self.untrusted());
        }
        let direct = children(node);
        if !direct.iter().any(|child| child.kind() == "=") {
            return Err(unsupported(node));
        }
        let value = if let Some(value) = node
            .child_by_field_name("value")
            .filter(|value| !value.byte_range().is_empty())
        {
            if value.kind() == "array" {
                return Err(unsupported(node));
            }
            self.word(value)
        } else {
            BashWord {
                span: BashSpan {
                    start: node.end_byte(),
                    end: node.end_byte(),
                },
                literal: Some(String::new()),
                fragments: Vec::new(),
            }
        };
        let span = BashSpan::of(node);
        self.claim(span.clone(), id, BashCoverageKind::Assignment);
        Ok(BashAssignment {
            span,
            name: self.source[name.byte_range()].to_owned(),
            value,
        })
    }

    fn redirect(
        &mut self,
        node: Node<'_>,
        id: BashNodeId,
        command: &mut BashCommand,
    ) -> Result<(), BashDiagnosticKind> {
        self.one_line(node)?;
        let direct = children(node);
        let Some(operator) = direct.iter().find(|child| !child.is_named()) else {
            return Err(BashDiagnosticKind::AmbiguousRedirect);
        };
        self.read_operator(*operator)?;
        let kind = match operator.kind() {
            "<" => BashRedirectKind::Read,
            ">" => BashRedirectKind::Write,
            ">>" => BashRedirectKind::Append,
            "&>" => BashRedirectKind::WriteBoth,
            "&>>" => BashRedirectKind::AppendBoth,
            "<&" => BashRedirectKind::DuplicateInput,
            ">&" => BashRedirectKind::DuplicateOutput,
            ">|" => BashRedirectKind::Clobber,
            "<&-" => BashRedirectKind::CloseInput,
            ">&-" => BashRedirectKind::CloseOutput,
            _ => return Err(BashDiagnosticKind::AmbiguousRedirect),
        };
        let descriptor = self.descriptor(node, operator.start_byte())?;
        let mut destinations = Vec::new();
        for (index, child) in direct.iter().enumerate() {
            match node.field_name_for_child(index as u32) {
                Some("destination") => destinations.push(*child),
                Some("descriptor") => {}
                _ if child == operator => {}
                _ => return Err(BashDiagnosticKind::AmbiguousRedirect),
            }
        }
        let close = matches!(
            kind,
            BashRedirectKind::CloseInput | BashRedirectKind::CloseOutput
        );
        if close && !destinations.is_empty() || !close && destinations.is_empty() {
            return Err(BashDiagnosticKind::AmbiguousRedirect);
        }
        if let Some(target) = destinations.first() {
            self.read_word(*target)?;
        }
        let target = destinations.first().map(|target| self.word(*target));
        let span = BashSpan {
            start: node.start_byte(),
            end: target
                .as_ref()
                .map_or(operator.end_byte(), |word| word.span.end),
        };
        self.claim(span.clone(), id, BashCoverageKind::Redirect);
        command
            .parts
            .push(BashCommandPart::Redirect(command.redirects.len()));
        command.redirects.push(BashRedirect {
            span,
            operator: BashSpan::of(*operator),
            kind,
            descriptor,
            target,
        });
        for argument in destinations.into_iter().skip(1) {
            self.command_word(argument, id, command)?;
        }
        Ok(())
    }

    /// An operator node whose text is its kind and which Bash reads as one operator.
    fn read_operator(&mut self, node: Node<'_>) -> Result<(), BashDiagnosticKind> {
        if self.source.get(node.byte_range()) == Some(node.kind())
            && self.reading.is_operator(node.start_byte(), node.end_byte())
        {
            Ok(())
        } else {
            Err(self.untrusted())
        }
    }

    /// A redirection's descriptor: the one child its field names, a word right before the
    /// operator that Bash reads as a descriptor.
    fn descriptor(
        &mut self,
        redirect: Node<'_>,
        operator: usize,
    ) -> Result<Option<BashSpan>, BashDiagnosticKind> {
        let fielded: Vec<_> = children(redirect)
            .into_iter()
            .enumerate()
            .filter(|(index, _)| redirect.field_name_for_child(*index as u32) == Some("descriptor"))
            .map(|(_, child)| child)
            .collect();
        let descriptor = match (&fielded[..], redirect.child_by_field_name("descriptor")) {
            ([], None) => return Ok(None),
            ([fielded], Some(descriptor)) if *fielded == descriptor => descriptor,
            _ => return Err(self.untrusted()),
        };
        self.read_word(descriptor)?;
        if descriptor.end_byte() != operator || !self.reads_as_descriptor(descriptor) {
            return Err(self.untrusted());
        }
        Ok(Some(BashSpan::of(descriptor)))
    }

    /// Whether Bash reads `node`'s text as the descriptor of the redirection right after it.
    fn reads_as_descriptor(&self, node: Node<'_>) -> bool {
        let bytes = self.source.as_bytes();
        bytes
            .get(node.byte_range())
            .is_some_and(|text| descriptor(text, bytes.get(node.end_byte())))
    }

    fn claim_unknown_with_payloads(&mut self, node: Node<'_>, id: BashNodeId) {
        let mut payloads = Vec::new();
        let mut stack = vec![node];
        while let Some(child) = stack.pop() {
            if matches!(child.kind(), "heredoc_body" | "herestring_redirect") {
                payloads.push(BashSpan::of(child));
            } else {
                stack.extend(children(child));
            }
        }
        payloads.sort_by_key(|span| span.start);
        let mut offset = node.start_byte();
        for payload in payloads {
            self.claim(
                BashSpan {
                    start: offset,
                    end: payload.start,
                },
                id,
                BashCoverageKind::Unknown,
            );
            offset = payload.end;
            self.claim(payload, id, BashCoverageKind::Payload);
        }
        self.claim(
            BashSpan {
                start: offset,
                end: node.end_byte(),
            },
            id,
            BashCoverageKind::Unknown,
        );
    }

    fn finish_coverage(&mut self) {
        if !self.comments_are_bash_comments() {
            self.failure
                .get_or_insert(BashParseError::UnaccountedSource);
        }
        self.coverage.sort_by_key(|coverage| coverage.span.start);
        let claimed = take(&mut self.coverage);
        let mut offset = 0;
        for coverage in claimed {
            if coverage.span.start < offset {
                self.diagnostics.push(BashDiagnostic {
                    span: coverage.span,
                    kind: BashDiagnosticKind::OverlappingCoverage,
                });
                continue;
            }
            self.cover_gap(offset, coverage.span.start);
            offset = coverage.span.end;
            self.coverage.push(coverage);
        }
        self.cover_gap(offset, self.source.len());
        if !self.is_complete() {
            for node in &mut self.nodes {
                if let BashNodeKind::Command { command } = &mut node.structure {
                    command.complete = false;
                }
            }
        }
    }

    /// Source no node claimed is whitespace and line continuations, or the tree does not
    /// account for it.
    fn cover_gap(&mut self, start: usize, end: usize) {
        if start == end {
            return;
        }
        if self.trivia(start, end, true) {
            self.claim(BashSpan { start, end }, self.root, BashCoverageKind::Trivia);
        } else {
            self.failure
                .get_or_insert(BashParseError::UnaccountedSource);
        }
    }

    /// Whether every comment the tree claimed starts where Bash starts one and stays on its line.
    fn comments_are_bash_comments(&self) -> bool {
        let read = self.reading.comments();
        self.coverage
            .iter()
            .filter(|covered| covered.role == BashCoverageKind::Trivia)
            .map(|covered| &covered.span)
            .all(|span| {
                read.binary_search_by_key(&span.start, |comment| comment.start)
                    .is_ok_and(|index| span.end <= read[index].end)
            })
    }
}

fn reject_substitutions(node: Node<'_>) -> Result<(), BashDiagnosticKind> {
    let mut stack = vec![node];
    while let Some(child) = stack.pop() {
        if matches!(
            child.kind(),
            "command_substitution" | "process_substitution" | "arithmetic_expansion"
        ) {
            return Err(unsupported(child));
        }
        stack.extend(children(child));
    }
    Ok(())
}

/// A tilde starting a word, or following `=` or `:` where Bash may read the
/// word as an assignment, names a home directory. Anywhere else it is a
/// character like any other, as in the revision `HEAD~3`.
pub(crate) fn decode_static_word(word: &str) -> Option<String> {
    let mut decoded = String::new();
    let mut characters = word.chars();
    let mut quote = None;
    let mut has_word = false;
    let mut previous = None;
    let last_close = word.rfind(']');
    while let Some(character) = characters.next() {
        let after = previous.replace(character);
        match (quote, character) {
            (None, '~') if after.is_some_and(|after| !matches!(after, '=' | ':')) => {
                decoded.push(character);
                has_word = true;
            }
            (None, '\'') => {
                quote = Some('\'');
                has_word = true;
            }
            (None, '"') => {
                quote = Some('"');
                has_word = true;
            }
            (Some('\''), '\'') | (Some('"'), '"') => quote = None,
            (Some('\''), value) => decoded.push(value),
            (Some('"'), '$' | '`') => return None,
            (Some('"'), '\\') => {
                let escaped = characters.next()?;
                if matches!(escaped, '$' | '`' | '"' | '\\') {
                    decoded.push(escaped);
                } else if escaped != '\n' {
                    decoded.push('\\');
                    decoded.push(escaped);
                }
            }
            (Some('"'), value) => decoded.push(value),
            (None, '\\') => {
                let escaped = characters.next()?;
                if escaped != '\n' {
                    decoded.push(escaped);
                    has_word = true;
                }
            }
            (None, '{') if characters.as_str().starts_with('}') => {
                characters.next();
                previous = Some('}');
                decoded.push_str(EMPTY_BRACES);
                has_word = true;
            }
            (None, '[')
                if last_close
                    .is_none_or(|close| close < word.len() - characters.as_str().len()) =>
            {
                decoded.push(character);
                has_word = true;
            }
            (
                None,
                '$' | '`' | '*' | '?' | '[' | '{' | '~' | '(' | ')' | '<' | '>' | ';' | '&' | '|',
            ) => return None,
            (None, value) if value.is_whitespace() || value.is_control() => return None,
            (None, value) => {
                decoded.push(value);
                has_word = true;
            }
            _ => return None,
        }
    }
    (quote.is_none() && has_word).then_some(decoded)
}

fn retained_word_bytes(word: &BashWord) -> usize {
    word.literal
        .as_ref()
        .map_or(0, String::capacity)
        .saturating_add(
            word.fragments
                .capacity()
                .saturating_mul(size_of::<BashWordFragment>()),
        )
        .saturating_add(
            word.fragments
                .iter()
                .map(|fragment| match &fragment.value {
                    BashFragmentValue::Literal(value) | BashFragmentValue::Dynamic(value) => {
                        value.capacity()
                    }
                })
                .fold(0, usize::saturating_add),
        )
}

fn retained_assignments_bytes(assignments: &Vec<BashAssignment>) -> usize {
    assignments
        .capacity()
        .saturating_mul(size_of::<BashAssignment>())
        .saturating_add(
            assignments
                .iter()
                .map(|assignment| {
                    assignment
                        .name
                        .capacity()
                        .saturating_add(retained_word_bytes(&assignment.value))
                })
                .fold(0, usize::saturating_add),
        )
}

pub(super) fn retained_diagnostic_bytes(kind: &BashDiagnosticKind) -> usize {
    match kind {
        BashDiagnosticKind::UnsupportedSyntax(kind) => kind.capacity(),
        _ => 0,
    }
}

pub(super) fn retained_inventory_bytes(inventory: &BashRegionInventory) -> usize {
    inventory
        .commands
        .capacity()
        .saturating_mul(size_of::<BashRegionCommand>())
        .saturating_add(
            inventory
                .commands
                .iter()
                .map(|command| {
                    command
                        .executable
                        .as_ref()
                        .map_or(0, String::capacity)
                        .saturating_add(command.words.as_ref().map_or(0, |words| {
                            words
                                .capacity()
                                .saturating_mul(size_of::<BashWord>())
                                .saturating_add(
                                    words
                                        .iter()
                                        .map(retained_word_bytes)
                                        .fold(0, usize::saturating_add),
                                )
                        }))
                })
                .fold(0, usize::saturating_add),
        )
}

pub(super) fn retained_node_bytes(node: &BashNode) -> usize {
    match &node.structure {
        BashNodeKind::Sequence { items, separators } => items
            .capacity()
            .saturating_mul(size_of::<BashNodeId>())
            .saturating_add(
                separators
                    .capacity()
                    .saturating_mul(size_of::<BashOperator>()),
            ),
        BashNodeKind::Pipeline {
            commands,
            operators,
        } => commands
            .capacity()
            .saturating_mul(size_of::<BashNodeId>())
            .saturating_add(
                operators
                    .capacity()
                    .saturating_mul(size_of::<BashOperator>()),
            ),
        BashNodeKind::Command { command } => command
            .words
            .capacity()
            .saturating_mul(size_of::<BashWord>())
            .saturating_add(
                command
                    .parts
                    .capacity()
                    .saturating_mul(size_of::<BashCommandPart>()),
            )
            .saturating_add(
                command
                    .redirects
                    .capacity()
                    .saturating_mul(size_of::<BashRedirect>()),
            )
            .saturating_add(
                command
                    .payloads
                    .capacity()
                    .saturating_mul(size_of::<BashPayload>()),
            )
            .saturating_add(
                command
                    .words
                    .iter()
                    .map(retained_word_bytes)
                    .fold(0, usize::saturating_add),
            )
            .saturating_add(retained_assignments_bytes(&command.assignments))
            .saturating_add(
                command
                    .redirects
                    .iter()
                    .filter_map(|redirect| redirect.target.as_ref())
                    .map(retained_word_bytes)
                    .fold(0, usize::saturating_add),
            )
            .saturating_add(
                command
                    .payloads
                    .iter()
                    .filter_map(|payload| payload.literal.as_ref())
                    .map(String::capacity)
                    .fold(0, usize::saturating_add),
            ),
        BashNodeKind::Assignments { assignments } => retained_assignments_bytes(assignments),
        BashNodeKind::Unknown { reason } => retained_diagnostic_bytes(reason),
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use crate::bash::{BashParseError, parse_bash};

    #[test]
    fn an_unclaimed_argument_fails_lowering_instead_of_becoming_trivia() {
        let mut program = parse_bash("cat retained omitted").unwrap();
        let removed = program
            .coverage
            .iter()
            .position(|covered| program.text(&covered.span) == Some("omitted"))
            .unwrap();
        program.coverage.remove(removed);
        program.finish_coverage();
        assert_eq!(program.failure, Some(BashParseError::UnaccountedSource));
    }
}
