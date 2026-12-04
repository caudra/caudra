import { z } from "zod"
import { commitSchema } from "@/workbench/schema"

const natural = z.number().int().nonnegative()
const sha256 = z.string().regex(/^[a-f0-9]{64}$/)
/** A record as the `.cgraph` file writes it. Every string in it is the document's, so untrusted. */
const recordSchema = z.looseObject({ id: z.string(), kind: z.string() })

/** The reason the server gives when `[experimental] graphs` is off. */
export const GRAPHS_OFF_REASON = "graphs_disabled"

/** Which time a read answers for: a date (`YYYY-MM-DD`) or an RFC 3339 datetime with an offset. */
export type View = { valid_at?: string; known_at?: string; include_proposed?: boolean }
export type Window = { limit?: number; offset?: number }
export type Direction = "out" | "in" | "both"
/** A graph file in the worktree, or the version of it commit `revision` holds. */
export type GraphTarget = { path: string; revision?: string }
export type RowsQuery = {
  kind?: "objects" | "links"
  types?: string[]
  statuses?: string[]
  source?: string
  valid_from?: string
  valid_to?: string
  sort?: "label" | "id" | "type" | "degree" | "received"
  descending?: boolean
  view?: View
  window?: Window
}
export type SearchQuery = { text: string; types?: string[]; view?: View; window?: Window }
export type FocusQuery = { roots: string[]; hops?: 1 | 2; cap?: number; via?: string[]; direction?: Direction; view?: View }
export type RoutesQuery = { from: string; to: string; via?: string[]; direction?: Direction; max_hops?: number; view?: View; window?: Window }
export type EvidenceQuery = { ids: string[]; predicate?: string; include_retired?: boolean; view?: View; window?: Window }
export const REVIEWABLE = ["object", "link", "claim"] as const
export const VERDICTS = ["accept", "reject", "dispute", "reopen"] as const
export type Reviewable = (typeof REVIEWABLE)[number]
export type Verdict = (typeof VERDICTS)[number]
export type QueueQuery = { kinds?: Reviewable[]; targets?: string[]; window?: Window }
/** A status for the queued record `target`, written as a new review with `reason`. */
export type Decision = { target: string; verdict: Verdict; reason?: string }
/** Two versions of one graph, each the worktree's file when it names no revision. */
export type DiffQuery = { path: string; old?: string; new?: string; window?: Window }

const page = <T extends z.ZodType>(item: T) => z.strictObject({ items: z.array(item), total: natural, offset: natural, truncated: z.boolean() })
const viewSchema = z.strictObject({ valid_at: z.string().nullable(), known_at: z.string().nullable(), include_proposed: z.boolean() })
const way = z.enum(["out", "in"])

