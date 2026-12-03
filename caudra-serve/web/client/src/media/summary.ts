import { z } from "zod"

import type { NodeId } from "@/lib/node"
import { mediaUrl } from "@/media/schema"
import { SESSION_FIELD } from "@/media/source"
import { instancePath } from "@/nodes/routing"

/** The kinds of stored version the node tells the changes between. */
export type SummaryKind = "drawing" | "workbook" | "graph"
/** The most changes a card lists before it counts the rest. */
export const CARD_SUMMARY_LINES = 3
const SUMMARY_ROUTE = "/summary"
/** The line a summary ends with when it left changes or sheets out, as in "… 12 more changes" or
 * "… 12 more changes, 300 more sheets". */
const MORE_LINE = /^… (\d+) more (?:changes?|sheets?)(?:, (\d+) more sheets?)?$/
export const mediaSummarySchema = z.object({ text: z.string() })

/** Where the node tells what changed from the stored version `before` to `after`, both of a file of
 * `kind` that `session` shows. */
export function summaryUrl(after: string, before: string, kind: SummaryKind, target: { node?: NodeId; instance?: string; session?: string }): string {
  const query = new URLSearchParams({ before, kind })
  if (target.session) query.set(SESSION_FIELD, target.session)
  return instancePath(`${mediaUrl(after, target.node)}${SUMMARY_ROUTE}?${query}`, target.instance)
}

/** The first `max` changes `summary` lists, without its heading, and how many it holds past them,
 * those it left out included. */
export function cardSummary(summary: string, max = CARD_SUMMARY_LINES): { lines: string[]; more: number } {
  const changes = summary.split("\n").slice(1)
  const left = changes.at(-1)?.match(MORE_LINE)
  const listed = left ? changes.slice(0, -1) : changes
  return { lines: listed.slice(0, max), more: Math.max(0, listed.length - max) + Number(left?.[1] ?? 0) + Number(left?.[2] ?? 0) }
}
