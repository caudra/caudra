import { expect, test } from "bun:test"
import { workbenchClient } from "@/workbench/client"
import { nodeIdSchema } from "@/lib/node"
import { fileInfo, intelClient } from "./client"

const STATUS = { enabled: false, state: "disabled" } as const
const NODE = nodeIdSchema.parse("r".repeat(43))
test("intel uses the workbench's node, instance, bearer headers and cancellation", async () => {
  const calls: { path: string; init?: RequestInit }[] = []
  const client = intelClient(workbenchClient("tree /", { node: NODE, instance: "process", token: () => "device", fetch: async (path, init) => { calls.push({ path, init }); return Response.json(STATUS) } }))
  expect(await client.status()).toEqual(STATUS)
  expect(calls[0].path).toContain(`/n/${NODE}/worktrees/tree%20%2F/intel/status`)
  expect(calls[0].path).toContain("instance=process")
  expect(new Headers(calls[0].init?.headers).get("Authorization")).toBe("Bearer device")
  const cancel = new AbortController()
  await expect(client.query("hover", { path: "a.ts", line: 0, character: 2, connection: "private" }, cancel.signal)).rejects.toThrow()
  expect(calls[1].init?.signal).toBe(cancel.signal)
  expect(calls[1].path).toContain("connection=private")
})

test("file support uses confined workbench routing and validates the answer", async () => {
  const calls: { path: string; init?: RequestInit }[] = []
  const info = { supported: false, indexed: false }
  const client = workbenchClient("tree", { node: NODE, token: () => "device", fetch: async (path, init) => { calls.push({ path, init }); return Response.json(info) } })
  const cancel = new AbortController()
  expect(await fileInfo(client, "notes & plans.txt", cancel.signal)).toEqual(info)
  expect(calls[0].path).toContain("intel/file?path=notes+%26+plans.txt")
  expect(calls[0].init?.signal).toBe(cancel.signal)
  expect(new Headers(calls[0].init?.headers).get("Authorization")).toBe("Bearer device")
})
