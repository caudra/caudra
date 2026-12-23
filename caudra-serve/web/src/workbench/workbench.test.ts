import { describe, expect, spyOn, test } from "bun:test"
import { z } from "zod"
import { sourceUrl } from "@/media/source"
import { workbenchBinarySource } from "./binary-source"
import { MERGE_CONFLICTS, workbenchClient, WorkbenchError, COPY_UNSUPPORTED, REPLACE_UNSUPPORTED } from "@/workbench/client"
import {
  caudraMountsSchema, commandSchema, commitDetailSchema, compareSchema, conflictSchema, diffSchema, rangeSchema, errorSchema, eventSchema, graphSchema, hashSchema,
  mergeabilitySchema, originsSchema, quickOpenSchema, refsSchema, replaceApplySchema, replacePreviewSchema, stashesSchema, statusSchema, treeSchema,
  undoCommitSchema, type GraphQuery,
} from "@/workbench/schema"

const HASH = "d".repeat(64)
const TOKEN = "test-device-token"
const ETAG = "\"1-etag\""
const REFUSAL = "The file changed since it was read; reload it before saving"
const VERSION = "0123456789abcdef0123456789abcdef"
const PDF_TYPE = "application/pdf"
const STREAMED = "big report.pdf"
const STREAMED_BYTES = 9 * 1024 * 1024

const fixtureSchema = z.strictObject({
  tree: treeSchema, caudra: caudraMountsSchema, hash: hashSchema, quick: quickOpenSchema, status: statusSchema,
  graph: graphSchema, origins: originsSchema, refs: refsSchema, commit: commitDetailSchema, range: rangeSchema, stashes: stashesSchema,
  diff: diffSchema, binaryDiff: diffSchema, command: commandSchema, undo: undoCommitSchema, error: errorSchema, mergeConflicts: errorSchema, events: z.array(eventSchema),
})

