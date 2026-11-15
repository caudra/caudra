import { emptyIntelHost, putDiagnostics, type IntelHostState } from "@/store/intel"
import { dirty, type Document } from "@/workbench/model"
import { WorkbenchError } from "@/workbench/client"
import type { IntelClient, IntelSocket, Operation, Parameters } from "./client"
import type { IntelEvent, IntelInput, Reply } from "./schema"

const COALESCE_MS = 150
const RECONNECT_MS = 1500
const QUERY_TIMEOUT_MS = 8000
const MAX_DOCUMENT_BYTES = 4 * 1024 * 1024
const MAX_TOTAL_BYTES = 16 * 1024 * 1024
const MAX_DOCUMENTS = 16
const DOCUMENT_LIMIT = "Some open files exceed the intelligence limits (16 files, 4 MiB each, 16 MiB total)."
const runtimes = new Map<string, IntelRuntime>()
export const intelRuntime = (key: string) => runtimes.get(key)

export class IntelRuntime {
  state = emptyIntelHost()
  private socket?: IntelSocket
  private connection?: string
  private sequence?: number
  private stopped = true
  private attempt = 0
  private retry?: ReturnType<typeof setTimeout>
  private debounce?: ReturnType<typeof setTimeout>
  private documents = new Map<string, Document>()
  private sent = new Map<string, number>()
  private acknowledged = new Map<string, number>()
  private listeners = new Set<() => void>()
  private requests = new Map<string, number>()
  private generation = 0
  private supported = new Map<string, boolean>()
  private checking = new Set<string>()
  private supportLifetime = new AbortController()

  private client: IntelClient
  private publish: (state: IntelHostState) => void

  constructor(client: IntelClient, publish: (state: IntelHostState) => void) {
    this.client = client
    this.publish = publish
  }

  private update(state: IntelHostState) {
    this.state = state
    this.publish(state)
    for (const listener of this.listeners) listener()
  }

  start(key?: string) {
    if (!this.stopped) return
    this.stopped = false
    if (key) runtimes.set(key, this)
    void this.connect()
  }

  stop(key?: string) {
    this.stopped = true
    this.attempt++
    clearTimeout(this.retry)
    clearTimeout(this.debounce)
    this.socket?.close()
    this.reset("disconnected")
    if (key && runtimes.get(key) === this) runtimes.delete(key)
  }

  private reset(phase: IntelHostState["phase"], error?: string) {
    this.supportLifetime.abort()
    this.supportLifetime = new AbortController()
    this.checking.clear()
    this.connection = undefined
    this.sequence = undefined
    this.sent.clear()
    this.acknowledged.clear()
    this.generation = 0
    this.update({ ...emptyIntelHost(), phase, error })
  }

  private async connect() {
    const attempt = ++this.attempt
    this.reset("connecting")
    try {
      const status = await this.client.status()
      if (this.stopped || this.attempt !== attempt) return
      if (!status.enabled) { this.reset("disabled"); return }
      const socket = await this.client.connect(event => {
        if (!this.stopped && this.attempt === attempt) this.receive(event)
      })
      if (this.stopped || this.attempt !== attempt) { socket.close(); return }
      this.socket = socket
      socket.addEventListener("close", () => {
        if (this.stopped || this.attempt !== attempt) return
        this.attempt++
        this.reset("disconnected")
        this.retry = setTimeout(() => { void this.connect() }, RECONNECT_MS)
      })
    } catch (error) {
      if (this.stopped || this.attempt !== attempt) return
      this.reset("disconnected", error instanceof Error ? error.message : String(error))
      if (!(error instanceof WorkbenchError && [401, 403, 404].includes(error.status))) {
        this.retry = setTimeout(() => { void this.connect() }, RECONNECT_MS)
      }
    }
  }

  syncDocuments(documents: Record<string, Document>) {
    this.documents = new Map(Object.values(documents).filter(doc => doc.snapshot?.kind === "text").map(doc => [doc.path, doc]))
    for (const path of this.supported.keys()) if (!this.documents.has(path)) this.supported.delete(path)
    if (this.stopped) return
    this.update({ ...this.state, overlays: Object.fromEntries([...this.documents].map(([path, doc]) => [path, doc.revision])) })
    clearTimeout(this.debounce)
    this.debounce = setTimeout(() => this.flush(), COALESCE_MS)
  }

  matches(path: string, text: string) { return this.documents.get(path)?.draft === text }

  private send(input: IntelInput) {
    if (this.socket?.readyState === 1) this.socket.send(JSON.stringify(input))
  }

  private checkSupport(path: string) {
    if (this.checking.has(path) || this.checking.size >= MAX_DOCUMENTS) return
    this.checking.add(path)
    const lifetime = this.supportLifetime.signal
    const signal = AbortSignal.any([lifetime, AbortSignal.timeout(QUERY_TIMEOUT_MS)])
    void this.client.fileInfo(path, signal).then(info => {
      if (signal.aborted || this.stopped) return
      this.checking.delete(path)
      if (this.documents.has(path)) this.supported.set(path, info.supported)
      this.flush()
      for (const listener of this.listeners) listener()
    }, () => {
      if (this.stopped || lifetime.aborted) return
      this.socket?.close()
    })
  }

