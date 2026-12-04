import { expect, test } from "bun:test"
import { z } from "zod"
import { nodeIdSchema } from "@/lib/node"
import { WorkbenchError, workbenchClient } from "@/workbench/client"
import { graphClient, graphsOff } from "./client"
import {
  attachmentSchema, batchesSchema, changesSchema, evidenceSchema, factsSchema, focusSchema, GRAPHS_OFF_REASON, hitsSchema, outlineSchema, queueSchema, recordsSchema,
  reviewedSchema, revisionsSchema, routesSchema, rowsSchema,
} from "./schema"

/** What `graph_replies_match_the_web_fixture` in caudra-serve's workbench tests wrote. */
const golden: Record<string, unknown> = await Bun.file(new URL("./fixtures/golden.json", import.meta.url)).json()
const NODE = nodeIdSchema.parse("g".repeat(43))
const PATH = "people.cgraph"
const REVISION = "2222222222222222222222222222222222222222"
const TARGET = { path: PATH, revision: REVISION }
const OFF_STATUS = 409
const SHA256 = "4".repeat(64)

type Call = { path: string; init?: RequestInit }

/** A graph client whose every request answers `reply` with `status`, and the requests it sent. */
function recording(reply: unknown, status = 200) {
  const calls: Call[] = []
  const client = graphClient(workbenchClient("tree", {
    node: NODE, token: () => "device",
    fetch: async (path, init) => { calls.push({ path, init }); return Response.json(reply, { status }) },
  }))
  return { client, calls }
}

const body = (call: Call) => JSON.parse(String(call.init?.body)) as unknown

test.each<[string, z.ZodType]>([
  ["revisions", revisionsSchema],
  ["outline", outlineSchema],
  ["rows", rowsSchema],
  ["objectRows", rowsSchema],
  ["search", hitsSchema],
  ["focus", focusSchema],
  ["routes", routesSchema],
  ["records", recordsSchema],
  ["facts", factsSchema],
  ["evidence", evidenceSchema],
  ["batches", batchesSchema],
  ["attachment", attachmentSchema],
  ["diff", changesSchema],
  ["queue", queueSchema],
  ["review", reviewedSchema],
])("the server's %s reply parses", (name, schema) => {
  expect(schema.safeParse(golden[name]).error).toBeUndefined()
})

test("evidence keeps each kind apart and defaults an empty lineage", () => {
  const items = evidenceSchema.parse(golden.evidence).items
  expect(items.map(item => item.from)).toEqual(["link", "claim", "note"])
  const claim = items.find(item => item.from === "claim")
  expect(claim?.from === "claim" && [claim.superseded_by, claim.contradicted_by]).toEqual([[], []])
})

test("a reply the server's shape does not hold is refused", () => {
  const outline = outlineSchema.parse(golden.outline)
  expect(outlineSchema.safeParse({ ...outline, objects: -1 }).success).toBe(false)
  expect(outlineSchema.safeParse({ ...outline, extra: true }).success).toBe(false)
})

test.each<[string, (client: ReturnType<typeof graphClient>) => Promise<unknown>, string, unknown]>([
  ["outline", client => client.outline(TARGET, { known_at: "2025-03-01" }), "outline", { ...TARGET, view: { known_at: "2025-03-01" } }],
  ["rows", client => client.rows(TARGET, { kind: "links", sort: "degree" }), "rows", { ...TARGET, kind: "links", sort: "degree" }],
  ["search", client => client.search(TARGET, { text: "ada" }), "search", { ...TARGET, text: "ada" }],
  ["focus", client => client.focus(TARGET, { roots: ["o_ada"], hops: 2 }), "focus", { ...TARGET, roots: ["o_ada"], hops: 2 }],
  ["routes", client => client.routes(TARGET, { from: "o_ada", to: "o_acme" }), "routes", { ...TARGET, from: "o_ada", to: "o_acme" }],
  ["records", client => client.records(TARGET, ["o_ada"]), "records", { ...TARGET, ids: ["o_ada"], view: {} }],
  ["facts", client => client.facts(TARGET, "o_ada"), "facts", { ...TARGET, id: "o_ada", view: {} }],
  ["evidence", client => client.evidence(TARGET, { ids: ["l_ada_acme"], include_retired: true }), "evidence", { ...TARGET, ids: ["l_ada_acme"], include_retired: true }],
  ["batches", client => client.batches(TARGET, { limit: 10 }), "batches", { ...TARGET, window: { limit: 10 } }],
  ["attachment", client => client.attachment(TARGET, ["o_ada"]), "attachment", { ...TARGET, ids: ["o_ada"], view: {} }],
  ["diff", client => client.diff({ path: PATH, old: REVISION }), "diff", { path: PATH, old: REVISION }],
  ["queue", client => client.queue({ path: PATH }, { kinds: ["object"] }), "queue", { path: PATH, kinds: ["object"] }],
  ["review", client => client.review(PATH, SHA256, [{ target: "o_dee", verdict: "accept" }]), "review", { path: PATH, base: SHA256, decisions: [{ target: "o_dee", verdict: "accept" }] }],
])("%s posts its body to its route and parses the reply", async (name, call, route, sent) => {
  const { client, calls } = recording(golden[name])
  expect(await call(client)).toBeDefined()
  expect(calls[0].path).toContain(`/n/${NODE}/worktrees/tree/graph/${route}`)
  expect(calls[0].init?.method).toBe("POST")
  expect(new Headers(calls[0].init?.headers).get("Authorization")).toBe("Bearer device")
  expect(body(calls[0])).toEqual(sent)
})

test("revisions read a page of the file's history", async () => {
  const { client, calls } = recording(golden.revisions)
  const revisions = await client.revisions(PATH, { offset: 50, limit: 25 })
  expect(revisions.revisions.map(revision => revision.commit.id)).toEqual([REVISION, "1".repeat(40)])
  const url = new URL(calls[0].path, "https://hub.example")
  expect(url.pathname).toEndWith("/worktrees/tree/graph/revisions")
  expect(Object.fromEntries(url.searchParams)).toEqual({ path: PATH, offset: "50", limit: "25" })
})

test("a server with graphs off refuses with a reason the tab can act on", async () => {
  const { client } = recording(golden.off, OFF_STATUS)
  const refused = await client.outline({ path: PATH }).catch((error: unknown) => error)
  expect(refused).toBeInstanceOf(WorkbenchError)
  expect((refused as WorkbenchError).reason).toBe(GRAPHS_OFF_REASON)
  expect(graphsOff(refused)).toBe(true)
  expect(graphsOff(new WorkbenchError(OFF_STATUS, "busy"))).toBe(false)
})

test("a cancelled read passes its signal through", async () => {
  const { client, calls } = recording(golden.outline)
  const cancel = new AbortController()
  await client.outline({ path: PATH }, {}, { signal: cancel.signal })
  expect(calls[0].init?.signal).toBe(cancel.signal)
})
