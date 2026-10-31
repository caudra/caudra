import { z } from "zod"
import {
  branchesSchema, commandSchema, diffSchema, errorSchema, eventSchema, hashSchema,
  logSchema, quickOpenSchema, statusSchema, ticketSchema, treeSchema,
  type DiffQuery, type SearchInput, type WorkbenchEvent,
} from "./schema"

const PROTOCOL = "caudra.workbench"
const BAD_FRAME = "The server sent an invalid workbench event"
const READ_RETRY_DELAYS = [150, 300, 600]

export class WorkbenchError extends Error {
  readonly status: number
  constructor(status: number, message: string) { super(message); this.status = status }
}

export type FileRead = { status: 304; hash: string } | {
  status: 200 | 206
  hash: string
  etag: string
  binary: boolean
  contentType: string
  contentRange: string | null
  bytes: ArrayBuffer
}

type Options = {
  token: () => string | null
  fetch?: (path: string, init?: RequestInit) => Promise<Response>
  origin?: string
}
type ReadOptions = { include_ignored?: boolean; etag?: string; range?: string; signal?: AbortSignal }

export function workbenchClient(id: string, options: Options) {
  const prefix = `/api/worktrees/${encodeURIComponent(id)}/`
  const fetch = options.fetch ?? globalThis.fetch.bind(globalThis)
  let writer: Promise<unknown> = Promise.resolve()
  const readers = new Set<Promise<Response>>()
  const path = (suffix: string, query: Record<string, string | number | boolean | undefined> = {}) => {
    const parameters = new URLSearchParams()
    for (const [name, value] of Object.entries(query)) if (value !== undefined) parameters.set(name, String(value))
    const encoded = parameters.toString()
    return `${prefix}${suffix}${encoded ? `?${encoded}` : ""}`
  }
  const send = async (url: string, init: RequestInit) => {
    const headers = new Headers(init.headers)
    const token = options.token()
    if (token) headers.set("Authorization", `Bearer ${token}`)
    let response = await fetch(url, { ...init, headers })
    if (!init.method || init.method === "GET") {
      for (const delay of READ_RETRY_DELAYS) {
        if (response.status !== 409) break
        await response.body?.cancel()
        await new Promise<void>((resolve, reject) => {
          const signal = init.signal
          signal?.throwIfAborted()
          const abort = () => { clearTimeout(timer); reject(signal?.reason) }
          const timer = setTimeout(() => { signal?.removeEventListener("abort", abort); resolve() }, delay)
          signal?.addEventListener("abort", abort, { once: true })
        })
        response = await fetch(url, { ...init, headers })
      }
    }
    if (!response.ok && response.status !== 304) {
      const body = await response.text()
      let message = body || `${response.status} ${response.statusText}`
      try { message = errorSchema.parse(JSON.parse(body)).error } catch {}
      throw new WorkbenchError(response.status, message)
    }
    return response
  }
  const request = (url: string, init: RequestInit = {}) => {
    if (init.method === "POST") {
      const pending = Promise.allSettled([writer, ...readers]).then(() => send(url, init))
      writer = pending.then(() => undefined, () => undefined)
      return pending
    }
    const pending = writer.then(() => send(url, init))
    readers.add(pending)
    void pending.then(() => readers.delete(pending), () => readers.delete(pending))
    return pending
  }
  const get = async <T>(schema: z.ZodType<T>, suffix: string, query?: Record<string, string | number | boolean | undefined>) => {
    const response = await request(path(suffix, query))
    return schema.parse(await response.json())
  }
  const post = (suffix: string, body: unknown = {}) => request(path(suffix), {
    method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(body),
  })
  const command = async (suffix: string, body?: unknown) => commandSchema.parse(await (await post(`git/${suffix}`, body)).json())

  return {
    worktreeId: id,
    tree: (filePath = "", include_ignored = false) => get(treeSchema, "tree", { path: filePath, include_ignored }),
    quickOpen: (q: string, include_ignored = false, limit = 50) => get(quickOpenSchema, "quick-open", { q, include_ignored, limit }),
    status: () => get(statusSchema, "git/status"),
    log: (offset = 0, limit = 50) => get(logSchema, "git/log", { offset, limit }),
    diff: (query: DiffQuery) => get(diffSchema, "git/diff", { ...query }),
    branches: () => get(branchesSchema, "git/branches"),
    async read(filePath: string, readOptions: ReadOptions = {}): Promise<FileRead> {
      const headers = new Headers()
      if (readOptions.etag) headers.set("If-None-Match", readOptions.etag)
      if (readOptions.range) headers.set("Range", readOptions.range)
      const response = await request(path("read", { path: filePath, include_ignored: readOptions.include_ignored }), { headers, signal: readOptions.signal })
      const hash = hashSchema.parse({ hash: response.headers.get("x-caudra-content-hash") }).hash
      if (response.status === 304) return { status: 304, hash }
      const status = z.union([z.literal(200), z.literal(206)]).parse(response.status)
      return { status, hash, etag: response.headers.get("etag") ?? "", binary: response.headers.get("x-caudra-binary") === "true", contentType: response.headers.get("content-type") ?? "application/octet-stream", contentRange: response.headers.get("content-range"), bytes: await response.arrayBuffer() }
    },
    async write(path: string, contents: string, expected_hash: string, include_ignored = false) {
      return hashSchema.parse(await (await post("write", { path, contents, expected_hash, include_ignored })).json())
    },
    async create(path: string, directory = false) { await post("create", { path, directory }) },
    async rename(from: string, to: string) { await post("rename", { from, to }) },
    async delete(path: string, include_ignored = false) { await post("delete", { path, include_ignored }) },
    async stage(paths: string[]) { await post("git/stage", { paths }) },
    async unstage(paths: string[]) { await post("git/unstage", { paths }) },
    async discard(paths: string[]) { await post("git/discard", { paths }) },
    commit: (message: string) => command("commit", { message }),
    push: () => command("push"),
    pull: () => command("pull"),
    async connect(kind: "watch" | "search", onEvent: (event: WorkbenchEvent) => void, include_ignored = false) {
      const { ticket } = ticketSchema.parse(await (await post(`${kind}/ticket`)).json())
      const url = new URL(path(`${kind}/connect`, { include_ignored }), options.origin ?? globalThis.location.origin)
      url.protocol = url.protocol === "https:" ? "wss:" : "ws:"
      const socket = new WebSocket(url, [PROTOCOL, `caudra.ticket.${ticket}`])
      socket.addEventListener("message", event => {
        let parsed: WorkbenchEvent
        try { parsed = eventSchema.parse(JSON.parse(String(event.data))) }
        catch { socket.close(1007, BAD_FRAME); return }
        onEvent(parsed)
      })
      return socket
    },
  }
}

export function sendSearch(socket: WebSocket, input: SearchInput) {
  socket.send(JSON.stringify(input))
}
