//! A source kept parsed in the guest, so edits reparse incrementally and queries, S-expressions
//! and node-rooted searches run against it.

use std::ptr;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, TryLockError};
use std::thread;
use std::time::Duration;

use crate::abi::{self, Edit, NODE_HAS_CHANGES, NodeRow, ParseOutput, Status};
use crate::error::SyntaxError;
use crate::instance::{Call, Instance, ParseRequest, QueryKind, QueryRows};
use crate::memo::Work;
use crate::query::{Query, QueryMatch, QueryOptions};
use crate::runtime::{ParseOptions, Placement, SyntaxRuntime, call};
use crate::tree::{InputEdit, Language, Node, SyntaxTree, wire_point, wire_usize};

/// How often a call waiting for another on the same document checks its bounds.
const GUEST_POLL: Duration = Duration::from_millis(1);

/// Where a document's tree lives in the guest: the instance that holds it and its handle there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct GuestTree {
    instance: u64,
    handle: u32,
}

/// tree-sitter's `Tree` together with the source it was parsed from. The node table answers
/// every `Node` method on the host; the guest keeps the tree itself for incremental reparsing and
/// queries. When the instance holding it is discarded, the next call that needs it parses the
/// source again in another.
#[derive(Debug)]
pub struct Document {
    runtime: SyntaxRuntime,
    source: Arc<[u8]>,
    ranges: Vec<abi::Range>,
    limits: abi::Limits,
    fields: Option<Vec<u16>>,
    tree: SyntaxTree,
    guest: Mutex<Option<GuestTree>>,
}

impl Document {
    /// Parses `source`, which documents parsing other ranges of the same text can share.
    pub fn parse(
        runtime: &SyntaxRuntime,
        language: &Language,
        source: impl Into<Arc<[u8]>>,
        options: &ParseOptions,
    ) -> Result<Self, SyntaxError> {
        let source = source.into();
        let ranges = options.wire_ranges(&source)?;
        let fields = options.field_ids(language);
        let bounds = options.call();
        let (tree, guest) = runtime.guard(language.grammar(), &source, Work::Parse, || {
            let mut lease = runtime.lease(Placement::Keeping { prefer: None }, &bounds)?;
            let request = ParseRequest {
                language,
                source: &source,
                ranges: &ranges,
                limits: &options.limits,
                fields: fields.as_deref(),
            };
            let output = lease.guarded(&bounds, |instance| instance.parse(&request, 0, true))?;
            let guest = GuestTree {
                instance: lease.id,
                handle: output.tree,
            };
            Ok((
                SyntaxTree::new(language.clone(), output, fields.clone()),
                guest,
            ))
        })?;
        Ok(Self {
            runtime: runtime.clone(),
            source,
            ranges,
            limits: options.limits.clone(),
            fields,
            tree,
            guest: Mutex::new(Some(guest)),
        })
    }

    #[must_use]
    pub fn tree(&self) -> &SyntaxTree {
        &self.tree
    }

