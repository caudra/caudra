import { z } from "zod"

import { computerSchema, computersPath, progressSchema, type Computer, type DisposableRequest } from "@/computers/api"
import { signedIn } from "@/lib/api"
import { SELF_NODE, type NodeId } from "@/lib/node"
import type { Fetch, TokenStorage } from "@/store/shell"

const POST = "POST"
const JSON_HEADERS = { "Content-Type": "application/json" }
/** The protocol this page speaks: `PROTOCOL` in `caudra-serve/src/computers/nodes.rs`. */
export const NODE_PROTOCOL = 1

const digestSchema = z.array(z.number())
const amountsSchema = z.object({ tokens: z.number(), cost_micros: z.number() })
const quotaSchema = z.object({ maximum: amountsSchema, attempts: z.number(), concurrent: z.number() })
const retentionSchema = z.enum(["hub", "guest_only"])
const initiationSchema = z.enum(["guest", "hub"])
const selectionSchema = z.object({ model: z.string(), account: z.string(), output_cap: z.number() })
const accessSchema = z.object({
  initiation: initiationSchema,
  retention: retentionSchema,
  models: z.array(selectionSchema),
  daily: quotaSchema,
  parent: quotaSchema,
})
/** Sent back unread, so the hub can tell whether anything changed since the page asked. */
const reviewSchema = z.record(z.string(), z.unknown())
const buildsSchema = z.object({
  version: z.string(),
  revision: z.string(),
  /** The digests of the verified archives on the machine that hold the needed build, newest first. */
  archives: z.array(digestSchema),
  url: z.string(),
  download: z.discriminatedUnion("state", [
    z.object({ state: z.literal("idle") }),
    z.object({ state: z.literal("downloading"), progress: progressSchema }),
    z.object({ state: z.literal("failed"), error: z.string() }),
  ]),
})
const choiceSchema = z.object({
  model: z.string(),
  account: z.string(),
  max_output: z.number(),
  output_cap: z.number(),
  /** The most one request may use at `output_cap`. */
  maximum: amountsSchema,
})
const fundingSchema = z.object({
  review: reviewSchema,
  access: accessSchema.nullable(),
  default_initiation: initiationSchema,
  default_retention: retentionSchema,
})

const turnEndSchema = z.discriminatedUnion("type", [
  z.object({ type: z.enum(["end_turn", "max_tokens", "max_turns", "cancelled", "refusal"]) }),
  z.object({ type: z.literal("failed"), message: z.string() }),
])
const turnStatusSchema = z.discriminatedUnion("state", [
  z.object({ state: z.literal("running") }),
  z.object({ state: z.literal("ended"), end: turnEndSchema, failure: z.object({ kind: z.string(), reason: z.string().nullish() }).nullable() }),
  z.object({ state: z.literal("refused"), reason: z.string() }),
  z.object({ state: z.literal("funding_changed") }),
  z.object({ state: z.literal("interrupted") }),
])
const askSchema = z.object({ id: z.string(), tool: z.string(), scopes: z.array(z.string()), input: z.string(), cut: z.boolean() })
const turnEventSchema = z.discriminatedUnion("type", [
  z.object({ type: z.literal("text"), text: z.string() }),
  z.object({ type: z.literal("tool_started"), id: z.string(), name: z.string() }),
  z.object({ type: z.literal("tool_finished"), id: z.string(), name: z.string(), failed: z.boolean() }),
  z.object({ type: z.literal("asked"), ask: askSchema }),
  z.object({ type: z.literal("settled"), id: z.string() }),
  z.object({ type: z.literal("compacting") }),
  z.object({ type: z.literal("truncated") }),
])
const turnSchema = z.object({
  turn: z.object({ host: z.string(), id: z.string(), session: z.string() }),
  /** Tells apart the turns of one session. */
  started_ms: z.number(),
  status: turnStatusSchema,
  events: z.array(turnEventSchema),
  next: z.number(),
  revision: z.number(),
  /** The calls that wait for the owner. */
  asks: z.array(askSchema),
})

const contentSchema = z.union([
  z.object({ user: z.object({ text: z.string() }) }),
  z.object({ assistant: z.object({ text: z.string(), summary: z.boolean() }) }),
  z.object({ reasoning: z.object({ text: z.string() }) }),
  z.object({ tool_call: z.object({ call_id: z.string(), name: z.string() }) }),
  z.object({ tool_result: z.object({ call_id: z.string(), text: z.string(), is_error: z.boolean() }) }),
])
const itemSchema = z.object({
  id: z.string(),
  supersedes: z.string().nullable(),
  subagent: z.string().nullable(),
  /** Whether part of it stayed in the computer. */
  partial: z.boolean(),
  content: contentSchema,
})
const entrySchema = z.object({
  enrollment: z.number(),
  session: z.string(),
  title: z.string(),
  model: z.string(),
  /** In seconds since 1970, as is the next. */
  created_at: z.number(),
  updated_at: z.number(),
  turns: z.number(),
  /** The computer may hold newer messages. */
  incomplete: z.boolean(),
})
const listSchema = z.object({ state: z.literal("list"), sessions: z.array(entrySchema), answering: z.array(z.string()) })
const transcriptSchema = z.object({
  state: z.literal("transcript"),
  title: z.string(),
  model: z.string(),
  created_at: z.number(),
  updated_at: z.number(),
  incomplete: z.boolean(),
  /** Another one between two pages means the reader starts over. */
  revision: z.number(),
  items: z.array(itemSchema),
  next: z.number().nullable(),
})

