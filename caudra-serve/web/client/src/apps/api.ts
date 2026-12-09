import { z } from "zod"

import { APP_NAME } from "@/apps/name"
import { Refused, signedIn } from "@/lib/api"
import type { Fetch, TokenStorage } from "@/store/shell"

export const APPS_PATH = "/api/apps"
const NOT_FOUND = 404
/** What a server answers while `experimental.apps` is off. */
const APPS_OFF_STATUS = NOT_FOUND
const CONFLICT = 409
const REVISION_CHANGED = "revision_changed"
const CONFIRM = "confirm"
const POST = "POST"
const DELETE = "DELETE"
const JSON_HEADERS = { "Content-Type": "application/json" }

const toolSchema = z.object({ name: z.string(), description: z.string(), read_only: z.boolean(), destructive: z.boolean() })
const runStatusSchema = z.enum(["started", "completed", "failed", "refused"])
const principalSchema = z.enum(["session", "device", "command_line", "trigger"])
const occurrenceStatusSchema = z.enum(["pending", "leased", "started", "completed", "failed", "refused", "skipped", "limited"])
const healthSchema = z.enum(["failing", "unknown", "needs_setup", "limited", "paused", "ok"])
/** Everything behind an app's health, the weightiest first. Unix milliseconds throughout. */
const reasonSchema = z.discriminatedUnion("kind", [
  z.object({ kind: z.literal("run_failed"), run: z.string(), tool: z.string(), status: runStatusSchema, error: z.string().nullable(), finished_at: z.number().nullable() }),
  z.object({ kind: z.literal("trigger_failed"), trigger: z.string(), status: occurrenceStatusSchema, detail: z.string().nullable(), at: z.number() }),
  z.object({ kind: z.literal("outcome_unknown"), run: z.string(), tool: z.string(), finished_at: z.number().nullable() }),
  z.object({ kind: z.literal("run_stalled"), run: z.string(), tool: z.string(), started_at: z.number() }),
  z.object({ kind: z.literal("unbound"), role: z.string(), service: z.string() }),
  z.object({ kind: z.literal("connection_gone"), role: z.string(), service: z.string(), connection: z.string(), label: z.string() }),
  z.object({ kind: z.literal("trigger_limited"), trigger: z.string(), at: z.number() }),
  z.object({ kind: z.literal("trigger_paused"), trigger: z.string(), since: z.number() }),
  z.object({ kind: z.literal("mcp_server_gone"), role: z.string(), server: z.string(), cause: z.enum(["removed", "disabled", "changed"]) }),
  z.object({
    kind: z.literal("mcp_unusable"),
    role: z.string(),
    server: z.string(),
    cause: z.enum(["sign_in", "refused", "start_failed", "tool_gone", "grant_changed", "config_unreadable"]),
  }),
  z.object({ kind: z.literal("decisions_unavailable"), cause: z.enum(["not_configured", "credential", "refused"]) }),
])
const runSummarySchema = z.object({
  run: z.string(),
  tool: z.string(),
  status: runStatusSchema,
  principal: principalSchema,
  started_at: z.number(),
  finished_at: z.number().nullable(),
})
const assessment = {
  health: healthSchema,
  reasons: z.array(reasonSchema),
  /** The newest run that finished. */
  last_run: runSummarySchema.nullable(),
  /** The newest run still started, while within its wall-time limit. */
  running: runSummarySchema.nullable(),
  /** When the health changes with nothing else happening: a run passes its wall-time limit, or a
   * trigger's limited window ends. */
  changes_at: z.number().nullable(),
}
const appSchema = z.object({
  name: z.string().regex(APP_NAME),
  description: z.string(),
  revision: z.string().min(1),
  ui: z.boolean(),
  tools: z.array(toolSchema),
  shadowed: z.boolean(),
  ...assessment,
  /** When the soonest schedule that is not paused fires next, unix milliseconds. */
  next_fire: z.number().nullable(),
  paused_triggers: z.number(),
})
const listSchema = z.object({ apps: z.array(appSchema) })
const occurrenceSchema = z.object({
  id: z.number(),
  key: z.string(),
  kind: z.enum(["schedule", "webhook", "commission"]),
  scheduled_for: z.number(),
  status: occurrenceStatusSchema,
  detail: z.string().nullable(),
  run: z.string().nullable(),
  started_at: z.number().nullable(),
  created_at: z.number(),
  updated_at: z.number(),
})
const triggerState = {
  name: z.string(),
  /** When a schedule fires next; null for a webhook or while paused. */
  next: z.number().nullable(),
  active_since: z.number(),
  paused_at: z.number().nullable(),
  /** Its newest occurrence that left the queue. */
  last: occurrenceSchema.nullable(),
}
const triggerSchema = z.discriminatedUnion("kind", [
  z.object({ kind: z.literal("schedule"), cron: z.string(), timezone: z.string().nullable(), ...triggerState }),
  z.object({ kind: z.literal("webhook"), secret: z.string(), scheme: z.string(), ...triggerState }),
])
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
const bindingSchema = connectionSchema.extend({
  granted_at: z.number(),
  /** `missing`: the connection or MCP server is no longer saved. `other_user`: it signs in as another
   * user than the one the role was granted for. `outdated`: granted for a revision whose roles differ.
   * `disabled`: the MCP server is disabled. `changed`: the MCP server's definition changed since the
   * role was granted it. `unknown`: the server could not read the saved connections or MCP config. */
  status: z.enum(["connected", "missing", "other_user", "outdated", "disabled", "changed", "unknown"]),
})
const revisionSchema = z.object({ revision: z.string(), published_at: z.number(), state_version: z.number(), active: z.boolean() })
const detailSchema = z.object({
  name: z.string(),
  description: z.string(),
  revision: z.string().min(1),
  /** When the revision became active, unix milliseconds. */
  activated_at: z.number(),
  ui: z.boolean(),
  shadowed: z.boolean(),
  ...assessment,
  tools: z.array(toolSchema),
  triggers: z.array(triggerSchema),
  /** Newest first. */
  revisions: z.array(revisionSchema),
  bindings: z.array(bindingSchema),
  state: z.object({ bytes: z.number(), limit: z.number() }),
})
const runSchema = z.object({
  run: z.string(),
  tool: z.string(),
  revision: z.string(),
  principal: principalSchema,
  principal_id: z.string().nullable(),
  /** The key of the trigger occurrence the run is for. */
  occurrence: z.string().nullable(),
  status: runStatusSchema,
  input_digest: z.string().nullable(),
  /** Its result's size and logs, or its error and logs, as the run recorded them. */
  outcome: z.unknown(),
  /** The requests, connection calls, sessions and notifications it made, without bodies. */
  effects: z.unknown(),
  started_at: z.number(),
  finished_at: z.number().nullable(),
})
const runsSchema = z.object({ runs: z.array(runSchema), next: z.string().nullable() })
const occurrencesSchema = z.object({ occurrences: z.array(occurrenceSchema), next: z.string().nullable() })
const rollbackRefusalSchema = z.discriminatedUnion("reason", [
  z.object({ reason: z.literal(REVISION_CHANGED), revision: z.string() }),
  z.object({
    reason: z.literal(CONFIRM),
    revision: z.string(),
    active: z.string(),
    /** What the target reaches that the active revision could not, one line each. */
    context: z.string(),
    connections: z.array(connectionSchema),
    approval: z.string().min(1),
  }),
  z.object({ reason: z.enum(["state_version", "unbindable", "denied"]), message: z.string() }),
])
const rolledBackSchema = z.object({ revision: z.string(), previous: z.string().nullable() })
const sourceFileSchema = z.object({
  path: z.string(),
  bytes: z.number(),
  /** The content's id, the same for two files exactly when their content is, which tells two revisions' files apart
   * without their text. */
  id: z.string(),
  /** Null when `omitted` says why: `too_large` for a file past the per-file limit, `over_budget` for one after files
   * that filled the answer's limit. */
  text: z.string().nullable(),
  omitted: z.enum(["binary", "too_large", "over_budget"]).nullable(),
})
const sourceSchema = z.object({ revision: z.string(), files: z.array(sourceFileSchema) })
const sessionUserSchema = z.object({ session_id: z.string(), last_used_ms: z.number(), via: z.enum(["run", "checkout", "publish"]) })
const sessionUsersSchema = z.array(sessionUserSchema)

