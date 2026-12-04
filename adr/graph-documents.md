# Graph documents

Status: accepted, December 2026. This record replaces the spike-phase `SPEC-v1.md`,
`GATE-B.md` and `GATE-C.md`. The spike code, reports, reviews and raw results stay reachable at
the tag `graph-spikes-2026-12` under `spikes/graph/`. Section numbers below are stable, and code
cites them as `adr/graph-documents.md` §N.

Crates: `caudra-graph` (format, validator, temporal views, presets, diff, merge),
`caudra-graph-index` (the Grafeo index), `caudra-agent/src/engine/session.rs` (persistent engine
children) and `caudra-agent/src/code/graph/` (`caudra __graph-engine`, its registry, patches, the
`graph` tool and code module).

## 1. Decision

Caudra has graph documents as explicit artifacts. The user or the agent creates a `.cgraph` file,
opens it, browses and annotates it, diffs it across revisions and attaches parts of it to a chat.

Graphs are not an automatic research aid. A controlled trial (§10) found no gain in answer quality
from a live graph during single-session research, and a cost increase of 16 to 24%. Caudra
therefore adds no default prompt or skill nudge toward graphs, does not accept proposals
automatically, and does not use graphs as project memory. A multi-session study (§11) decides
whether that changes.

The core model is a labelled property graph. RDF is at most a later export (§9).

## 2. Storage and index

- The `.cgraph` file is the only storage of record. Graphs live in the project as `*.cgraph`
  files, or privately in `projects/<id>/graphs/` under Caudra's state directory.
- Grafeo 0.6.3, pinned `=0.6.3` with `default-features = false` and the features `gql`,
  `vector-index`, `text-index`, `hybrid-search`, `algos` and `spill`, is a rebuildable in-memory
  index. It is never written to disk. `parallel` stays off because it starts a 32-thread pool.
  `cypher` and the RDF features stay off.
- The index holds objects and links with all their fields. Claims, sources, notes and reviews stay
  in `caudra-graph`'s own structures, keyed by id, and `Timeline` answers for them.
- `GraphIndex` is the only interface to Grafeo. If Grafeo has to go, the fallback is an own
  adjacency index plus full-text search, which loses GQL and vector search.
- Grafeo 0.7 breaks the API, hence the exact pin. Its crates.io archives lack LICENSE and NOTICE,
  so `scripts/attribution-policy.json` supplies them from upstream commit `aa42b90d`.

## 3. File syntax

- UTF-8, LF line ends, a final LF, one JSON object per line. The manifest comes first and starts
  with `cgraph` (format version `0`).
- Records start with `kind`, then `id`. Every other key, at every depth, is in UTF-8 byte order.
- Import is lenient about layout and output is canonical. Import accepts a BOM, CRLF, blank lines
  and a missing final LF, and the writer removes them.
- The reader rejects duplicate keys, duplicate ids anywhere in the file, lone surrogates and `\u`
  escapes without exactly four hex digits. Strings use minimal JSON escapes and no Unicode
  normalisation.
- Record order is by kind (`conflict`, `type`, `link_type`, `prop`, `source`, `object`, `link`,
  `claim`, `review`, `note`, then unknown kinds by name), then by `id` in byte order.
- These top-level fields are sets, sorted and deduplicated when they hold an array: `aliases`,
  `claims`, `identifiers`, `same_as`, `types`, `targets`, `supersedes`, `contradicts`, `extends`,
  `equivalent`, `blocking`, `from` and `to` on `link_type`, and `props` on `type` and `link_type`.
  Every other array keeps its order, including multi-valued properties and `evidence`.
- At the top level, `null` and an empty set are written as absent. An empty ordered list `[]`
  stays.
- Integers (i64) stay distinct from finite floats (f64). Floats use the shortest round-trip form,
  `-0` becomes `0`, and NaN, infinity and non-zero underflow are rejected.
- Typed values are atomic objects, validated for real (calendar dates, offsets, BCP 47 tags):
  `{"@type":"date|datetime|decimal|duration","@value":"..."}` and
  `{"@language":"de","@value":"..."}`.
- Vectors and embeddings never go in the file. Indexes and embeddings are caches outside git,
  keyed by content hash, engine version and embedding model.
- Files are capped at 20 MB and 200,000 records on read and on write, with a warning above 10 MB.
  There is no sharding. A file is about 250 bytes per record, so research graphs stay under roughly
  15,000 objects.