/** What every status answer also tells: the hub's own ID, the build chosen for the computer, and whether the last
 * restart of its node was never confirmed. */
const statusBase = { hub: z.string(), archive_sha256: digestSchema.optional(), repair: z.boolean().default(false) }
const statusSchema = z.discriminatedUnion("state", [
  z.object({ state: z.literal("disabled"), ...statusBase }),
  z.object({ state: z.literal("unconfirmed"), enrollment: z.number(), ...statusBase }),
  z.object({ state: z.literal("registered"), enrollment: z.number(), ...statusBase }),
  z.object({ state: z.literal("disconnected"), enrollment: z.number(), ...statusBase }),
  z.object({ state: z.literal("expired"), enrollment: z.number(), ...statusBase }),
  z.object({ state: z.literal("connected"), enrollment: z.number(), boot: z.number(), ...statusBase }),
])

export type NodeStatus = z.infer<typeof statusSchema>
export type NodeBuilds = z.infer<typeof buildsSchema>
export type ModelChoice = z.infer<typeof choiceSchema>
export type ModelAccess = z.infer<typeof accessSchema>
export type AccessQuota = z.infer<typeof quotaSchema>
export type Retention = z.infer<typeof retentionSchema>
export type Initiation = z.infer<typeof initiationSchema>
export type FundingView = z.infer<typeof fundingSchema>
export type FundingReview = z.infer<typeof reviewSchema>
export type TurnView = z.infer<typeof turnSchema>
export type TurnStatus = z.infer<typeof turnStatusSchema>
export type TurnEvent = z.infer<typeof turnEventSchema>
export type TurnAsk = z.infer<typeof askSchema>
export type ApprovalAnswer = "allow" | "allow_turn" | "deny"
export type SessionAccess = "read_only" | "ask"
export type SessionEntry = z.infer<typeof entrySchema>
export type SessionItem = z.infer<typeof itemSchema>
export type SessionList = Omit<z.infer<typeof listSchema>, "state">
export type TranscriptPage = Omit<z.infer<typeof transcriptSchema>, "state">

/** The machine that runs a computer. `host` is its ID on the wire, which for the hub's own computers is the hub's. */
export interface ComputerPlace {
  node: NodeId
  host: string
}

/** The computer as the page saw it, which the hub checks before it changes anything. */
export type SeenComputer = Pick<Computer, "id" | "name"> & { boot: number; revision: number }

export interface SessionTarget {
  host: string
  id: string
  enrollment: number
  boot: number
}

export interface SessionStart {
  directory: string
  model: string
  account: string
  retention: Retention
  access: SessionAccess
  /** The computer's own MCP servers this turn may use. */
  servers: string[]
  prompt: string
}

export type SessionContinue = Pick<SessionStart, "model" | "account" | "access" | "servers" | "prompt">

export interface ComputerNodeApi {
  status: (node: NodeId, id: string) => Promise<NodeStatus>
  /** Which verified builds `node` has. `download` is the owner's consent to fetch the published one there. */
  builds: (node: NodeId, download: boolean) => Promise<NodeBuilds>
  models: () => Promise<ModelChoice[]>
  enable: (node: NodeId, computer: SeenComputer, archive: number[]) => Promise<void>
  /** Starts a disposable computer of the hub's own machine that has Caudra from its first boot. */
  launch: (request: DisposableRequest, archive: number[]) => Promise<Computer>
  /** Chooses build `archive`: at once in a running computer, else at its next start. */
  update: (node: NodeId, computer: SeenComputer, enrollment: number, archive: number[], running: boolean) => Promise<void>
  disable: (node: NodeId, id: string, enrollment: number) => Promise<void>
  funding: (host: string, id: string, enrollment: number) => Promise<FundingView>
  /** Allows what `access` says, or no model requests at all when null. */
  setFunding: (review: FundingReview, access: ModelAccess | null) => Promise<FundingView>
  /** The names of the MCP servers set up in the computer. */
  servers: (target: SessionTarget) => Promise<string[]>
  start: (target: SessionTarget, start: SessionStart) => Promise<TurnView>
  resume: (target: SessionTarget, session: string, next: SessionContinue) => Promise<TurnView>
  /** The turn once it changed past revision `seen` or ended, with the events past `after`. Once another turn runs in
   * the session than the one that began at `started`, that one at once and from its start. */
  watch: (host: string, id: string, session: string, started: number | null, seen: number, after: number) => Promise<TurnView>
  answer: (host: string, id: string, session: string, ask: string, answer: ApprovalAnswer) => Promise<TurnView>
  cancel: (host: string, id: string, session: string) => Promise<TurnView>
  sessions: (host: string, id: string, before: string | null) => Promise<SessionList>
  transcript: (host: string, id: string, enrollment: number, session: string, after: number) => Promise<TranscriptPage>
  /** Deletes the hub's copy. The computer keeps the session and stops sending it. */
  forget: (host: string, id: string, enrollment: number, session: string) => Promise<void>
}

