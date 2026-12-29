import { z } from "zod"

import { signedIn, type Refused } from "@/lib/api"
import { blockedCallSchema, budgetSchema, periodSchema, refusalSchema, type BlockedCall, type LimitPart } from "@/spaces/refusal"
import type { Fetch, TokenStorage } from "@/store/shell"

const JSON_TYPE = "application/json"
export const SPACES_PATH = "/api/spaces"
export const SPACE_ITEMS_PATH = `${SPACES_PATH}/items`
export const SPACE_HISTORY_PATH = `${SPACES_PATH}/history`
export const SPACE_CHOICES_PATH = `${SPACES_PATH}/choices`
export const SPACE_ACCESS_PATH = `${SPACES_PATH}/access`

export type SpaceId = string
/** The outermost space, whose limits hold in every other one. */
export const ALL_SPACES: SpaceId = "spc_00000000000000000000000001"
/** The space of everything that was put in no other. */
export const GENERAL: SpaceId = "spc_00000000000000000000000002"

/** What a write answers when the spaces moved on from the revision it named. */
export const STALE = 412
/** What a write answers when its space is gone. */
export const GONE = 404

/** The modes a session can start in, the one that asks most first. */
export const MODES = ["ask", "auto", "yolo"] as const
const modeSchema = z.enum(MODES)
export type Mode = z.infer<typeof modeSchema>
/** What a space can hold, in the order the page shows it. */
export const ITEM_KINDS = ["project", "memory", "computer", "browser_profile", "agent", "topic", "app", "secret"] as const
const itemKindSchema = z.enum(ITEM_KINDS)
export type ItemKind = z.infer<typeof itemKindSchema>
const itemSetSchema = z.union([z.object({ only: z.array(z.string()) }), z.object({ except: z.array(z.string()) })])
export type ItemSet = z.infer<typeof itemSetSchema>

const MODEL_SETS = {
  chat: itemSetSchema.optional(),
  decisions: itemSetSchema.optional(),
  embeddings: itemSetSchema.optional(),
  images: itemSetSchema.optional(),
}
const LIMITS = {
  tools: itemSetSchema.optional(),
  /** Whether commands on this machine may only read. */
  read_only_commands: z.boolean().optional(),
  changes_only_in_projects: z.literal(true).optional(),
  blocked: z.array(blockedCallSchema).optional(),
  mcp_servers: itemSetSchema.optional(),
  skills: itemSetSchema.optional(),
  profiles: itemSetSchema.optional(),
  websites: itemSetSchema.optional(),
  connections: itemSetSchema.optional(),
  repositories: itemSetSchema.optional(),
  provider_accounts: itemSetSchema.optional(),
  models: z.looseObject(MODEL_SETS).optional(),
  effort: z.string().optional(),
  budget: budgetSchema.optional(),
}
/** Loose, as a change sends the whole document back, with the limits of a newer server that this page does not know. */
const limitsSchema = z.looseObject(LIMITS)
/** What one space limits. A part that is missing holds as the spaces around it say. */
export type Limits = z.infer<z.ZodObject<typeof LIMITS>>
const setPartSchema = z.enum([
  "tools", "mcp_servers", "skills", "profiles", "websites", "connections", "repositories", "provider_accounts",
  "models.chat", "models.decisions", "models.embeddings", "models.images",
])
/** A part of the limits that is a set of names, by its path in the document. */
export type SetPart = z.infer<typeof setPartSchema>

const amountSchema = z.object({ usd: z.number(), tokens: z.number() })
const spaceSchema = z.object({
  id: z.string(),
  parent: z.string().nullable(),
  name: z.string(),
  path: z.string(),
  depth: z.number(),
  limits: limitsSchema,
  default_mode: modeSchema.nullable(),
  paused: z.boolean(),
  /** The revision that last changed this space. */
  revision: z.number(),
  /** Whether all levels together allow the tool `shell` here. */
  shell: z.boolean(),
  /** Whether all levels together allow a tool that changes files on this machine. */
  writes: z.boolean(),
  /** What the space and every space in it spent in the period of its budget, or this month without one. */
  spent: amountSchema.extend({ per: periodSchema }),
  /** The same for today, this week and this month. */
  spent_in: z.object({ day: amountSchema, week: amountSchema, month: amountSchema }),
})
export type SpaceView = z.infer<typeof spaceSchema>