    #[must_use]
    pub fn root_node(&self) -> Node<'_> {
        self.tree.root_node()
    }

    #[must_use]
    pub fn source(&self) -> &[u8] {
        &self.source
    }

    /// tree-sitter's `Tree::edit` followed by `Parser::parse` with the edited tree as the old
    /// one. `source` is the whole text after the edit. When the guest fails reparsing against the
    /// kept tree, the source is parsed again from scratch in a fresh instance. On failure the
    /// document keeps its previous source and tree.
    pub fn edit(
        &mut self,
        edit: &InputEdit,
        source: impl Into<Arc<[u8]>>,
        options: &ParseOptions,
    ) -> Result<(), SyntaxError> {
        let source = source.into();
        let wire = wire_edit(edit)?;
        let ranges = options.wire_ranges(&source)?;
        let previous = self
            .guest
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        let runtime = &self.runtime;
        let language = self.tree.language().clone();
        let fields = options.field_ids(&language);
        let request = ParseRequest {
            language: &language,
            source: &source,
            ranges: &ranges,
            limits: &options.limits,
            fields: fields.as_deref(),
        };
        let bounds = options.call();
        let mut edited = false;
        let parsed = runtime.guard(language.grammar(), &source, Work::Parse, || {
            let (used, attempt) = reparse(runtime, &request, &bounds, previous, &wire);
            edited = used;
            let (output, guest) = match attempt {
                Err(error) if used && error.faulted_guest() => {
                    reparse(runtime, &request, &bounds, None, &wire).1
                }
                attempt => attempt,
            }?;
            Ok((
                SyntaxTree::new(language.clone(), output, fields.clone()),
                guest,
            ))
        });
        let untouched = previous.filter(|_| !edited);
        let (tree, guest) = match parsed {
            Ok(parsed) => parsed,
            Err(error) => {
                *self.guest.get_mut().unwrap_or_else(PoisonError::into_inner) = untouched;
                return Err(error);
            }
        };
        if let Some(stale) = untouched {
            self.runtime.orphan(stale.instance, stale.handle);
        }
        self.source = source;
        self.ranges = ranges;
        self.limits = options.limits.clone();
        self.fields = fields;
        self.tree = tree;
        *self.guest.get_mut().unwrap_or_else(PoisonError::into_inner) = Some(guest);
        Ok(())
    }

    /// tree-sitter's `Node::to_sexp`, which the guest renders from the tree it keeps.
    pub fn to_sexp(&self, node: Node<'_>) -> Result<String, SyntaxError> {
        let index = self.own(node)?;
        self.with_guest(Work::Sexp, &call(None, None), |instance, handle| {
            instance.sexp(handle, index)
        })
    }

    /// tree-sitter's `QueryCursor::matches` over `node`.
    pub fn matches<'document>(
        &'document self,
        query: &Query,
        node: Node<'document>,
        options: &QueryOptions,
    ) -> Result<Vec<QueryMatch<'document>>, SyntaxError> {
        let QueryRows::Matches(matches) = self.run(QueryKind::Matches, query, node, options)?
        else {
            return Err(SyntaxError::Refused(Status::InvalidInput));
        };
        Ok(matches
            .iter()
            .map(|matched| QueryMatch::resolve(&self.tree, matched))
            .collect())
    }

    /// tree-sitter's `QueryCursor::captures` over `node`: each match with the position of the
    /// capture it is yielded for, in capture order.
    pub fn captures<'document>(
        &'document self,
        query: &Query,
        node: Node<'document>,
        options: &QueryOptions,
    ) -> Result<Vec<(QueryMatch<'document>, usize)>, SyntaxError> {
        let QueryRows::Captures(events) = self.run(QueryKind::Captures, query, node, options)?
        else {
            return Err(SyntaxError::Refused(Status::InvalidInput));
        };
        Ok(events
            .iter()
            .map(|event| {
                (
                    QueryMatch::resolve(&self.tree, &event.matched),
                    event.position as usize,
                )
            })
            .collect())
    }

    fn run(
        &self,
        kind: QueryKind,
        query: &Query,
        node: Node<'_>,
        options: &QueryOptions,
    ) -> Result<QueryRows, SyntaxError> {
        let index = self.own(node)?;
        if query.grammar() != self.tree.grammar() {
            return Err(SyntaxError::Refused(Status::GrammarMismatch));
        }
        let range = options.range();
        let limits = options.limits();
        let node_count = self.tree.node_count();
        self.with_guest(
            Work::Query(query.key()),
            &options.call(),
            |instance, handle| {
                let (compiled, _) = instance.query(query.key())?;
                instance.run_query(
                    kind,
                    handle,
                    compiled,
                    query.info(),
                    index,
                    &range,
                    node_count,
                    &limits,
                )
            },
        )
    }

    fn own(&self, node: Node<'_>) -> Result<u32, SyntaxError> {
        if !ptr::eq(node.tree(), &self.tree) {
            return Err(SyntaxError::Refused(Status::UnknownNode));
        }
        u32::try_from(node.id()).map_err(|_| SyntaxError::Refused(Status::UnknownNode))
    }

    /// Runs `operation` on the instance that keeps this document's tree, waiting for it while it
    /// is leased, as long as `bounds` allow. Only when that instance is gone does it parse the
    /// source again, into another.
    fn with_guest<R>(
        &self,
        work: Work<'_>,
        bounds: &Call,
        operation: impl FnOnce(&mut Instance, u32) -> Result<R, SyntaxError>,
    ) -> Result<R, SyntaxError> {
        let mut guest = self.lock_guest(bounds)?;
        let runtime = &self.runtime;
        runtime.guard(self.tree.grammar(), &self.source, work, || {
            let held = match *guest {
                Some(kept) => runtime
                    .lease_holding(kept.instance, bounds)?
                    .map(|lease| (lease, kept.handle)),
                None => None,
            };
            let (mut lease, handle) = match held {
                Some(held) => held,
                None => {
                    if let Some(lost) = guest.take() {
                        runtime.orphan(lost.instance, lost.handle);
                    }
                    let mut lease = runtime.lease(Placement::Keeping { prefer: None }, bounds)?;
                    let handle = self.reparse(&mut lease, bounds)?;
                    *guest = Some(GuestTree {
                        instance: lease.id,
                        handle,
                    });
                    (lease, handle)
                }
            };
            lease.guarded(bounds, |instance| operation(instance, handle))
        })
    }

    /// Parses the source again into `instance`, which must give the nodes the caller holds.
    fn reparse(&self, instance: &mut Instance, bounds: &Call) -> Result<u32, SyntaxError> {
        let request = ParseRequest {
            language: self.tree.language(),
            source: &self.source,
            ranges: &self.ranges,
            limits: &self.limits,
            fields: self.fields.as_deref(),
        };
        let output = instance.guarded(bounds, |instance| instance.parse(&request, 0, true))?;
        if same_nodes(&output.rows, self.tree.rows()) {
            return Ok(output.tree);
        }
        let dropped = instance.guarded(&call(None, None), |instance| {
            instance.drop_tree(output.tree)
        });
        if dropped.is_err() {
            tracing::debug!("could not free a reparsed syntax tree in the guest");
        }
        Err(SyntaxError::Reparsed)
    }

    /// Waits while another call uses the document's tree, as long as `bounds` allow, checking
    /// them every [`GUEST_POLL`].
    fn lock_guest(&self, bounds: &Call) -> Result<MutexGuard<'_, Option<GuestTree>>, SyntaxError> {
        loop {
            match self.guest.try_lock() {
                Ok(guest) => return Ok(guest),
                Err(TryLockError::Poisoned(poisoned)) => return Ok(poisoned.into_inner()),
                Err(TryLockError::WouldBlock) => {}
            }
            if let Some(error) = bounds.interrupted() {
                return Err(error);
            }
            thread::sleep(GUEST_POLL);
        }
    }
}