describe("workbench wire contracts", () => {
  test("repository remote is nullable and absent on older nodes", () => {
    const status = { branch: "main", conflicts: [], staged: [], unstaged: [], untracked: [], truncated: false }
    expect(statusSchema.parse(status)).toEqual({ ...status, operation: null })
    expect(statusSchema.parse({ ...status, remote: null }).remote).toBeNull()
    const remote = { host: "forge.example.test", path: "team/project" }
    expect(statusSchema.parse({ ...status, remote }).remote).toEqual(remote)
    expect(statusSchema.safeParse({ ...status, remote: { host: "forge.example.test" } }).success).toBe(false)
  })
  test("branch states are absent on older nodes", async () => {
    const golden = await Bun.file(new URL("./fixtures/golden.json", import.meta.url)).json()
    const { branch_states: _, ...older } = golden.refs
    expect(refsSchema.parse(older).branch_states).toEqual({ default: null, branches: [] })
  })
  test("accepts the Rust golden fixture without dropping fields", async () => {
    const golden: unknown = await Bun.file(new URL("./fixtures/golden.json", import.meta.url)).json()
    expect(golden).toEqual(fixtureSchema.parse(golden))
  })

  test("accepts the compare replies written by Rust endpoint tests", async () => {
    const golden: unknown = await Bun.file(new URL("./fixtures/compare.json", import.meta.url)).json()
    const schema = z.strictObject({ branches: compareSchema, working: compareSchema })
    expect(golden).toEqual(schema.parse(golden))
  })

  test("accepts the mergeability and merge preview replies written by Rust endpoint tests", async () => {
    const golden: unknown = await Bun.file(new URL("./fixtures/merge.json", import.meta.url)).json()
    const schema = z.strictObject({ mergeability: z.record(z.string(), mergeabilitySchema), preview: conflictSchema })
    expect(golden).toEqual(schema.parse(golden))
  })

  test("asks for a compare by its sides, and a merge preview by its commits", async () => {
    const golden = await Bun.file(new URL("./fixtures/compare.json", import.meta.url)).json()
    const merge = await Bun.file(new URL("./fixtures/merge.json", import.meta.url)).json()
    const paths: string[] = []
    const replies = [golden.working, golden.branches, merge.mergeability.clean, merge.preview]
    const client = workbenchClient("id", { token: () => TOKEN, fetch: async path => { paths.push(path); return Response.json(replies[paths.length - 1]) } })

    await client.compare({ head: "HEAD", head_path: "src", direct: false })
    await client.compare({ base: "main", head: "feature", direct: true })
    expect(await client.mergeability("a1", "b2")).toEqual({ state: "clean" })
    await client.compareConflict({ base: "a1", head: "b2", path: "new.ts", from: "old.ts", base_label: "main", head_label: "feature" })
    expect(paths.map(path => path.split("/id/")[1])).toEqual([
      "git/compare?head=HEAD&head_path=src",
      "git/compare?base=main&head=feature&direct=true",
      "git/mergeability?base=a1&head=b2",
      "git/compare/conflict?base=a1&head=b2&path=new.ts&from=old.ts&base_label=main&head_label=feature",
    ])
  })

  test("accepts replacement responses written by Rust endpoint tests", async () => {
    const golden: unknown = await Bun.file(new URL("./fixtures/replace.json", import.meta.url)).json()
    const schema = z.strictObject({ preview: replacePreviewSchema, apply: replaceApplySchema })
    expect(golden).toEqual(schema.parse(golden))
  })

  test("accepts the probe and hash replies written by Rust endpoint tests", async () => {
    const golden = await Bun.file(new URL("./fixtures/preview.json", import.meta.url)).json()
    const client = workbenchClient("id", { token: () => TOKEN, fetch: async (_, init) =>
      init?.method === "HEAD" ? new Response(null, { headers: golden.probe }) : Response.json(golden.hash) })
    const stream = await client.probe(STREAMED)

    expect(stream).toEqual({ contentType: golden.probe["content-type"], bytes: golden.hash.bytes, version: golden.hash.version })
    expect(await client.hash(STREAMED, stream.version)).toEqual(golden.hash)
  })

  test("rejects changes that require a client update", () => {
    expect(eventSchema.safeParse({ type: "changes", sequence: 1, paths: [], git: false }).success).toBe(false)
    expect(hashSchema.safeParse({ hash: "not-a-hash" }).success).toBe(false)
    expect(replaceApplySchema.safeParse({ files: [{ path: "a.txt", status: "replaced", count: 1 }] }).success).toBe(false)
    expect(replaceApplySchema.safeParse({ files: [{ path: "a.txt", status: "skipped", reason: "unknown" }] }).success).toBe(false)
    expect(statusSchema.safeParse({ branch: "main", conflicts: [], staged: [{ path: "a", status: "unknown" }], unstaged: [], untracked: [], truncated: false }).success).toBe(false)
    expect(statusSchema.safeParse({ branch: "main", staged: [], unstaged: [], untracked: [], truncated: false }).success).toBe(false)
  })
})