const spacesSchema = z.object({
  revision: z.number(),
  used: z.boolean(),
  /** The hub that decides over this machine's spaces, if one does. */
  managed_by: z.string().nullable(),
  /** Every space before those in it, siblings by name, General first. */
  spaces: z.array(spaceSchema),
})
export type SpacesView = z.infer<typeof spacesSchema>

const accessSchema = z.enum(["use", "read"])
export type Access = z.infer<typeof accessSchema>

const itemSchema = z.object({
  kind: itemKindSchema,
  item: z.string(),
  /** Empty for a computer of a linked machine, which only that machine can name. */
  name: z.string(),
  detail: z.string(),
  home: z.string(),
  shared: z.array(z.object({ space: z.string(), access: accessSchema })),
})
export type SpaceItem = z.infer<typeof itemSchema>
/** An item by its kind and the id a write names it by. */
export type ItemRef = Pick<SpaceItem, "kind" | "item">

const itemsSchema = z.object({ revision: z.number(), items: z.array(itemSchema) })
export type SpaceItems = z.infer<typeof itemsSchema>

const changeSchema = z.object({ change: z.number(), at_ms: z.number(), actor: z.string(), lines: z.array(z.string()), undo: z.boolean() })
export type SpaceChange = z.infer<typeof changeSchema>
const historySchema = z.object({ changes: z.array(changeSchema), more: z.boolean() })
export type SpaceHistory = z.infer<typeof historySchema>

const choicesSchema = z.object({
  /** The names of tools by module, the plain tools in the group without a name. */
  tools: z.array(z.object({ group: z.string(), names: z.array(z.string()) })),
  efforts: z.array(z.string()),
  /** The limits that leave commands to computers, null where this machine runs none. */
  computers_only: limitsSchema.nullable(),
})
export type SpaceChoices = z.infer<typeof choicesSchema>

const blockersSchema = z.record(z.string(), z.record(z.string(), z.string()))
/** The spaces that may not use a thing, each with the space whose limits block it there, for each thing blocked anywhere. */
export type Blockers = z.infer<typeof blockersSchema>

const sessionLinkSchema = z.object({ id: z.string(), title: z.string(), at: z.number() })
const activitySchema = z.object({
  /** What sessions of the space and of those in it used, the most used of a part first. */
  used: z.array(z.object({ part: setPartSchema, item: z.string(), sessions: z.number(), first: sessionLinkSchema })),
  /** What was refused and still would be, the newest first. `text` says it in a sentence. */
  blocked: z.array(z.object({ refusal: refusalSchema, text: z.string(), session: sessionLinkSchema })),
  commands: z.array(z.string()),
  /** The ids of the linked machines whose work is not counted. */
  nodes: z.array(z.string()),
  /** The tools to propose as the only ones, once the last sessions needed no new one. */
  offer: z.object({ tools: z.array(z.string()) }).nullable(),
})
export type SpaceActivity = z.infer<typeof activitySchema>

const writtenSchema = z.object({
  /** The revision after a save, or the one to save with after a preview. */
  revision: z.number(),
  /** The entry of the history, null after a preview and when there was nothing to write. */
  change: z.number().nullable(),
  space: z.string().nullable(),
  /** The entries that a space lost so that it allows something. */
  removed: z.array(z.string()),
  warnings: z.array(z.string()),
  affected: z.array(z.object({ session: z.string(), name: z.string(), space: z.string(), stops: z.boolean(), loses: z.array(z.string()) })),
  /** The linked machines that open no more sessions once spaces are in use. */
  machines: z.array(z.object({ node: z.string(), blocked: z.string() })),
})
export type Written = z.infer<typeof writtenSchema>
export type AffectedSession = Written["affected"][number]

export interface NewSpace {
  name: string
  parent: SpaceId
  projects?: string[]
  limits?: Limits
  preferences?: boolean
}

export interface SpacePatch {
  name?: string
  parent?: SpaceId
  /** Replaces the whole document. */
  limits?: Limits
  default_mode?: Mode | null
  paused?: boolean
}

/** One thing to allow again: an item of a list, a blocked call, or commands that only read where the shell is blocked. */
export type Allowance = { part: LimitPart; item: string } | { call: BlockedCall } | { read_only_commands: true }

export type AllowEdit = { kind: "allow"; id: SpaceId; allowance: Allowance }
export type BlockEdit = { kind: "block"; id: SpaceId; part: LimitPart; item: string }
/** An edit that allows or blocks one thing in a space. */
export type LimitEdit = AllowEdit | BlockEdit