impl Drop for Document {
    fn drop(&mut self) {
        if let Some(guest) = self
            .guest
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        {
            self.runtime.orphan(guest.instance, guest.handle);
        }
    }
}

/// Parses `request` into an instance, against `previous` edited by `edit` when that instance is
/// idle, and frees `previous` there. Returns whether `previous` was used, which leaves it gone.
fn reparse(
    runtime: &SyntaxRuntime,
    request: &ParseRequest<'_>,
    bounds: &Call,
    previous: Option<GuestTree>,
    edit: &Edit,
) -> (bool, Result<(ParseOutput, GuestTree), SyntaxError>) {
    let placement = Placement::Keeping {
        prefer: previous.map(|guest| guest.instance),
    };
    let mut lease = match runtime.lease(placement, bounds) {
        Ok(lease) => lease,
        Err(error) => return (false, Err(error)),
    };
    let old = previous.filter(|guest| guest.instance == lease.id);
    let output = lease.guarded(bounds, |instance| {
        let old_tree = match old {
            Some(guest) => {
                instance.edit(guest.handle, edit)?;
                guest.handle
            }
            None => 0,
        };
        instance.parse(request, old_tree, true)
    });
    if let Some(guest) = old
        && !lease.poisoned
    {
        let dropped = lease.guarded(&call(None, None), |instance| {
            instance.drop_tree(guest.handle)
        });
        if dropped.is_err() {
            tracing::debug!("could not free an edited syntax tree in the guest");
        }
    }
    let output = output.map(|output| {
        let guest = GuestTree {
            instance: lease.id,
            handle: output.tree,
        };
        (output, guest)
    });
    (old.is_some(), output)
}

/// Whether a fresh parse gave the same nodes as an incremental one, which alone marks changes.
fn same_nodes(fresh: &[NodeRow], held: &[NodeRow]) -> bool {
    fresh.len() == held.len()
        && fresh.iter().zip(held).all(|(fresh, held)| {
            NodeRow {
                flags: fresh.flags & !NODE_HAS_CHANGES,
                ..fresh.clone()
            } == NodeRow {
                flags: held.flags & !NODE_HAS_CHANGES,
                ..held.clone()
            }
        })
}

fn wire_edit(edit: &InputEdit) -> Result<Edit, SyntaxError> {
    let invalid = || SyntaxError::Refused(Status::InvalidEdit);
    let point = |point| wire_point(point).ok_or_else(invalid);
    let byte = |byte| wire_usize(byte).ok_or_else(invalid);
    Ok(Edit {
        start_byte: byte(edit.start_byte)?,
        old_end_byte: byte(edit.old_end_byte)?,
        new_end_byte: byte(edit.new_end_byte)?,
        start: point(edit.start_position)?,
        old_end: point(edit.old_end_position)?,
        new_end: point(edit.new_end_position)?,
    })
}