describe("workbench client", () => {
  test.each<[string, "rename" | "copy", boolean, Response, string]>([
    ["a server without replacing", "rename", true, Response.json({ error: "taken" }, { status: 409 }), REPLACE_UNSUPPORTED],
    ["an entry in the way", "rename", false, Response.json({ error: "taken" }, { status: 409 }), "taken"],
    ["a server without copies", "copy", false, new Response(null, { status: 404 }), COPY_UNSUPPORTED],
    ["a copy of a missing file", "copy", false, Response.json({ error: "gone" }, { status: 404 }), "gone"],
  ])("%s refuses in words that say what to do", async (_, act, replace, reply, message) => {
    const client = workbenchClient("id", { token: () => TOKEN, fetch: async () => reply })
    await expect(client[act]("a", "b", replace)).rejects.toThrow(message)
  })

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
    await client.tree("src/a & b")
    token = "replacement"
    await client.tree()
    expect(requests[0]?.path).toBe("/api/n/self/worktrees/worktree%20id/tree?path=src%2Fa+%26+b")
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
    expect(sent).toEqual({ path: "a.txt", contents: "edited", expected_hash: HASH })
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

  test("asks for a renamed file's old side at the path it moved from", async () => {
    const golden = await Bun.file(new URL("./fixtures/golden.json", import.meta.url)).json()
    const paths: string[] = []
    const sent: (string | null)[] = []
    const client = workbenchClient("id", { token: () => TOKEN, fetch: async (path, init) => {
      paths.push(path)
      sent.push(new Headers(init?.headers).get("If-None-Match"))
      return sent.length === 1 ? Response.json(golden.diff, { headers: { ETag: ETAG } }) : new Response(null, { status: 304 })
    } })
    const query = { path: "b.txt", from: "a.txt", target: "staged" } as const
    const diff = await client.diff(query)
    expect(paths).toEqual(["/api/n/self/worktrees/id/git/diff?path=b.txt&from=a.txt&target=staged"])
    expect(diff.value.from).toBe(golden.diff.from)
    expect(await client.diff(query, diff)).toBe(diff)
    expect(sent).toEqual([null, ETAG])
  })

  test("reads a binary diff's sides from the blob route, a range of them by bytes", async () => {
    const golden = await Bun.file(new URL("./fixtures/golden.json", import.meta.url)).json()
    const requests: { path: string; range: string | null }[] = []
    const client = workbenchClient("id", { token: () => TOKEN, fetch: async (path, init) => {
      requests.push({ path, range: new Headers(init?.headers).get("Range") })
      return new Response(new Uint8Array([1, 2]), { status: 206 })
    } })
    const query = { path: "b.png", from: "a.png", target: "commit", revision: "HEAD" } as const
    const sides = diffSchema.parse(golden.binaryDiff).sides!
    const source = workbenchBinarySource(client, query, sides)

    expect(source.side("old")).toEqual(sides.old)
    expect(source.side("new")).toBeNull()
    expect(await source.read!("old", 4, 2, new AbortController().signal)).toEqual(new Uint8Array([1, 2]))
    expect(requests).toEqual([{ path: "/api/n/self/worktrees/id/git/blob?path=b.png&from=a.png&target=commit&revision=HEAD&side=old", range: "bytes=4-5" }])
    expect(sourceUrl(source.media!("old"))).toBe("/api/n/self/worktrees/id/git/blob?path=b.png&target=commit&side=old&from=a.png&revision=HEAD")
  })

  test("merges and aborts by posting their requests, and a merge that stopped on conflicts says so", async () => {
    const golden = await Bun.file(new URL("./fixtures/golden.json", import.meta.url)).json()
    const sent: { path: string; body: unknown }[] = []
    const client = workbenchClient("id", { token: () => TOKEN, fetch: async (path, init) => {
      sent.push({ path, body: JSON.parse(String(init?.body)) })
      return path.endsWith("git/merge") ? Response.json(golden.mergeConflicts, { status: 409 }) : Response.json(golden.command)
    } })
    const request = { revision: "b2", name: "feature", expected_branch: "main", expected_head: "a1", strategy: "no_fast_forward" } as const

    const refused = await client.merge(request).catch((error: unknown) => error)
    await client.abort("merge")

    expect(refused).toBeInstanceOf(WorkbenchError)
    expect(refused).toMatchObject({ status: 409, message: golden.mergeConflicts.error, reason: MERGE_CONFLICTS })
    expect(sent).toEqual([{ path: "/api/n/self/worktrees/id/git/merge", body: request }, { path: "/api/n/self/worktrees/id/git/abort", body: { expected: "merge" } }])
  })

  test("does not treat an HTTP refusal as a successful empty mutation", async () => {
    const client = workbenchClient("id", { token: () => TOKEN, fetch: async () => new Response("Signed out", { status: 401 }) })
    await expect(client.stage(["a.txt"])).rejects.toMatchObject({ status: 401 })
  })

  test("reports deadline and removal refusals without retrying", async () => {
    let reads = 0
    let writes = 0
    const client = workbenchClient("id", { token: () => TOKEN, fetch: async (_path, init) => {
      if (init?.method === "POST") { writes++; return Response.json({ error: REFUSAL }, { status: 409 }) }
      if (reads++ === 0) return Response.json({ error: REFUSAL }, { status: 409 })
      return Response.json({ entries: [], truncated: false })
    } })
    await expect(client.tree()).rejects.toMatchObject({ status: 409 })
    expect(reads).toBe(1)
    await expect(client.stage(["a.txt"])).rejects.toMatchObject({ status: 409 })
    expect(writes).toBe(1)
  })

  test("passes cancellation to the request waiting on the server", async () => {
    const controller = new AbortController()
    let reads = 0
    const client = workbenchClient("id", { token: () => TOKEN, fetch: async (_path, init) => {
      reads++
      expect(init?.signal).toBe(controller.signal)
      controller.abort()
      init?.signal?.throwIfAborted()
      throw new Error("The request should have been aborted")
    } })
    await expect(client.read("a.txt", { signal: controller.signal })).rejects.toMatchObject({ name: "AbortError" })
    expect(reads).toBe(1)
  })

  test("lets the server order reads and writes without a per-tab barrier", async () => {
    const reading = Promise.withResolvers<Response>()
    const writing = Promise.withResolvers<Response>()
    const startedRead = Promise.withResolvers<void>()
    const startedWrite = Promise.withResolvers<void>()
    const calls: string[] = []
    const client = workbenchClient("id", { token: () => TOKEN, fetch: async (path) => {
      calls.push(path)
      if (path.includes("git/stage")) { startedWrite.resolve(); return writing.promise }
      if (calls.length === 1) { startedRead.resolve(); return reading.promise }
      return Response.json({ entries: [], truncated: false })
    } })
    const firstRead = client.tree()
    await startedRead.promise
    const stage = client.stage(["a.txt"])
    const lastRead = client.tree("src")
    await startedWrite.promise
    expect(calls).toHaveLength(3)
    reading.resolve(Response.json({ entries: [], truncated: false }))
    await firstRead
    writing.resolve(new Response(null, { status: 204 }))
    await Promise.all([stage, lastRead])
    expect(calls.map(path => path.split("/id/")[1])).toEqual(["tree?path=", "git/stage", "tree?path=src"])
  })

  test.each<[GraphQuery, string]>([
    [{ source: "all", hide_remotes: ["fork", "up stream"] }, "git/graph?source=all&hide_remotes=%5B%22fork%22%2C%22up+stream%22%5D"],
    [{ source: "all", hide_remotes: [] }, "git/graph?source=all"],
    [{ source: "tracked" }, "git/graph?source=tracked"],
  ])("the graph asks for %p as %p", async (query, expected) => {
    const golden = await Bun.file(new URL("./fixtures/golden.json", import.meta.url)).json()
    const calls: string[] = []
    const client = workbenchClient("id", { token: () => TOKEN, fetch: async path => { calls.push(path); return Response.json(golden.graph) } })
    await client.graph(query)
    expect(calls.map(path => path.split("/id/")[1])).toEqual([expected])
  })

  test("the hub names the sessions that made the commits a terminal of its machine leaves unnamed", async () => {
    const golden = await Bun.file(new URL("./fixtures/golden.json", import.meta.url)).json()
    const [named, unnamed] = [golden.graph.commits[0], { ...golden.graph.commits[0], id: "b".repeat(40) }]
    const page = { ...golden.graph, commits: [named, unnamed], origins: { [named.id]: golden.origins.origins[named.id] } }
    const fromHub = { ...golden.origins.origins[named.id], title: "Named by the hub" }
    const asked: string[][] = []
    const client = workbenchClient("id", { token: () => TOKEN, fetch: async () => Response.json(page), originsFrom: async commits => {
      asked.push(commits)
      return { [named.id]: fromHub, [unnamed.id]: fromHub }
    } })

    expect((await client.graph()).origins).toEqual({ ...page.origins, [unnamed.id]: fromHub })
    expect(asked).toEqual([[unnamed.id]])
  })

  test("a page keeps the sessions its own node named when the hub cannot say", async () => {
    const golden = await Bun.file(new URL("./fixtures/golden.json", import.meta.url)).json()
    const page = { ...golden.graph, commits: [...golden.graph.commits, { ...golden.graph.commits[0], id: "b".repeat(40) }] }
    const debug = spyOn(console, "debug").mockImplementation(() => {})
    const client = workbenchClient("id", { token: () => TOKEN, fetch: async () => Response.json(page), originsFrom: async () => { throw new WorkbenchError(500, REFUSAL) } })

    expect((await client.graph()).origins).toEqual(golden.graph.origins)
    debug.mockRestore()
  })

  test.each([true, false])("a commit's session comes from the hub when its own node names none: %p", async fromHub => {
    const golden = await Bun.file(new URL("./fixtures/golden.json", import.meta.url)).json()
    const origin = golden.commit.origin
    const paths: string[] = []
    const client = workbenchClient("id", {
      token: () => TOKEN,
      fetch: async path => { paths.push(path); return Response.json({ ...golden.commit, origin: null }) },
      ...fromHub ? { originsFrom: async (commits: string[]) => ({ [commits[0]!]: origin }) } : {},
    })

    expect((await client.commitDetail(golden.commit.id)).origin).toEqual(fromHub ? origin : null)
    expect(paths).toHaveLength(1)
  })

  test("origins asks for the commits as one list", async () => {
    const golden = await Bun.file(new URL("./fixtures/golden.json", import.meta.url)).json()
    const paths: string[] = []
    const client = workbenchClient("id", { token: () => TOKEN, fetch: async path => { paths.push(path); return Response.json(golden.origins) } })

    expect(await client.origins(["a1", "b2"])).toEqual(golden.origins.origins)
    expect(paths.map(path => path.split("/id/")[1])).toEqual(["git/origins?commits=a1%2Cb2"])
  })

  test("previews replacements and applies selected file hashes", async () => {
    const golden = await Bun.file(new URL("./fixtures/replace.json", import.meta.url)).json()
    const requests: { path: string; body: unknown }[] = []
    const client = workbenchClient("id", { token: () => TOKEN, fetch: async (path, init) => {
      requests.push({ path, body: JSON.parse(String(init?.body)) })
      return Response.json(path.endsWith("preview") ? golden.preview : golden.apply)
    } })
    const request = { query: "hello", replacement: "$1", regex: true, exclude: "*.lock" }
    const preview = await client.replacePreview(request)
    const files = preview.files.map(file => ({ path: file.path, expected_hash: file.hash }))
    const applied = await client.replaceApply({ ...request, files })
    expect(requests).toEqual([
      { path: "/api/n/self/worktrees/id/replace/preview", body: request },
      { path: "/api/n/self/worktrees/id/replace/apply", body: { ...request, files } },
    ])
    expect(applied.files.map(file => file.status)).toEqual(["replaced", "stale", "skipped", "skipped", "skipped"])
  })

  test("a file a viewer streams is probed for its version, then read and hashed at that version alone", async () => {
    const requests: { path: string; method?: string }[] = []
    const client = workbenchClient("id", { token: () => TOKEN, fetch: async (path, init) => {
      requests.push({ path, method: init?.method })
      if (init?.method === "HEAD") return new Response(null, { headers: { "content-type": PDF_TYPE, "content-length": String(STREAMED_BYTES), etag: `"${VERSION}"` } })
      return Response.json({ version: VERSION, bytes: STREAMED_BYTES, sha256: HASH })
    } })

    expect(await client.probe(STREAMED)).toEqual({ contentType: PDF_TYPE, bytes: STREAMED_BYTES, version: VERSION })
    expect(client.previewUrl(STREAMED, VERSION)).toBe(`/api/n/self/worktrees/id/preview?path=big+report.pdf&v=${VERSION}`)
    expect(await client.hash(STREAMED, VERSION)).toEqual({ version: VERSION, bytes: STREAMED_BYTES, sha256: HASH })
    expect(requests).toEqual([
      { path: "/api/n/self/worktrees/id/preview?path=big+report.pdf", method: "HEAD" },
      { path: `/api/n/self/worktrees/id/hash?path=big+report.pdf&v=${VERSION}`, method: undefined },
    ])
  })

  test.each([null, "W/\"weak\"", `"${VERSION.toUpperCase()}"`])("a probe whose entity tag %p names no version is refused", async etag => {
    const client = workbenchClient("id", { token: () => TOKEN, fetch: async () => new Response(null, {
      headers: { "content-type": PDF_TYPE, "content-length": String(STREAMED_BYTES), ...(etag !== null && { etag }) },
    }) })
    await expect(client.probe(STREAMED)).rejects.toThrow()
  })
})