## 4. Identity

- Ids are opaque, immutable and never reused. Generated ids are a kind prefix plus a 26-character
  lowercase ULID. An id derived from a natural key leaves out volatile parts (a crate id has no
  version) and stays readable, such as `o_cargo.serde`.
- Objects have `identifiers` (external ids such as `pkg:cargo/serde`, an ELI, a CELEX number or a
  DOI), `same_as` (object ids) and `merged_into` (one object id). `merged_into` makes the object a
  tombstone. References to it stay valid, and readers follow the chain.
- Ids starting with `!` belong to `conflict` records. A normal load refuses a file that holds one.

## 5. Meta-model

### Records

| kind | id | fields |
|---|---|---|
| manifest (line 1) | graph id | `cgraph`, `title`, `namespaces` (name to base IRI), `presets` (`[{id, version}]` pins), `blocking` (diagnostic codes promoted to errors) |
| `type` | `t:<ns>/<Name>` | `label`, `extends`, `props`, `equivalent`, `description` |
| `link_type` | `lt:<ns>/<name>` | `label`, `inverse_label`, `from`, `to` (type ids, empty means any), `props`, `acyclic`, `equivalent` |
| `prop` | `p:<ns>/<name>` | `label`, `datatype`, `many`, `equivalent` |
| `source` | `s_...` | `url`, `title`, `published_at`, `retrieved_at`, `content_sha256` |
| `object` | `o_...` | `types`, `label`, `aliases`, `props`, `status`, `identifiers`, `same_as`, `merged_into` |
| `link` | `l_...` | `type`, `from`, `to`, `props`, `claims`, `evidence`, `status`, `valid_from`, `valid_to` |
| `claim` | `c_...` | `subject`, `predicate` (link type or prop id), `object` or `value`, `source`, `quote`, `selector`, `confidence`, `valid_from`, `valid_to`, `supersedes`, `contradicts`, `status` |
| `review` | `r_...` | `target`, `status`, `reason` |
| `note` | `n_...` | `targets`, `body`, `author` |

Datatypes are `string`, `text`, `number`, `integer`, `boolean`, `date`, `datetime`, `decimal`,
`duration`, `url` and `json`. A `many: true` prop takes an array, a single-valued one never does.
Relations between objects are links, never values.

Statuses are `proposed`, `accepted`, `disputed`, `superseded` and `rejected`. Confidence is
optional, and so is each of its fields: `level` (`unverified`, `plausible`, `supported`), `basis`
and `assessor`. These are labels, not probabilities.

### Receipts and history

- Every record the host writes carries `recorded_at` (host clock), `recorded_by` (`session:<id>`,
  `agent:<name>`, `user` or `import:<tool>`) and optionally `batch`. There is no integer sequence.
- Receipts order by `(recorded_at, id)`, and an `as_of` view takes an instant. A batch is atomic
  and becomes known at its latest member's `recorded_at`. Merges never restamp a record.
- `claim`, `review` and `note` records are immutable. A lifecycle change is a `review` record. A
  target's status is that of its latest review, else its own initial `status`. Reviews can reverse
  earlier reviews.
- Objects, links and schema records change in place, and git history is their audit trail.

### Evidence and time

- A link may carry inline `evidence`, an ordered list of
  `{source, selector: {exact, prefix?, suffix?, anchor?}, note?}`. The selector is a W3C
  TextQuoteSelector plus a free-form anchor.
- Claims are for assertions that carry a value, a validity period or a dispute.
- Valid time is optional and half-open (`valid_from` included, `valid_to` excluded). A date means
  midnight UTC, and datetimes need an offset and are normalised to UTC. On a claim-backed link the
  claims decide the link's validity, and a written value that disagrees is a warning.
- A claim may supersede claims with other predicates. A `proposed` claim answers a view only when
  the view includes proposals.
- Object `props` hold the current accepted value, and property claims carry its time and source. A
  claim that disagrees with the prop for the current time is a warning.
- A view is `{valid_at?, known_at?, include_proposed}`. Every read applies it before counting or
  paging. Claims, notes and sources recorded after `known_at` are hidden, never dimmed.

### Validation

Validation is open-world. Unknown types, link types and props warn, and so does a link whose
endpoints miss the link type's domain or range, so the agent can record a relation before the
schema catches up. Broken references, dangling endpoints, cycles in `acyclic` link types or in
`extends`, invalid typed values and shape errors fail. Each diagnostic has a stable code
(`caudra-graph/src/validate/code.rs`), and the manifest's `blocking` list can promote warnings to
errors.