/** Leaves out an empty pick, which an older hub does not know. */
const withServers = <T extends { servers: string[] }>({ servers, ...turn }: T) => ({ ...turn, ...(servers.length > 0 && { servers }) })

export function computerNodePath(): string {
  return `${computersPath(SELF_NODE)}/_node`
}

/** The hub's route for Caudra inside computers, its own and those of linked machines, as the signed-in browser. */
export function computerNodeApi(fetch: Fetch, storage: TokenStorage): ComputerNodeApi {
  const signed = signedIn(fetch, storage)
  const send = async (action: string, body: object = {}): Promise<unknown> =>
    (await signed(computerNodePath(), { method: POST, headers: JSON_HEADERS, body: JSON.stringify({ protocol: NODE_PROTOCOL, action, ...body }) })).json()
  const remote = (action: string, body: object) => send("remote", { request: { action, ...body } })
  const funding = async (action: string, body: object) => z.object({ view: fundingSchema }).parse(await send("funding", { request: { action, ...body } })).view
  const session = async (action: string, body: object) => z.object({ view: turnSchema }).parse(await send("session", { request: { action, ...body } })).view
  const archive = async (action: string, body: object) => z.object({ view: z.unknown() }).parse(await send("archive", { request: { action, ...body } })).view
  return {
    status: async (node, id) => statusSchema.parse(await (node === SELF_NODE ? send("status", { id }) : remote("status", { host: node, id }))),
    builds: async (node, download) => z.object({ view: buildsSchema }).parse(await send("builds", { host: node === SELF_NODE ? null : node, download })).view,
    models: async () => z.object({ choices: z.array(choiceSchema) }).parse(await send("models")).choices,
    enable: async (node, { id, name, boot, revision }, archive_sha256) => {
      if (node === SELF_NODE) {
        await send("enable", { id, name, boot, revision, archive_sha256 })
        return
      }
      const { review } = z.object({ review: reviewSchema }).parse(await remote("review", { host: node, id, name, archive_sha256 }))
      await remote("enable", { review })
    },
    launch: async (request, archive_sha256) => z.object({ computer: computerSchema }).parse(await send("launch", { request, archive_sha256 })).computer,
    update: async (node, { id, name, boot, revision }, enrollment, archive_sha256, running) => {
      const action = running ? "restart" : "stage"
      if (node === SELF_NODE) await send(action, { id, enrollment, archive_sha256, ...(running && { boot, revision }) })
      else await remote(action, { host: node, id, name, archive_sha256, expected: { enrollment, boot, revision } })
    },
    disable: async (node, id, enrollment) => {
      if (node === SELF_NODE) await send("disable", { id, enrollment })
      else await remote("disable", { host: node, id, enrollment })
    },
    funding: (host, id, enrollment) => funding("inspect", { host, id, enrollment }),
    setFunding: (review, access) => (access === null ? funding("disable", { review }) : funding("set", { review, access })),
    servers: async (target) => z.object({ names: z.array(z.string()) }).parse(await send("servers", { target })).names,
    start: (target, start) => session("start", { target, ...withServers(start) }),
    resume: (target, id, next) => session("continue", { target, session: id, ...withServers(next) }),
    watch: (host, id, key, started_ms, seen, after) => session("watch", { turn: { host, id, session: key }, started_ms, seen, after }),
    answer: (host, id, key, ask, answer) => session("answer", { turn: { host, id, session: key }, approval: { id: ask, answer } }),
    cancel: (host, id, key) => session("cancel", { turn: { host, id, session: key } }),
    sessions: async (host, id, before) => listSchema.parse(await archive("list", { host, id, before })),
    transcript: async (host, id, enrollment, key, after) => transcriptSchema.parse(await archive("read", { host, id, enrollment, session: key, after })),
    forget: async (host, id, enrollment, key) => {
      await archive("delete", { host, id, enrollment, session: key })
    },
  }
}