export type AppTool = z.infer<typeof toolSchema>
export type AppSummary = z.infer<typeof appSchema>
export type AppHealth = z.infer<typeof healthSchema>
export type HealthReason = z.infer<typeof reasonSchema>
export type RunStatus = z.infer<typeof runStatusSchema>
export type RunPrincipal = z.infer<typeof principalSchema>
export type RunSummary = z.infer<typeof runSummarySchema>
export type AppDetail = z.infer<typeof detailSchema>
export type AppTrigger = z.infer<typeof triggerSchema>
export type AppBinding = z.infer<typeof bindingSchema>
export type AppRevision = z.infer<typeof revisionSchema>
export type AppRun = z.infer<typeof runSchema>
export type SourceFile = z.infer<typeof sourceFileSchema>
/** Every file of one revision, in path byte order. */
export type AppSource = z.infer<typeof sourceSchema>
export type Occurrence = z.infer<typeof occurrenceSchema>
/** A session that called the app's tools, checked it out or published it, by what it did last. */
export type AppSessionUser = z.infer<typeof sessionUserSchema>
export type OccurrenceStatus = z.infer<typeof occurrenceStatusSchema>
/** A page of a list, newest first, and what continues it while the page came back full. */
export interface Paged<T, C> {
  items: T[]
  next: C | null
}
/** A rollback that waits for the user, as the server describes it. */
export type RollbackConfirmRequest = Omit<Extract<z.infer<typeof rollbackRefusalSchema>, { reason: typeof CONFIRM }>, "reason">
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

