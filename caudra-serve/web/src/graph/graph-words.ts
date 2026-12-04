import type { Direction, Queue, QueueEntry, Verdict } from "@/graph/schema"
import type { GraphPane, GraphState } from "@/graph/link"

export const GRAPHS_OFF_TITLE = "Graph documents are off on this server"
export const GRAPHS_OFF_STEPS = "Set graphs = true under [experimental] in the global caudra.toml, then restart Caudra."
export const OPEN_AS_TEXT = "Open as text"
export const TRY_AGAIN = "Try again"
export const LOADING_GRAPH = "Reading the graph…"

export const SEARCH_LABEL = "Search the graph"
export const SEARCH_PLACEHOLDER = "Search labels, aliases and identifiers"
export const SEARCH_HINT = "Enter selects. Shift+Enter adds to the selection."
export const NO_HITS = "Nothing matches at this view."

export const PANE_NAMES: Record<GraphPane, string> = { table: "Table", focus: "Focus", paths: "Paths", changes: "Changes", review: "Review" }
export const GRAPH_PANES_LABEL = "Graph views"

export const OUTLINE_LABEL = "Schema"
export const TYPES = "Types"
export const LINK_TYPES = "Link types"
export const ALL_OBJECTS = "All objects"
export const ALL_LINKS = "All links"

export const OBJECTS = "Objects"
export const LINKS = "Links"
export const ROWS_LABEL = "Records"
export const RECORD_KIND = "Show"
export const COLUMN_LABEL = "Label"
export const COLUMN_TYPE = "Type"
export const COLUMN_STATUS = "Status"
export const COLUMN_DEGREE = "Links out / in"
export const COLUMN_ENDS = "From and to"
export const COLUMN_FACTS = "Facts"
export const SORT_BY = "Sort by"
export const DESCENDING = "Descending"
export const FILTER_TYPE = "Type"
export const FILTER_STATUS = "Status"
export const FILTER_SOURCE = "Source"
export const VALID_FROM = "Valid from"
export const VALID_TO = "Valid to"
export const CLEAR_FILTERS = "Clear filters"
export const ANY = "Any"
export const LOADING_ROW = "Loading…"
export const NO_ROWS = "No records match at this view."
export const SORTS = { label: "Label", id: "Id", type: "Type", degree: "Links", received: "Received" } as const

export const PICK_FOCUS = "Select an object to see the links around it."
export const FOCUS_LABEL = "Links around the focus"
export const FOCUS_CANVAS = "Picture of the focus"
export const EXPAND = "Expand"
export const COLLAPSE = "Collapse"
export const SHOW_MORE = "Show more"
export const RELAYOUT = "Lay out again"
export const FIT = "Fit to view"
export const NO_LINKS = "No links at this view."
export const MORE_THAN_SHOWN = "The rest are in the table."
export const LOADING_CANVAS = "Drawing…"

export const EVIDENCE = "Evidence"
export const PICK_EVIDENCE = "Select a record to see its evidence."
export const FACTS = "Facts at this view"
export const CLAIMS = "Claims"
export const LINK_EVIDENCE = "Quotes on the link"
export const NOTES = "Notes"
export const NO_EVIDENCE = "No evidence at this view."
export const VALID = "Valid"
export const RECEIVED = "Received"
export const RECORDED = "Recorded"
export const BATCH = "Batch"
export const SOURCE = "Source"
export const PUBLISHED = "Published"
export const CONFIDENCE = "Confidence"
export const SUPERSEDES = "Supersedes"
export const SUPERSEDED_BY = "Superseded by"
export const CONTRADICTS = "Contradicts"
export const CONTRADICTED_BY = "Contradicted by"
export const NOT_AT_VIEW = "Not in the graph at this view."
export const OPENS_SOURCE = "Opens the source in a new tab"
export const MORE_EVIDENCE = "More evidence"

export const TIME_LABEL = "View"
export const VALID_AT = "Valid at"
export const ANY_TIME = "Any time"
export const KNOWN_AS_OF = "Known as of"
export const KNOWN_HINT = "A date, or a date and time with an offset"
export const NOW = "Now"
export const JUMP_TO_BATCH = "Jump to batch"
export const INCLUDE_PROPOSED = "Include proposed"
export const VIEW_NOW = "now"
export const WITH_PROPOSED = "with proposals"
export const BAD_TIME = "That time cannot be read. Enter a date like 2025-03-01, or a date and time with an offset."

