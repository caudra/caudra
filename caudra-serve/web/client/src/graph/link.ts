import { z } from "zod"

import { within } from "@/lib/paths"
import type { Direction, GraphTarget, View } from "./schema"

/** The parts of a graph tab. */
export const GRAPH_PANES = ["table", "focus", "paths", "changes", "review"] as const
export type GraphPane = (typeof GRAPH_PANES)[number]
export const MAX_HOPS = 4
const GRAPH_EXTENSION = ".cgraph"
const MAX_LINK_IDS = 50
const MAX_LINK_TEXT = 512

const text = z.string().min(1).max(MAX_LINK_TEXT)
const ids = z.array(text).max(MAX_LINK_IDS)

/** What a graph tab shows, kept in the page's address so a reload shows it again: the tab it
 * belongs to, the pane, the selection, the focus and the nodes expanded around it, the view, the
 * revision read, and the path query. */
export const graphLinkSchema = z.object({
  tab: text,
  pane: z.enum(GRAPH_PANES).catch("table"),
  selected: ids.catch([]),
  focus: text.optional().catch(undefined),
  expanded: ids.catch([]),
  valid: text.optional().catch(undefined),
  known: text.optional().catch(undefined),
  proposed: z.literal(true).optional().catch(undefined),
  revision: text.optional().catch(undefined),
  from: text.optional().catch(undefined),
  to: text.optional().catch(undefined),
  hops: z.number().int().min(1).max(MAX_HOPS).optional().catch(undefined),
  direction: z.enum(["out", "in", "both"]).optional().catch(undefined),
  /** The older version the changes pane compares, the working tree when absent. */
  base: text.optional().catch(undefined),
})
export type GraphLink = z.infer<typeof graphLinkSchema>
export type GraphState = Omit<GraphLink, "tab">
/** A link as the address writes it, without the parts that equal an empty tab's. */
export type GraphAddress = Pick<GraphLink, "tab"> & Partial<GraphState>

export const EMPTY_GRAPH_STATE: GraphState = { pane: "table", selected: [], expanded: [] }

/** `value` as a graph tab's link, or undefined when it is not one. */
export function parseGraphLink(value: unknown): GraphLink | undefined {
  return graphLinkSchema.safeParse(value).data
}

/** The view every read of `state` passes. */
export function viewOf({ valid, known, proposed }: Pick<GraphState, "valid" | "known" | "proposed">): View {
  return { ...(valid && { valid_at: valid }), ...(known && { known_at: known }), ...(proposed && { include_proposed: true }) }
}

/** The graph at `path`, as the revision `state` reads holds it. */
export function targetOf(path: string, { revision }: Pick<GraphState, "revision">): GraphTarget {
  return revision === undefined ? { path } : { path, revision }
}

/** `state` without its empty and default parts, so the address carries only what differs. */
export function linkOf(tab: string, state: GraphState): GraphAddress {
  return Object.fromEntries(Object.entries({ tab, ...state }).filter(([key, value]) =>
    value !== undefined && !(Array.isArray(value) && value.length === 0) && !(key === "pane" && value === "table"))) as GraphAddress
}

/** The way a path query follows links, both ways unless the state says otherwise. */
export function directionOf(state: Pick<GraphState, "direction">): Direction {
  return state.direction ?? "both"
}

/** `path` as the graph routes take it: relative to worktree `root`, which a link from a tool card
 * names in full. */
export function graphPath(root: string, path: string): string {
  return path !== root && within(root, path) ? path.slice(root.replace(/\/$/, "").length + 1) : path
}

/** Whether `path` names a graph document, which its tab reads through the graph engine. */
export function isGraphFile(path: string): boolean {
  return path.endsWith(GRAPH_EXTENSION)
}
