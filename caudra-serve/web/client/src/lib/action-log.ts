/** The localStorage key that turns the action log on outside dev builds. */
export const ACTION_LOG_FLAG = "caudra-action-log"
export const ACTION_LOG_SIZE = 500
/** The window property the log is read from. */
export const ACTION_LOG_GLOBAL = "__caudraActions"

/** The fields a summary keeps: ids, kinds, and codes, never what anyone
 * wrote or a tool returned. */
const KEPT = [
  "type",
  "key",
  "channel",
  "sessionId",
  "runId",
  "promptId",
  "messageId",
  "requestId",
  "restoration",
  "request",
  "lease",
  "code",
  "readiness",
  "stopReason",
  "steer",
  "id",
  "ms",
] as const

export type Summary = Record<string, unknown>

export interface ActionEntry {
  seq: number
  at: number
  msg: Summary
  effects: Summary[]
}

export interface ActionLogView {
  entries: () => ActionEntry[]
  since: (seq: number) => ActionEntry[]
  clear: () => void
}

function primitive(value: unknown): boolean {
  return value === null || ["string", "number", "boolean"].includes(typeof value)
}

function record(value: unknown): Record<string, unknown> | null {
  return typeof value === "object" && value !== null ? (value as Record<string, unknown>) : null
}

/** What the log keeps of a message or an effect. */
export function summarize(value: { type: string }): Summary {
  const fields = value as unknown as Record<string, unknown>
  const summary: Summary = {}
  for (const field of KEPT) {
    if (primitive(fields[field])) summary[field] = fields[field]
  }
  const update = record(fields.update)
  if (typeof update?.sessionUpdate === "string") summary.sessionUpdate = update.sessionUpdate
  const error = record(fields.error)
  if (typeof error?.code === "number") summary.code = error.code
  const outcome = record(fields.outcome)
  if (typeof outcome?.status === "string") summary.outcome = outcome.status
  const ask = record(fields.ask)
  if (ask !== null && primitive(ask.requestId)) summary.requestId = ask.requestId
  const then = record(fields.then)
  if (typeof then?.type === "string") summary.then = summarize(then as { type: string })
  return summary
}

/** The last `size` messages and the effects each made, oldest first. */
export class ActionLog implements ActionLogView {
  private ring: ActionEntry[] = []
  private next = 0
  private seq = 0
  private readonly size: number

  constructor(size = ACTION_LOG_SIZE) {
    this.size = size
  }

  record(msg: { type: string }, effects: readonly { type: string }[], at: number) {
    const entry = { seq: ++this.seq, at, msg: summarize(msg), effects: effects.map(summarize) }
    if (this.ring.length < this.size) this.ring.push(entry)
    else this.ring[this.next] = entry
    this.next = (this.next + 1) % this.size
  }

  entries = (): ActionEntry[] =>
    this.ring.length < this.size ? this.ring.slice() : [...this.ring.slice(this.next), ...this.ring.slice(0, this.next)]

  since = (seq: number): ActionEntry[] => this.entries().filter((entry) => entry.seq > seq)

  clear = () => {
    this.ring = []
    this.next = 0
  }
}

/** Whether the page keeps the log: in a dev build, or once the flag is set
 * in storage that answers. */
export function actionLogEnabled(storage: { getItem: (key: string) => string | null }, dev: boolean): boolean {
  if (dev) return true
  try {
    return storage.getItem(ACTION_LOG_FLAG) === "1"
  } catch {
    return false
  }
}

/** Lets tests and DevTools read `log` from `host`. */
export function exposeActionLog(host: object, log: ActionLogView) {
  Object.defineProperty(host, ACTION_LOG_GLOBAL, {
    value: { entries: log.entries, since: log.since, clear: log.clear },
    configurable: true,
  })
}