### Presets

- A preset is a schema-only `.cgraph` file with a `version` in its manifest. Creating a graph from
  a preset copies its records into the file and pins `{id, version}`, so every file reads without
  the preset catalogue.
- Upgrades must be additive. A preset record the file changed is an error, a missing one a warning.
  An unavailable pin is a warning, and older builds read newer files through the copied schema.
- A preset owns its namespace. User extensions go in `local/` or another undeclared namespace.
- Shipped presets: Blank, Web research (`research` 0.2.0, mapped to schema.org, Dublin Core,
  PROV-O, SKOS and FOAF through `equivalent`) and Software dependencies (`software` 0.1.0).

## 6. Diff and merge

- The semantic diff matches records by id, never by similarity. Each side's labels and link
  endpoints come from that side's own document.
- Merge works by record id, then field by field. It is symmetric: merging A into B and B into A
  gives the same bytes once the sides swap in the conflict records.
- Sets take the union of additions minus removals. Ordered arrays and scalars that change
  differently on the two sides conflict.
- These always conflict: delete against edit, add/add of one id with different content, a
  reference to a deleted record, and different manifest ids.
- A conflict becomes a `conflict` record with a `!` id holding base, ours and theirs. While it is
  unresolved, the live record keeps the base value, and a delete against an edit keeps the edit.
- The merged document is validated against the merged schema.

## 7. Engine

- Each open graph has one persistent `caudra __graph-engine` child on the engine session mode. A
  typed round trip costs about 50 µs, so there is no in-process fast path.
- The session mode keeps the engine frame format with a streaming reader, request ids and one
  request in flight per child, each with its own deadline. A supervisor thread owns the child. At
  the deadline the caller gets the timeout at once, and the supervisor kills and reaps the child
  while the slot stays held.
- Parent death ends the child: stdin EOF everywhere, `PR_SET_PDEATHSIG` on Linux, a `getppid`
  poll on macOS, a kill-on-close job on Windows.
- A lifetime CPU budget rotates the child between requests. Panic, out-of-memory, kill, a
  malformed reply or an unacknowledged patch retires the child, and the next call reloads from the
  file. A request is never sent twice.
- Queries have two deadline layers, Grafeo's cooperative timeout and then a kill. Grafeo's timeout
  covers only its executor, and it has no cancellation API, so the kill is needed.
- The memory cap is `RLIMIT_DATA` on Linux and a mimalloc arena on macOS, sized from the file:
  192 MiB plus 32 times the file size, capped at 1 GiB. That is about 1.5 times the data segment
  measured on Linux during a patch, which holds the old and new documents at once (§10). A 20 MB
  graph gets about 800 MiB.
- The registry keeps one engine per canonical path and reloads it when the file changes. Engines
  share a 2 GiB budget with at most 8 resident. Engines idle over 10 minutes go first, then the
  least recently used idle ones, and an engine with a call in flight is never evicted. A reaper
  task ends engines as they pass the idle time, without waiting for the next call.
- A document keeps the timeline indexes its views read, built on the first read. A patch or a
  reload brings a new document and so new indexes.
- BM25 search builds eagerly, in a second Grafeo database so search text never appears in GQL.
  Vector search builds lazily in a one-shot child, and answers "index building" until ready.

## 8. Query and write surface

- GQL is the only raw query language. Grafeo accepted every Cypher idiom the models wrote, at the
  same token cost. Queries are read-only (`Role::ReadOnly`, `statement_writes`, no transactions),
  with 2 s, 200 rows and 256 KiB per answer, and return
  `{columns, rows, row_count, truncated, elapsed_ms}`.
- The typed layer is small and batched: `schema`, `get`, `find` (an ambiguous label is refused with
  candidates), `neighbors` (depth up to 2, self-loops included), `paths` (up to 4 hops),
  `evidence`, `claims` and `facts`. Every page returns `total` and `truncated`. Traversals keep
  parallel links apart and report each step's real direction.
- Writes go through Caudra only. `patch({base, ops})` checks the base hash, validates, writes the
  file atomically and then updates the engine. On Unix the file stays locked from a last
  comparison with the checked bytes through the rename, so of two patches from one base, in one
  process or two, the second is refused as stale. `propose` adds `proposed` records plus
  review-queue entries, after checking the snapshot hash, the selector, resolved endpoints,
  link-type domain and range, and valid time.