/** The server holds no app of this name, or it was uninstalled. */
export class NoApp extends Error {}

/** The rollback reaches what the active revision could not, and runs only once the user confirms it. */
export class RollbackConfirmNeeded extends Error {
  readonly request: RollbackConfirmRequest

  constructor(request: RollbackConfirmRequest) {
    super(`Rolling back to ${request.revision} needs confirmation`)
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
  /** Throws `NoApp`. */
  detail: (app: string, signal?: AbortSignal) => Promise<AppDetail>
  runs: (app: string, before?: string, signal?: AbortSignal) => Promise<Paged<AppRun, string>>
  run: (app: string, run: string, signal?: AbortSignal) => Promise<AppRun>
  occurrences: (app: string, trigger: string, before?: string, signal?: AbortSignal) => Promise<Paged<Occurrence, string>>
  /** Settles a run left started past its wall-time limit as failed, its outcome unknown, so it no
   * longer holds the app's health. */
  dismissRun: (app: string, run: string) => Promise<void>
  /** Pauses or resumes `trigger`, or every trigger of the active revision without one. */
  setPaused: (app: string, paused: boolean, trigger?: string) => Promise<void>
  /** Makes `revision` active again while `expected` still is. Throws `RevisionChanged`, `RollbackConfirmNeeded`,
   * or a `Refused` whose message says why. */
  rollback: (app: string, request: { revision: string; expected: string; approval?: string }) => Promise<{ revision: string }>
  /** Uninstalls the app while `revision` is still active. Throws `RevisionChanged`. */
  uninstall: (app: string, revision: string) => Promise<void>
  /** Every file of `revision`, which must be in the app's history. */
  source: (app: string, revision: string) => Promise<AppSource>
  /** The sessions that used the app, the one that did last first. */
  sessionUsers: (app: string, signal?: AbortSignal) => Promise<AppSessionUser[]>
}

export function appPath(app: string): string {
  return `${APPS_PATH}/${encodeURIComponent(app)}`
}

function triggersPath(app: string): string {
  return `${appPath(app)}/triggers`
}

/** `params` that are set, as a query string. */
function query(params: Record<string, string | number | undefined>): string {
  const set = Object.entries(params).filter((entry): entry is [string, string | number] => entry[1] !== undefined)
  return set.length === 0 ? "" : `?${new URLSearchParams(set.map(([key, value]) => [key, String(value)]))}`
}

function body(refused: Refused): unknown {
  try {
    return JSON.parse(refused.message)
  } catch {
    return undefined
  }
}

/** Why a rollback did not run, from the refusal its server answered. */
function rollbackRefusal(refused: Refused): Error {
  const parsed = rollbackRefusalSchema.safeParse(body(refused))
  if (!parsed.success) return refused
  const refusal = parsed.data
  switch (refusal.reason) {
    case REVISION_CHANGED:
      return new RevisionChanged(refusal.revision)
    case CONFIRM: {
      const { reason: _, ...request } = refusal
      return new RollbackConfirmNeeded(request)
    }
    default:
      return new Refused(refusal.message.trim(), refused.status, refusal)
  }
}

/** The conflict a 409 refusal describes, or the refusal itself. */
function conflict(refused: Refused): Error {
  if (refused.status !== CONFLICT) return refused
  const parsed = conflictSchema.safeParse(body(refused))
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
    detail: async (app, signal) => {
      try {
        return detailSchema.parse(await (await signed(appPath(app), { signal })).json())
      } catch (error) {
        if (error instanceof Refused && error.status === NOT_FOUND) throw new NoApp(error.message)
        throw error
      }
    },
    runs: async (app, before, signal) => {
      const page = runsSchema.parse(await send(`${appPath(app)}/runs${query({ before })}`, { signal }))
      return { items: page.runs, next: page.next }
    },
    run: async (app, run, signal) => runSchema.parse(await send(`${appPath(app)}/runs/${encodeURIComponent(run)}`, { signal })),
    occurrences: async (app, trigger, before, signal) => {
      const page = occurrencesSchema.parse(await send(`${triggersPath(app)}/${encodeURIComponent(trigger)}/occurrences${query({ before })}`, { signal }))
      return { items: page.occurrences, next: page.next }
    },
    dismissRun: async (app, run) => {
      await signed(`${appPath(app)}/runs/${encodeURIComponent(run)}/dismiss`, { method: POST })
    },
    setPaused: async (app, paused, trigger) => {
      const at = trigger === undefined ? triggersPath(app) : `${triggersPath(app)}/${encodeURIComponent(trigger)}`
      await send(`${at}/${paused ? "pause" : "resume"}`, { method: POST })
    },
    rollback: async (app, request) => {
      try {
        const answer = await signed(`${appPath(app)}/rollback`, { method: POST, headers: JSON_HEADERS, body: JSON.stringify(request) })
        return rolledBackSchema.parse(await answer.json())
      } catch (error) {
        if (error instanceof Refused) throw rollbackRefusal(error)
        throw error
      }
    },
    uninstall: async (app, revision) => {
      try {
        await signed(`${appPath(app)}${query({ revision })}`, { method: DELETE })
      } catch (error) {
        if (error instanceof Refused) throw conflict(error)
        throw error
      }
    },
    source: async (app, revision) => sourceSchema.parse(await send(`${appPath(app)}/revisions/${encodeURIComponent(revision)}/source`, {})),
    sessionUsers: async (app, signal) => sessionUsersSchema.parse(await send(`${appPath(app)}/sessions`, { signal })),
  }
}
