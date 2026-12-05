use std::time::Instant;

use tokio_util::sync::CancellationToken;
use workcell_syntax_runtime::{Cancel, Node, SyntaxError, SyntaxTree, abi::Status};

use crate::FilesystemError;

use super::model::LineRange;

#[derive(Debug)]
pub(super) enum ParseFailure {
    Cancelled,
    Deadline,
    NodeLimit,
    DepthLimit,
    /// The syntax guest trapped, returned invalid output, refused the source, or could not start.
    Guest(SyntaxError),
}

impl From<SyntaxError> for ParseFailure {
    fn from(error: SyntaxError) -> Self {
        match error {
            SyntaxError::Cancelled => Self::Cancelled,
            SyntaxError::Deadline => Self::Deadline,
            SyntaxError::Refused(Status::TooManyNodes) => Self::NodeLimit,
            error => Self::Guest(error),
        }
    }
}

impl ParseFailure {
    pub(super) fn into_filesystem_error(self) -> FilesystemError {
        match self {
            Self::Cancelled => FilesystemError::Aborted,
            Self::Deadline => FilesystemError::message("Index parser deadline exceeded"),
            Self::NodeLimit => FilesystemError::invalid("Index post-parse node limit exceeded"),
            Self::DepthLimit => FilesystemError::invalid("Index post-parse depth limit exceeded"),
            Self::Guest(error) => FilesystemError::message(format!("Index parser failed: {error}")),
        }
    }
}

pub(super) struct ExtractionGuard {
    cancellation: CancellationToken,
    deadline: Instant,
}

impl ExtractionGuard {
    pub(super) fn new(cancellation: CancellationToken, deadline: Instant) -> Self {
        Self {
            cancellation,
            deadline,
        }
    }

    pub(super) const fn deadline(&self) -> Instant {
        self.deadline
    }

    /// The cancellation the syntax guest polls on every epoch tick.
    pub(super) fn cancel(&self) -> Cancel {
        let cancellation = self.cancellation.clone();
        Cancel::new(move || cancellation.is_cancelled())
    }

    pub(super) fn check(&self) -> Result<(), ParseFailure> {
        if self.cancellation.is_cancelled() {
            Err(ParseFailure::Cancelled)
        } else if Instant::now() >= self.deadline {
            Err(ParseFailure::Deadline)
        } else {
            Ok(())
        }
    }

    /// Why a parse stopped once its permit was revoked, which only cancellation or the deadline
    /// does.
    pub(super) fn interruption(&self) -> ParseFailure {
        if self.cancellation.is_cancelled() {
            ParseFailure::Cancelled
        } else {
            ParseFailure::Deadline
        }
    }
}

pub(super) struct Context<'a> {
    source: &'a str,
    guard: &'a ExtractionGuard,
}

impl<'a> Context<'a> {
    pub(super) const fn new(source: &'a str, guard: &'a ExtractionGuard) -> Self {
        Self { source, guard }
    }

    pub(super) fn check(&self) -> Result<(), ParseFailure> {
        self.guard.check()
    }

    pub(super) fn text(&self, node: Node<'_>) -> &'a str {
        self.source
            .get(node.start_byte()..node.end_byte())
            .unwrap_or_default()
    }

    pub(super) fn children<'tree>(
        &self,
        node: Node<'tree>,
    ) -> Result<Vec<Node<'tree>>, ParseFailure> {
        self.check()?;
        let mut cursor = node.walk();
        node.children(&mut cursor)
            .map(|child| {
                self.check()?;
                Ok(child)
            })
            .collect()
    }

    pub(super) fn named_children<'tree>(
        &self,
        node: Node<'tree>,
    ) -> Result<Vec<Node<'tree>>, ParseFailure> {
        self.check()?;
        let mut cursor = node.walk();
        node.named_children(&mut cursor)
            .map(|child| {
                self.check()?;
                Ok(child)
            })
            .collect()
    }

    pub(super) fn fields<'tree>(
        &self,
        node: Node<'tree>,
        name: &str,
    ) -> Result<Vec<Node<'tree>>, ParseFailure> {
        self.check()?;
        let mut cursor = node.walk();
        node.children_by_field_name(name, &mut cursor)
            .map(|child| {
                self.check()?;
                Ok(child)
            })
            .collect()
    }

    pub(super) fn field<'tree>(
        &self,
        node: Node<'tree>,
        name: &str,
    ) -> Result<Option<Node<'tree>>, ParseFailure> {
        Ok(self.fields(node, name)?.into_iter().next())
    }

    pub(super) fn child<'tree>(
        &self,
        node: Node<'tree>,
        kind: &str,
    ) -> Result<Option<Node<'tree>>, ParseFailure> {
        Ok(self
            .children(node)?
            .into_iter()
            .find(|child| child.kind() == kind))
    }

    pub(super) fn range(&self, node: Node<'_>) -> LineRange {
        LineRange::from_node(node)
    }
}

/// Refuses a tree deeper than `max_depth`, the root at depth 1. The guest already refused one with
/// more nodes than the limit.
pub(super) fn inspect_tree(
    tree: &SyntaxTree,
    max_depth: usize,
    guard: &ExtractionGuard,
) -> Result<(), ParseFailure> {
    let mut cursor = tree.walk();
    loop {
        guard.check()?;
        if cursor.goto_first_child() {
            if usize::try_from(cursor.depth()).map_or(true, |depth| depth >= max_depth) {
                return Err(ParseFailure::DepthLimit);
            }
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                return Ok(());
            }
        }
    }
}
