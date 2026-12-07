import { z } from "zod"

import { APP_NAME } from "@/apps/name"
import { Refused, signedIn } from "@/lib/api"
import type { Fetch, TokenStorage } from "@/store/shell"

export const APPS_PATH = "/api/apps"
/** What a server answers while `experimental.apps` is off. */
const APPS_OFF_STATUS = 404
const CONFLICT = 409
const REVISION_CHANGED = "revision_changed"
const CONFIRM = "confirm"
const POST = "POST"
const DELETE = "DELETE"
const JSON_HEADERS = { "Content-Type": "application/json" }

const toolSchema = z.object({ name: z.string(), description: z.string(), read_only: z.boolean(), destructive: z.boolean() })
const appSchema = z.object({
  name: z.string().regex(APP_NAME),
  description: z.string(),
  revision: z.string().min(1),
  ui: z.boolean(),
  tools: z.array(toolSchema),
  shadowed: z.boolean(),
})
const listSchema = z.object({ apps: z.array(appSchema) })
const ticketSchema = z.object({ url: z.string().startsWith("/apps/frame/"), frame: z.string().min(1) })
const callErrorSchema = z.object({ kind: z.string(), message: z.string() })
const callSchema = z.discriminatedUnion("ok", [
  z.object({ ok: z.literal(true), value: z.unknown() }),
  z.object({ ok: z.literal(false), error: callErrorSchema }),
])
const connectionSchema = z.object({
  role: z.string(),
  service: z.string(),
  /** The saved connection's id and the name its owner gave it. */
  connection: z.string(),
  label: z.string(),
  identity: z.string(),
  methods: z.array(z.string()),
})
const conflictSchema = z.discriminatedUnion("reason", [
  z.object({ reason: z.literal(REVISION_CHANGED), revision: z.string() }),
  z.object({
    reason: z.literal(CONFIRM),
    tool: z.string(),
    description: z.string(),
    destructive: z.boolean(),
    input: z.unknown(),
    connections: z.array(connectionSchema),
    /** What the confirmation names back: it holds only for this tool, input, code and authority. */
    approval: z.string().min(1),
  }),
])

export type AppTool = z.infer<typeof toolSchema>
export type AppSummary = z.infer<typeof appSchema>
export type CallOutcome = z.infer<typeof callSchema>
/** A tool call that waits for the user, as the server describes it. */
export type ConfirmRequest = Omit<Extract<z.infer<typeof conflictSchema>, { reason: typeof CONFIRM }>, "reason">
/** `once` runs this call; `remember` runs it and every later call of the tool while the app's
 * revision, the tool's code and the connections it was approved with stay the same. */
export type Confirmation = "once" | "remember"

/** The server runs no apps: `experimental.apps` is off. */
export class AppsOff extends Error {}

/** The app moved to `revision` since the caller read it. */
export class RevisionChanged extends Error {
  readonly revision: string

  constructor(revision: string) {
    super(`The app changed to revision ${revision}`)
    this.revision = revision
  }
}

/** The call runs only once the user confirms it. */
export class ConfirmNeeded extends Error {
  readonly request: ConfirmRequest

  constructor(request: ConfirmRequest) {
    super(`${request.tool} needs confirmation`)
    this.request = request
  }
}

/** One mint of an app's frame: its single-use address, and what names it when the page lets it go. */
export interface FrameTicket {
  url: string
  frame: string
}

export interface AppsApi {
  /** Throws `AppsOff` while the server runs none. */
  list: (signal?: AbortSignal) => Promise<AppSummary[]>
  /** A single-use address of the app's UI at `revision`. Throws `RevisionChanged`. */
  frameTicket: (app: string, revision: string, signal?: AbortSignal) => Promise<FrameTicket>
  /** Ends a frame the page no longer shows, so its address serves nothing more. */
  releaseFrame: (app: string, frame: string) => Promise<void>
  /** Throws `RevisionChanged` or `ConfirmNeeded`. A confirmation names the `approval` it answers. */
  call: (app: string, call: { revision: string; tool: string; input: unknown; confirm?: Confirmation; approval?: string }, signal?: AbortSignal) => Promise<CallOutcome>
}

export function appPath(app: string): string {
  return `${APPS_PATH}/${encodeURIComponent(app)}`
}

/** The conflict a 409 refusal describes, or the refusal itself. */
function conflict(refused: Refused): Error {
  if (refused.status !== CONFLICT) return refused
  let body: unknown
  try {
    body = JSON.parse(refused.message)
  } catch {
    return refused
  }
  const parsed = conflictSchema.safeParse(body)
  if (!parsed.success) return refused
  if (parsed.data.reason === REVISION_CHANGED) return new RevisionChanged(parsed.data.revision)
  const { reason: _, ...request } = parsed.data
  return new ConfirmNeeded(request)
}

export function appsApi(fetch: Fetch, storage: TokenStorage): AppsApi {
  const signed = signedIn(fetch, storage)
  async function send(path: string, init: RequestInit): Promise<unknown> {
    try {
      return await (await signed(path, init)).json()
    } catch (error) {
      if (error instanceof Refused) throw conflict(error)
      throw error
    }
  }
  return {
    list: async (signal) => {
      try {
        return listSchema.parse(await (await signed(APPS_PATH, { signal })).json()).apps
      } catch (error) {
        if (error instanceof Refused && error.status === APPS_OFF_STATUS) throw new AppsOff(error.message)
        throw error
      }
    },
    frameTicket: async (app, revision, signal) =>
      ticketSchema.parse(await send(`${appPath(app)}/versions/${encodeURIComponent(revision)}/frame-ticket`, { method: POST, signal })),
    releaseFrame: async (app, frame) => {
      await signed(`${appPath(app)}/frames/${encodeURIComponent(frame)}`, { method: DELETE })
    },
    call: async (app, call, signal) => callSchema.parse(await send(`${appPath(app)}/call`, { method: POST, headers: JSON_HEADERS, body: JSON.stringify(call), signal })),
  }
}