- `resolve({label, type?, context?})` returns ranked object ids with evidence and may abstain.
  Similarity never counts as identity.
- Decision models make three closed judgements: screening same-label pairs, checking that a quote
  supports a claim (including the reversed claim as a review signal), and mapping a phrase to a
  link type, with "none" allowed. The main model or the user extracts claims, decides aliases,
  renames, scope and direction, and approves every merge between different labels.
- The review queue is durable, deduplicated and reversible, stored as `review` records. A timeout
  from a decision endpoint means pending, never rejected. Automatic acceptance stays off.
- Write record shapes are part of the typed input schema the `code` tool renders, and every write
  error says how to fix the call. In the trial, a model that never saw the patch shape failed every
  write.
- Every list an answer declares is present, empty when there is nothing, so a snippet never reads
  `undefined` where its type says an array. A rejected snippet gets a hint for an untyped `[]`
  (`never[]`) and for `mcp.graph.x` written for `graph.x`, and the call-limit error tells the
  snippet to batch.
- Embeddings come from Caudra's `[embeddings.<name>]` endpoints when configured. Without them,
  label search is lexical.

## 9. User interface and chat

- Opening a graph shows search, a schema outline and a virtualised faceted table first. Selecting a
  node opens a focus graph of its neighbours, grouped by link type, with a text list beside a lazy
  Cytoscape.js canvas and an evidence panel. No screen draws the whole graph.
- A second hop comes only from expanding one node or from a path query. Positions stay pinned on
  expansion, with an explicit re-layout action.
- Paths show as a list grouped by length. The revision diff is a change list with field diffs and
  an overlay on shared positions.
- The evidence panel shows validity, receipt and source side by side, with valid-time and
  known-time controls and "jump to batch".
- A selection goes to chat as a typed, bounded resource: path, revision hash, the full view, object
  and link ids. The engine renders it, so the TUI and the web send the same thing, and every string
  from the document is untrusted data.
- Every view reads through the engine. The browser never parses the whole file.
- RDF is out. If it comes, export comes first, and import accepts only unmodified Caudra exports
  with a structured refusal for everything else. A byte-identical round trip works only by
  embedding JSON literals, and the plain triples lose language-tag case, repeated values and order.

## 10. Evidence from the trials

| Question | Result |
|---|---|
| Grafeo fit | Set A adds 7.94 MB stripped, RDF features 2.95 MB. Load of 100k objects and 300k links in 0.73 s and 74 MB |
| Query surface | GQL, Cypher and typed APIs all solved about 43 of 43 tasks. The typed APIs cost 1.4 to 2 times the tokens |
| Construction | Decision models alone reached 91% alias-merge precision. Auto-merging only identical labels the model does not flag as different was 456 of 456 correct. Label-only embeddings were the best single alias signal |
| Research uplift | Correct cited multi-hop answers, web only against web plus graph: Opus 19 to 18 of 24, Astra 22 to 23 of 24, cost up 16 to 24%. Inconclusive because answers were already near the ceiling and one model never saw the write shape |
| Web UX | A scripted walkthrough reached each answer in 2 to 5 clicks. Cytoscape drew focus views 2 to 8 times faster than Sigma on a CPU renderer. Human time to answer is unmeasured |
| RDF | All 7 inputs round-tripped byte-identically, but only through embedded JSON literals |

Engine memory and load time on Linux x86-64, measured by `measure_the_engine_on_large_graphs` in
`tests/graph_engine.rs`. The graphs grow the EU AI Act fixture with provisions, each an object, a
`part_of` link with evidence, and a dated claim. The build is `release-fast` with debug assertions.
Load is spawn until the engine answers. Patch is one upsert, written and handed to the engine. Peak
data is the data segment that `RLIMIT_DATA` caps, read as `VmPeak - VmSize + VmData`. Peak RSS is
`VmHWM`.

