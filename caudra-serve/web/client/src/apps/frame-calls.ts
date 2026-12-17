import { ConfirmNeeded, RevisionChanged, type AppsApi, type CallOutcome, type Confirmation, type ConfirmRequest } from "@/apps/api"
import { frameMessage, MAX_INPUT_BYTES, reply, type CallError, type ParentMessage } from "./protocol"

/** The most calls one frame has in flight; more are refused at once. */
export const MAX_PENDING_CALLS = 16
export const BUSY = "busy"
export const DENIED = "denied"
export const UNAVAILABLE = "unavailable"
export const UNKNOWN_TOOL = "unknown_tool"
export const INVALID_INPUT = "invalid_input"
export const TOO_MANY_CALLS = `More than ${MAX_PENDING_CALLS} calls are in flight.`
export const DECLINED = "The user declined the call."
export const APP_CHANGED = "The app changed. Its UI reloads."
export const INPUT_TOO_LARGE = `The input is larger than ${MAX_INPUT_BYTES} bytes as JSON.`
export const INPUT_NOT_JSON = "The input cannot be sent as JSON."

const encoder = new TextEncoder()

export interface FrameHost {
  /** The tools of the revision the frame shows. */
  tools: ReadonlySet<string>
  run: (tool: string, input: unknown, signal: AbortSignal) => Promise<CallOutcome>
  mounted: () => void
  failed: (message: string) => void
  send: (message: ParentMessage) => void
}

function refusal(kind: string, message: string): { ok: false; error: CallError } {
  return { ok: false, error: { kind, message } }
}

/** Why the call cannot go to the server, or null when it can. */
function refused(tools: ReadonlySet<string>, tool: string, input: unknown, pending: number): { ok: false; error: CallError } | null {
  if (pending >= MAX_PENDING_CALLS) return refusal(BUSY, TOO_MANY_CALLS)
  if (!tools.has(tool)) return refusal(UNKNOWN_TOOL, `This app has no tool named ${tool}.`)
  let json: string | undefined
  try {
    json = JSON.stringify(input)
  } catch {
    return refusal(INVALID_INPUT, INPUT_NOT_JSON)
  }
  if (json === undefined) return refusal(INVALID_INPUT, INPUT_NOT_JSON)
  return encoder.encode(json).length > MAX_INPUT_BYTES ? refusal(INVALID_INPUT, INPUT_TOO_LARGE) : null
}

export function frameCalls(host: FrameHost) {
  const pending = new Set<number>()
  const lifetime = new AbortController()
  const send = (message: ParentMessage) => {
    if (!lifetime.signal.aborted) host.send(message)
  }
  const hear = (data: unknown) => {
    if (lifetime.signal.aborted) return
    const message = frameMessage(data)
    switch (message?.kind) {
      case "mounted":
        host.mounted()
        return
      case "error":
        host.failed(message.message)
        return
      case "call": {
        const { id, tool, input } = message
        if (pending.has(id)) return
        const refusal = refused(host.tools, tool, input, pending.size)
        if (refusal) return send(reply(id, refusal))
        pending.add(id)
        void host
          .run(tool, input, lifetime.signal)
          .catch((error: unknown): CallOutcome => ({ ok: false, error: { kind: UNAVAILABLE, message: error instanceof Error ? error.message : String(error) } }))
          .then((outcome) => {
            pending.delete(id)
            send(reply(id, outcome))
          })
      }
    }
  }
  return { hear, close: () => lifetime.abort() }
}

export type Confirm = (request: ConfirmRequest, signal: AbortSignal) => Promise<Confirmation | null>

export interface ToolRun {
  api: Pick<AppsApi, "call">
  app: string
  revision: string
  /** Asks the user about a call the server holds for confirmation: null declines. */
  confirm: Confirm
  /** The server runs `revision` now, so the frame is stale. */
  changed: (revision: string) => void
}

/** Calls `tool` through the server as the page, asking the user first when the server says so.
 * A confirmation holds only for what the dialog showed: when the server holds the call again
 * because the app's authority moved meanwhile, the user is asked about what it shows now. */
export async function runTool({ api, app, revision, confirm, changed }: ToolRun, tool: string, input: unknown, signal: AbortSignal): Promise<CallOutcome> {
  let confirmed: { confirm: Confirmation; approval: string } | undefined
  for (;;) {
    try {
      return await api.call(app, { revision, tool, input, ...confirmed }, signal)
    } catch (error) {
      if (error instanceof RevisionChanged) {
        changed(error.revision)
        return refusal(UNAVAILABLE, APP_CHANGED)
      }
      if (!(error instanceof ConfirmNeeded) || error.request.approval === confirmed?.approval) throw error
      const answer = await confirm(error.request, signal)
      if (answer === null || signal.aborted) return refusal(DENIED, DECLINED)
      confirmed = { confirm: answer, approval: error.request.approval }
    }
  }
}
