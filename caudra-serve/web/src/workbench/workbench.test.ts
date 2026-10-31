import { describe, expect, test } from "bun:test"
import { z } from "zod"
import { workbenchClient, WorkbenchError } from "./client"
import {
  branchesSchema, commandSchema, diffSchema, errorSchema, eventSchema, hashSchema,
  logSchema, quickOpenSchema, statusSchema, treeSchema,
} from "./schema"

const HASH = "d".repeat(64)
const TOKEN = "test-device-token"
const REFUSAL = "The file changed since it was read; reload it before saving"

const fixtureSchema = z.strictObject({
  tree: treeSchema, hash: hashSchema, quick: quickOpenSchema, status: statusSchema,
  log: logSchema, diff: diffSchema, command: commandSchema, branches: branchesSchema,
  error: errorSchema, events: z.array(eventSchema),
})

describe("workbench wire contracts", () => {
  test("accepts the Rust golden fixture without dropping fields", async () => {
    const golden: unknown = await Bun.file(new URL("./fixtures/golden.json", import.meta.url)).json()
    expect(golden).toEqual(fixtureSchema.parse(golden))
  })

  test("rejects changes that require a client update", () => {
    expect(eventSchema.safeParse({ type: "changes", sequence: 1, paths: [], git: false }).success).toBe(false)
    expect(hashSchema.safeParse({ hash: "not-a-hash" }).success).toBe(false)
    expect(statusSchema.safeParse({ branch: "main", staged: [{ path: "a", status: "unknown" }], unstaged: [], untracked: [], truncated: false }).success).toBe(false)
  })
})

describe("workbench client", () => {
  test("encodes paths and sends the current device token", async () => {
    let token = TOKEN
    const requests: { path: string; headers: Headers }[] = []
    const client = workbenchClient("worktree id", {
      token: () => token,
      fetch: async (path, init) => {
        requests.push({ path: String(path), headers: new Headers(init?.headers) })
        return Response.json({ entries: [], truncated: false })
      },
    })
    await client.tree("src/a & b", true)
    token = "replacement"
    await client.tree()
    expect(requests[0]?.path).toBe("/api/worktrees/worktree%20id/tree?path=src%2Fa+%26+b&include_ignored=true")
    expect(requests[0]?.headers.get("authorization")).toBe(`Bearer ${TOKEN}`)
    expect(requests[1]?.headers.get("authorization")).toBe("Bearer replacement")
  })

  test("preserves stale-save status and the server message", async () => {
    let sent: unknown
    const client = workbenchClient("id", {
      token: () => TOKEN,
      fetch: async (_path, init) => {
        sent = JSON.parse(String(init?.body))
        return Response.json({ error: REFUSAL }, { status: 412 })
      },
    })
    try {
      await client.write("a.txt", "edited", HASH)
      throw new Error("The save should have failed")
    } catch (error) {
      expect(error).toBeInstanceOf(WorkbenchError)
      expect(error).toMatchObject({ status: 412, message: REFUSAL })
    }
    expect(sent).toEqual({ path: "a.txt", contents: "edited", expected_hash: HASH, include_ignored: false })
  })

  test.each([200, 206, 304])("reads file responses with status %s", async status => {
    const client = workbenchClient("id", {
      token: () => TOKEN,
      fetch: async () => new Response(status === 304 ? null : "body", { status, headers: {
        "x-caudra-content-hash": HASH, "x-caudra-binary": "false", "etag": `"${HASH}"`, "content-type": "text/plain",
      } }),
    })
    const read = await client.read("a.txt")
    expect(read.status).toBe(status)
    expect(read.hash).toBe(HASH)
    if (read.status !== 304) expect(new TextDecoder().decode(read.bytes)).toBe("body")
  })

  test("does not treat an HTTP refusal as a successful empty mutation", async () => {
    const client = workbenchClient("id", { token: () => TOKEN, fetch: async () => new Response("Signed out", { status: 401 }) })
    await expect(client.stage(["a.txt"])).rejects.toMatchObject({ status: 401 })
  })
})