| File | Objects, links, claims | Load | Peak RSS, data after load | Patch | Peak RSS, data with patch | Cap |
|---|---|---|---|---|---|---|
| 1.0 MB | 1,117, 1,136, 921 | 84 ms | 57, 118 MiB | 343 ms | 66, 126 MiB | 222 MiB |
| 5.0 MB | 5,288, 5,307, 5,092 | 350 ms | 109, 183 MiB | 1.3 s | 150, 230 MiB | 344 MiB |
| 10.0 MB | 10,497, 10,516, 10,301 | 780 ms | 172, 242 MiB | 2.3 s | 255, 302 MiB | 497 MiB |
| 20.0 MB | 20,817, 20,836, 20,621 | 1.6 s | 286, 353 MiB | 5.5 s | 454, 530 MiB | 802 MiB |

- Peak data with a patch fits about 105 MiB plus 22 bytes per byte of file. The cap is 192 MiB plus
  32 bytes per byte, 1.5 to 1.8 times each measured peak.
- Two engines at the 20 MB size cap take 1.6 GiB of the 2 GiB budget.
- A debug build peaked at the same data segment and passed under the same caps, but took 4 to
  9 s to load 20 MB and 21 to 24 s to patch it.
- macOS is unmeasured. Its cap is a mimalloc arena rather than `RLIMIT_DATA`.

## 11. Open work

Before v1 ships:

- Embeddings in `resolve`. It ranks by label text and context words only, and names an id only
  when one key equals the label, so embeddings would change the ranking and never the abstention.
- Paging and batch decisions in the web review pane. It shows the first 100 entries and records
  one decision per click.
- Re-test GQL plus the typed layer against GQL alone on held-out schemas, with a weaker model and
  repeated runs.
- Measure the engine's memory and load time on macOS.
- Keyboard and screen-reader completion of the web tasks, and a phone-width layout.

After v1 ships:

- Human time to answer, with uncoached users: from opening a file to a correct path, its citation,
  and the changed dependency in an unfamiliar revision, each within a minute.
- Multi-session research value: a graph handed to a second session against a plain-text handoff,
  on questions that need about 20 or more fetches and where the no-graph condition scores 50 to
  70%. The topic is company research on the preset in §12.
- Renderer performance on real GPUs before any whole-graph overview.
- Decision models against the main model for construction cost and latency once embeddings are
  configured.

## 12. Company research preset (draft, after v1)

The multi-session study needs a topic where answers take many fetches, facts change over time and
entities have several names, so a second session starts with real work left. Company research has
all three: supplier and customer chains, ownership trees, and companies known by ticker, legal name
and filer id.

`company-0.1.0` pins and extends `research`, so `Organisation`, `Document`, `Place`, `part_of`,
sources and claims come from there.

| Type | Extends | Notes |
|---|---|---|
| `Company` | `Organisation` | A legal entity. Groups are modelled through `subsidiary_of` |
| `Product` | `Entity` | A product or product line |
| `Facility` | `Place` | A plant, fab, warehouse or data centre, with an operator |
| `Filing` | `Document` | A regulatory filing such as a 10-K, 20-F, annual report or Schedule 13D/G |
| `Segment` | `Entity` | A reporting segment, linked to its company with `part_of` |

| Link type | From and to | Props |
|---|---|---|
| `supplies` | `Company` or `Facility` to `Company` | `revenue_share` |
| `customer_of` | `Company` to `Company` | `revenue_share` |
| `subsidiary_of` | `Company` to `Company`, acyclic | |
| `owns_stake_in` | `Company` or `Person` to `Company` | `stake` |
| `competes_with` | `Company` to `Company` | |

- `revenue_share` and `stake` are `decimal` fractions in [0, 1]. Writers convert percentages.
  Both change over time, so each value is a claim whose valid time is the fiscal or holding period,
  with its filing as evidence. On `customer_of`, `revenue_share` is the customer's share of the
  supplier's revenue, as 10-K customer-concentration notes report it.
- Identifiers: `lei:` (ISO 17442 checksum) and `cik:` (no leading zeros) identify a legal entity
  and are strong keys for `resolve`. `isin:` (Luhn checksum) identifies a security and never merges
  two companies alone. `ticker:<MIC>:<symbol>` is weak, because tickers change and get reused.
- Open: `competes_with` is symmetric, which the meta-model cannot say yet (add `symmetric` to
  `link_type`, or store one link per pair in id order). `supplies` and `customer_of` describe one
  relation from two sides, so either declare them inverses or keep only `supplies`. Stakes may need
  voting and economic kinds, and `competes_with` may need a segment scope.
- Gold answers for the study come from GLEIF Level 2 records, SEC EDGAR XBRL and Exhibit 21, and
  Schedule 13D/G filings.