/** One change of the spaces. A `hold` moves items into the space, shares them with it, or stops sharing them. */
export type SpaceEdit =
  | { kind: "create"; space: NewSpace }
  | { kind: "change"; id: SpaceId; patch: SpacePatch }
  | { kind: "delete"; id: SpaceId; into: SpaceId }
  | { kind: "hold"; id: SpaceId; items: ItemRef[]; access: "home" | Access | null }
  | LimitEdit
  | { kind: "undo"; change: number }

export interface SpacesClient {
  spaces: () => Promise<SpacesView>
  items: () => Promise<SpaceItems>
  /** The newest changes of `space`, or of all, that came before the change `before`. */
  history: (space: SpaceId | null, before: number | null) => Promise<SpaceHistory>
  choices: () => Promise<SpaceChoices>
  activity: (space: SpaceId) => Promise<SpaceActivity>
  /** Where the limits block any of `items`. */
  blockers: (part: LimitPart, items: string[]) => Promise<Blockers>
  /** Writes `edit` while the spaces are at `revision`, or only says what it would do as a preview. */
  write: (edit: SpaceEdit, at: { revision: number; preview: boolean }) => Promise<Written>
}

const spacePath = (id: SpaceId) => `${SPACES_PATH}/${encodeURIComponent(id)}`

/** `path` with the parts of `search` that are not null. */
function asked(path: string, search: Record<string, string | null>): string {
  const given = new URLSearchParams(Object.entries(search).filter((entry): entry is [string, string] => entry[1] !== null))
  return given.size === 0 ? path : `${path}?${given}`
}

function requestOf(edit: SpaceEdit): { method: string; path: string; into?: SpaceId; body?: unknown } {
  switch (edit.kind) {
    case "create":
      return { method: "POST", path: SPACES_PATH, body: edit.space }
    case "change":
      return { method: "PATCH", path: spacePath(edit.id), body: edit.patch }
    case "delete":
      return { method: "DELETE", path: spacePath(edit.id), into: edit.into }
    case "hold":
      return { method: "PUT", path: `${spacePath(edit.id)}/items`, body: { items: edit.items, access: edit.access } }
    case "allow":
      return { method: "POST", path: `${spacePath(edit.id)}/allow`, body: edit.allowance }
    case "block":
      return { method: "POST", path: `${spacePath(edit.id)}/block`, body: { part: edit.part, item: edit.item } }
    case "undo":
      return { method: "POST", path: `${SPACE_HISTORY_PATH}/${edit.change}/undo` }
  }
}

const refusedValueSchema = z.object({ field: z.string() })

/** The field of an edit whose value the server refused, or null when it refused for another reason. */
export function refusedField(error: Refused): string | null {
  return refusedValueSchema.safeParse(error.details).data?.field ?? null
}

export function spacesClient(fetch: Fetch, storage: TokenStorage): SpacesClient {
  const send = signedIn(fetch, storage)
  const read = async <T>(schema: z.ZodType<T>, path: string) => schema.parse(await (await send(path)).json())
  return {
    spaces: () => read(spacesSchema, SPACES_PATH),
    items: () => read(itemsSchema, SPACE_ITEMS_PATH),
    history: (space, before) => read(historySchema, asked(SPACE_HISTORY_PATH, { space, before: before === null ? null : String(before) })),
    choices: () => read(choicesSchema, SPACE_CHOICES_PATH),
    activity: (space) => read(activitySchema, `${spacePath(space)}/activity`),
    blockers: async (part, items) => {
      const answer = await send(SPACE_ACCESS_PATH, { method: "POST", headers: { "Content-Type": JSON_TYPE }, body: JSON.stringify({ part, items }) })
      return z.object({ blocked: blockersSchema }).parse(await answer.json()).blocked
    },
    write: async (edit, { revision, preview }) => {
      const { method, path, into = null, body } = requestOf(edit)
      const headers: Record<string, string> = { "If-Match": `"${revision}"` }
      if (body !== undefined) headers["Content-Type"] = JSON_TYPE
      const written = await send(asked(path, { into, preview: preview ? "true" : null }), { method, headers, body: body === undefined ? undefined : JSON.stringify(body) })
      return writtenSchema.parse(await written.json())
    },
  }
}