export const nodeSchema = z.strictObject({ id: z.string(), label: z.string().nullable(), types: z.array(z.string()), status: z.string().nullable() })
const outlineEntry = z.strictObject({
  id: z.string(), label: z.string().nullable(), declared: z.boolean(), count: natural,
  extends: z.array(z.string()), inverse_label: z.string().nullable(),
})
const outlineProp = z.strictObject({ id: z.string(), label: z.string().nullable(), datatype: z.string().nullable(), declared: z.boolean(), count: natural })
export const outlineSchema = z.strictObject({
  objects: natural, links: natural, types: z.array(outlineEntry), link_types: z.array(outlineEntry), props: z.array(outlineProp),
})
const factSchema = z.strictObject({
  predicate: z.string(),
  values: z.array(z.strictObject({ value: z.unknown(), object: z.string().nullable(), claims: z.array(z.string()) })),
})
const facet = z.strictObject({ value: z.string(), count: natural })
export const rowsSchema = z.strictObject({
  page: page(z.strictObject({
    record: recordSchema, status: z.string().nullable(),
    degree: z.strictObject({ out: natural, in: natural }).nullable(),
    facts: z.array(factSchema), ends: z.array(nodeSchema),
  })),
  facets: z.strictObject({ types: z.array(facet), statuses: z.array(facet), sources: z.array(facet) }),
})
export const hitsSchema = page(z.strictObject({ node: nodeSchema, score: z.number(), matched: z.enum(["label", "alias", "identifier"]).nullable() }))
export const focusSchema = z.strictObject({
  roots: z.array(nodeSchema),
  groups: page(z.strictObject({
    anchor: z.string(), depth: natural, link_type: z.string(), way, total: natural,
    links: z.array(z.strictObject({ link: z.string(), node: nodeSchema })),
  })),
})
const stepSchema = z.strictObject({ start: z.string(), link: z.string(), link_type: z.string(), way, end: z.string() })
export const routesSchema = z.strictObject({
  page: page(z.strictObject({ steps: z.array(stepSchema), nodes: z.array(nodeSchema) })),
  lengths: z.array(z.strictObject({ hops: natural, total: natural })),
  /** False when there were too many paths to count, so each total is a floor. */
  exact: z.boolean(),
})
export const recordsSchema = z.strictObject({
  page: page(z.strictObject({ record: recordSchema, status: z.string().nullable() })),
  missing: z.array(z.string()),
})
export const factsSchema = page(factSchema)
export const evidenceSchema = page(z.discriminatedUnion("from", [
  z.strictObject({ from: z.literal("link"), link: z.string(), source: recordSchema, entry: z.record(z.string(), z.unknown()) }),
  z.strictObject({
    from: z.literal("claim"), target: z.string(), claim: recordSchema, state: z.string(),
    source: recordSchema.nullable(), received_at: z.string().nullable(),
    superseded_by: z.array(z.string()).default([]), contradicted_by: z.array(z.string()).default([]),
  }),
  z.strictObject({ from: z.literal("note"), target: z.string(), note: recordSchema }),
]))
export const batchesSchema = page(z.strictObject({ id: z.string(), first: z.string(), last: z.string(), records: natural, writers: z.array(z.string()) }))
/** A selection for chat: what it names, and the text the engine renders for the model. */
export const attachmentSchema = z.strictObject({
  resource: z.strictObject({
    path: z.string(), revision: z.string(), sha256, view: viewSchema,
    objects: z.array(z.string()), links: z.array(z.string()), missing: z.array(z.string()),
  }),
  text: z.string(),
})
const named = z.strictObject({ id: z.string(), label: z.string().nullable() })
const versionSchema = z.strictObject({ label: z.string(), kind: z.string(), link_type: named.nullable(), from: named.nullable(), to: named.nullable() })
const fieldDiff = z.strictObject({ path: z.array(z.string()), op: z.enum(["value", "set_added", "set_removed"]), old: z.unknown(), new: z.unknown() })
export const changesSchema = z.strictObject({
  old: sha256, new: sha256, added: natural, removed: natural, changed: natural,
  manifest: z.array(fieldDiff),
  records: page(z.strictObject({
    id: z.string(), kind: z.string(), op: z.enum(["added", "removed", "changed"]),
    old: versionSchema.nullable(), new: versionSchema.nullable(),
    fields: z.array(fieldDiff), affects: natural.nullable(),
  })),
})
/** What a decision model answered about an entry. It only suggests: the entry stays queued. */
const suggestionSchema = z.strictObject({
  review: z.string(), answer: z.string(), verdict: z.enum(VERDICTS).nullable(), confidence: z.number(),
  model: z.string().nullable(), about: z.string().nullable(),
})
/** Each record waiting for review, oldest first, with what a reviewer reads to decide on it. */
export const queueSchema = z.strictObject({
  page: page(z.strictObject({
    target: z.string(), kind: z.enum(REVIEWABLE), record: recordSchema, predicate: named.nullable(), ends: z.array(nodeSchema),
    source: recordSchema.nullable(), quote: z.string().nullable(), proposed_at: z.string().nullable(), proposed_by: z.string().nullable(),
    reason: z.string().nullable(), namesakes: z.array(nodeSchema), suggestion: suggestionSchema.nullable(), reviews: z.array(z.string()),
  })),
  counts: z.strictObject({ objects: natural, links: natural, claims: natural }),
})
export const reviewedSchema = z.strictObject({
  sha256,
  /** The review records written, in the decisions' order. */
  written: z.array(z.string()),
  /** Targets that already had the status asked, which nothing was written for. */
  unchanged: z.array(z.string()),
  warnings: z.array(z.string()),
})
export const revisionsSchema = z.strictObject({
  /** The worktree's version, absent when the file is not there. */
  working: z.strictObject({ sha256 }).nullable(),
  /** Each commit `HEAD` reaches that wrote the file new bytes, newest first. */
  revisions: z.array(z.strictObject({ commit: commitSchema, sha256: sha256.nullable() })),
  next: natural.nullable(),
})

export type GraphNode = z.infer<typeof nodeSchema>
export type Outline = z.infer<typeof outlineSchema>
export type Rows = z.infer<typeof rowsSchema>
export type Hits = z.infer<typeof hitsSchema>
export type Focus = z.infer<typeof focusSchema>
export type Routes = z.infer<typeof routesSchema>
export type Records = z.infer<typeof recordsSchema>
export type Facts = z.infer<typeof factsSchema>
export type Evidence = z.infer<typeof evidenceSchema>
export type Batches = z.infer<typeof batchesSchema>
export type Attachment = z.infer<typeof attachmentSchema>
export type Changes = z.infer<typeof changesSchema>
export type Revisions = z.infer<typeof revisionsSchema>
export type Queue = z.infer<typeof queueSchema>
export type QueueEntry = Queue["page"]["items"][number]
export type Reviewed = z.infer<typeof reviewedSchema>