  flush() {
    clearTimeout(this.debounce)
    if (!this.connection) return
    let total = 0
    let limited = false
    const eligible = new Map<string, Document>()
    const documents = [...this.documents.values()].sort((a, b) => Number(dirty(b)) - Number(dirty(a)))
    for (const document of documents) {
      if (this.supported.get(document.path) === false) continue
      const bytes = new TextEncoder().encode(document.draft).length
      if (bytes > MAX_DOCUMENT_BYTES || total + bytes > MAX_TOTAL_BYTES || eligible.size >= MAX_DOCUMENTS) { limited = true; continue }
      if (!this.supported.has(document.path)) { this.checkSupport(document.path); continue }
      total += bytes
      eligible.set(document.path, document)
    }
    for (const path of this.sent.keys()) if (!eligible.has(path)) {
      this.send({ op: "close", path })
      this.sent.delete(path)
      this.acknowledged.delete(path)
    }
    for (const { path, revision, draft: text } of eligible.values()) {
      const sent = this.sent.get(path)
      if (sent === revision || sent !== undefined && this.acknowledged.get(path) !== sent) continue
      this.send(sent === undefined ? { op: "open", path, revision, text } : { op: "change", path, baseRevision: sent, revision, text })
      this.sent.set(path, revision)
    }
    if (limited && this.state.error !== DOCUMENT_LIMIT) this.update({ ...this.state, error: DOCUMENT_LIMIT })
    else if (!limited && this.state.error === DOCUMENT_LIMIT) this.update({ ...this.state, error: undefined })
  }

  private resync() {
    this.sequence = undefined
    this.update({ ...this.state, diagnostics: {} })
    this.send({ op: "resync" })
  }

  private receive(event: IntelEvent) {
    if (event.type === "ready") {
      this.connection = event.connection
      this.generation = event.status.generation
      this.update({ ...emptyIntelHost(), phase: "connected", epoch: event.epoch, status: event.status, capabilities: event.capabilities, overlays: Object.fromEntries([...this.documents].map(([path, doc]) => [path, doc.revision])) })
      this.flush()
      return
    }
    if (event.type === "ack") {
      if (this.sent.get(event.path) !== event.revision) return
      this.acknowledged.set(event.path, event.revision)
      for (const listener of this.listeners) listener()
      this.flush()
      return
    }
    if (event.type === "error") {
      this.update({ ...this.state, error: event.message, diagnostics: {} })
      // The server does not identify the refused document, so none of the pending acks are safe.
      this.socket?.close()
      return
    }
    if (event.type === "resync") { this.resync(); return }
    if (event.type === "snapshot") {
      this.sequence = event.seq
      this.generation = Math.max(this.generation, event.status.generation)
      let state: IntelHostState = { ...this.state, status: event.status, diagnostics: {} }
      for (const report of event.diagnostics) state = putDiagnostics(state, report)
      this.update(state)
      return
    }
    if (this.sequence === undefined) return
    if (event.seq !== this.sequence + 1) { this.resync(); return }
    this.sequence = event.seq
    if (event.type === "status") {
      this.generation = Math.max(this.generation, event.status.generation)
      this.update({ ...this.state, status: event.status })
    } else if (event.type === "diagnostics") this.update(putDiagnostics(this.state, event))
    else {
      const reports = { ...this.state.diagnostics[event.path] }
      delete reports[event.scope]
      this.update({ ...this.state, diagnostics: { ...this.state.diagnostics, [event.path]: reports } })
    }
  }

  private async waitForAck(path: string, revision: number, epoch: string, signal: AbortSignal): Promise<boolean> {
    this.flush()
    return new Promise(resolve => {
      const check = () => {
        const current = !signal.aborted && this.state.epoch === epoch && this.documents.get(path)?.revision === revision && this.supported.get(path) !== false
        if (current && this.acknowledged.get(path) !== revision) return
        this.listeners.delete(check)
        signal.removeEventListener("abort", check)
        resolve(current)
      }
      this.listeners.add(check)
      signal.addEventListener("abort", check, { once: true })
      check()
    })
  }

  async query(operation: Operation, parameters: Parameters, options: { signal?: AbortSignal; channel?: string } = {}): Promise<Reply | null> {
    const epoch = this.state.epoch
    if (!epoch || !this.connection) return null
    const path = typeof parameters.path === "string" ? parameters.path : undefined
    if (path !== undefined && this.supported.get(path) === false) return null
    const revision = path === undefined ? undefined : this.documents.get(path)?.revision
    const channel = options.channel ?? `${operation}:${path ?? ""}`
    const request = (this.requests.get(channel) ?? 0) + 1
    this.requests.set(channel, request)
    const signal = AbortSignal.any([AbortSignal.timeout(QUERY_TIMEOUT_MS), ...options.signal ? [options.signal] : []])
    if (path !== undefined && revision !== undefined && !await this.waitForAck(path, revision, epoch, signal)) return null
    if (signal.aborted || this.requests.get(channel) !== request || this.state.epoch !== epoch) return null
    try {
      const reply = await this.client.query(operation, { ...parameters, connection: this.connection }, signal)
      if (signal.aborted || this.state.epoch !== epoch || reply.epoch !== epoch || this.requests.get(channel) !== request) return null
      if (revision !== undefined && (reply.revision !== revision || this.documents.get(path!)?.revision !== revision)) return null
      if (reply.stale || reply.indexGeneration < this.generation) return null
      this.generation = reply.indexGeneration
      return reply
    } catch (error) {
      if (!signal.aborted && this.state.epoch === epoch && this.requests.get(channel) === request) this.update({ ...this.state, error: error instanceof Error ? error.message : String(error) })
      return null
    }
  }
}