export const REVISION = "Revision"
export const WORKING_TREE = "Working tree"

export const PATH_FROM = "From"
export const PATH_TO = "To"
export const PICK_OBJECT = "Search for an object"
export const USE_SELECTION = "Use the selection"
export const MAX_HOPS_LABEL = "Most hops"
export const DIRECTION = "Direction"
export const DIRECTIONS: Record<Direction, string> = { both: "Either way", out: "Along links", in: "Against links" }
export const PICK_ENDS = "Pick where paths start and end."
export const PATHS_LABEL = "Paths found"
export const PATHS_FLOOR = "There were too many paths to count, so each count is a lower bound."
export const AGAINST_LINK = "against the link"

export const COMPARE = "Compare"
export const OLDER = "Older"
export const NEWER = "Newer"
export const NO_CHANGES = "The two versions hold the same records."
export const CHANGES_LABEL = "Changed records"
export const LOAD_MORE = "Load more"
export const NEEDS_REPOSITORY = "Revisions come from git, and this file has none yet."
export const OPS = { added: "Added", removed: "Removed", changed: "Changed" } as const

export const REVIEW_LABEL = "Waiting for review"
export const NO_PROPOSALS = "Nothing waits for review."
export const REVIEW_WORKING_TREE = "Reviews change the working tree's file. Pick the working tree to review."
export const PROPOSED_BY = "Proposed by"
export const WHY = "Why"
export const QUOTED_FROM = "Quoted from"
export const NAMESAKES = "Same name as"
export const SUGGESTED = "Suggested"
export const VERDICT_NAMES: Record<Verdict, string> = { accept: "Accept", reject: "Reject", dispute: "Dispute", reopen: "Reopen" }

export const ADD_TO_CHAT = "Add to chat"
export const CLEAR_SELECTION = "Clear selection"
export const SELECTION_LABEL = "Selection"
export const SEND_TITLE = "Add the selection to chat"
export const SEND_DESCRIPTION = "The model reads this text. The graph engine wrote it, and it marks the file's lines as data."
export const PREPARING = "Preparing the selection…"
export const NO_SESSION = "Open a chat first. The selection goes into its message box."

/** `count` with the noun that fits it. */
export function counted(count: number, one: string, many: string): string {
  return `${count.toLocaleString()} ${count === 1 ? one : many}`
}

/** How many records of each kind wait for review. */
export function waitingText({ objects, links, claims }: Queue["counts"]): string {
  return `${counted(objects, "object", "objects")}, ${counted(links, "link", "links")} and ${counted(claims, "claim", "claims")} waiting`
}

/** What a decision model answered, how sure it was, and the review it points to. It decides
 * nothing. */
export function suggestionText({ answer, confidence, verdict, about, model }: NonNullable<QueueEntry["suggestion"]>): string {
  const pointed = verdict ? `, so ${VERDICT_NAMES[verdict].toLowerCase()}` : ""
  const compared = about ? ` (${about})` : ""
  const by = model ? ` by ${model}` : ""
  return `${answer}${compared}${pointed}, ${Math.round(confidence * 100)}% sure${by}`
}

/** The view in a few words: its valid time, known time and whether proposals count, else "now". */
export function viewSummary({ valid, known, proposed }: Pick<GraphState, "valid" | "known" | "proposed">): string {
  const parts = [valid && `${VALID_AT.toLowerCase()} ${valid}`, known && `${KNOWN_AS_OF.toLowerCase()} ${known}`, proposed && WITH_PROPOSED].filter(Boolean)
  return `${TIME_LABEL}: ${parts.length ? parts.join(", ") : VIEW_NOW}`
}

/** The heading of a group of paths: their length and how many there are. */
export function lengthHeading(hops: number, total: number, exact: boolean): string {
  return `${counted(hops, "hop", "hops")}, ${exact ? "" : "at least "}${counted(total, "path", "paths")}`
}

export function noPaths(hops: number): string {
  return `No path within ${counted(hops, "hop", "hops")} at this view.`
}

export function notAtView(ids: readonly string[]): string {
  return `Not in the graph at this view, so left out: ${ids.join(", ")}`
}

export function moreLinks(count: number): string {
  return `+${count.toLocaleString()} more`
}
