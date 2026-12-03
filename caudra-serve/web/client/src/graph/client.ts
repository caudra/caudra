import type { z } from "zod"
import { WorkbenchError, type workbenchClient } from "@/workbench/client"
import {
  attachmentSchema, batchesSchema, changesSchema, evidenceSchema, factsSchema, focusSchema, GRAPHS_OFF_REASON, hitsSchema, outlineSchema, queueSchema, recordsSchema,
  reviewedSchema, revisionsSchema, routesSchema, rowsSchema,
  type Decision, type DiffQuery, type EvidenceQuery, type FocusQuery, type GraphTarget, type QueueQuery, type RoutesQuery, type RowsQuery, type SearchQuery, type View,
  type Window,
} from "./schema"

type Reads = { signal?: AbortSignal }

/** Whether `error` is the server saying graph documents are off. */
export const graphsOff = (error: unknown) => error instanceof WorkbenchError && error.reason === GRAPHS_OFF_REASON

/** The graph tab's reads of one worktree, through the workbench's node, instance and device. */
export function graphClient(client: ReturnType<typeof workbenchClient>) {
  const read = async <T>(schema: z.ZodType<T>, route: string, body: object, { signal }: Reads = {}) => {
    const response = await client.send(client.url(`graph/${route}`), {
      method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(body), signal,
    })
    return schema.parse(await response.json())
  }
  return {
    /** The worktree's version of the graph at `path`, then a page of the commits that wrote it. */
    async revisions(path: string, page: Window = {}, { signal }: Reads = {}) {
      return revisionsSchema.parse(await (await client.send(client.url("graph/revisions", { path, ...page }), { signal })).json())
    },
    outline: (target: GraphTarget, view: View = {}, options?: Reads) => read(outlineSchema, "outline", { ...target, view }, options),
    rows: (target: GraphTarget, query: RowsQuery = {}, options?: Reads) => read(rowsSchema, "rows", { ...target, ...query }, options),
    search: (target: GraphTarget, query: SearchQuery, options?: Reads) => read(hitsSchema, "search", { ...target, ...query }, options),
    focus: (target: GraphTarget, query: FocusQuery, options?: Reads) => read(focusSchema, "focus", { ...target, ...query }, options),
    /** Every path from `from` to `to` within `max_hops`, grouped by length, each step's link and way kept. */
    routes: (target: GraphTarget, query: RoutesQuery, options?: Reads) => read(routesSchema, "routes", { ...target, ...query }, options),
    records: (target: GraphTarget, ids: string[], view: View = {}, options?: Reads) => read(recordsSchema, "records", { ...target, ids, view }, options),
    facts: (target: GraphTarget, id: string, view: View = {}, options?: Reads) => read(factsSchema, "facts", { ...target, id, view }, options),
    evidence: (target: GraphTarget, query: EvidenceQuery, options?: Reads) => read(evidenceSchema, "evidence", { ...target, ...query }, options),
    batches: (target: GraphTarget, window: Window = {}, options?: Reads) => read(batchesSchema, "batches", { ...target, window }, options),
    /** The selection `ids` as a resource for chat, with the text the engine renders for the model. */
    attachment: (target: GraphTarget, ids: string[], view: View = {}, options?: Reads) => read(attachmentSchema, "attachment", { ...target, ids, view }, options),
    diff: (query: DiffQuery, options?: Reads) => read(changesSchema, "diff", query, options),
    queue: (target: GraphTarget, query: QueueQuery = {}, options?: Reads) => read(queueSchema, "queue", { ...target, ...query }, options),
    /** Records each decision as a review of the worktree's graph at `path`, which must still be
     * version `base`. */
    review: (path: string, base: string, decisions: Decision[], options?: Reads) => read(reviewedSchema, "review", { path, base, decisions }, options),
  }
}

export type GraphClient = ReturnType<typeof graphClient>
