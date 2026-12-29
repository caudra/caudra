import { PERMISSIONS_OPTION } from "@/acp/wire"
import { HUB_PREFIX } from "@/library/api"
import type { LinkedNode } from "@/nodes/api"
import { needsUser, sessionAttention } from "@/sessions/organization"
import { ALL_SPACES, GENERAL, MODES, type Access, type Allowance, type ItemKind, type ItemRef, type ItemSet, type Limits, type Mode, type SetPart, type SpaceId, type SpaceItem, type SpacesView, type SpaceView } from "@/spaces/api"
import type { BlockedCall, Budget, LevelOwner, LimitPart, Refusal } from "@/spaces/refusal"
import type { AppState } from "@/store"

/** The tool that runs commands on this machine. */
export const SHELL = "shell"
/** The pattern that holds for every name. */
const EVERYTHING = "*"
/** The mode of a chat that asks before it uses a tool. */
const ASKS: Mode = "ask"
const MODEL_PARTS = { "models.chat": "chat", "models.decisions": "decisions", "models.embeddings": "embeddings", "models.images": "images" } as const
type ModelPart = keyof typeof MODEL_PARTS
/** The parts whose names the server reads in upper and lower case alike. */
const ANY_CASE: ReadonlySet<string> = new Set([...Object.keys(MODEL_PARTS), "repositories"])
/** What may stand around a name that an entry holds for: a copy from the hub starts with its prefix, and a tool holds for all below it. */
const AROUND: Partial<Record<SetPart, [before: string, after: string]>> = { skills: [`(${HUB_PREFIX})?`, ""], profiles: [`(${HUB_PREFIX})?`, ""], tools: ["", "([:.].*)?"] }
/** What parts a tool from the names below it. */
const BELOW = /[:.]/g
/** What a pattern takes for more than itself, but for `*`. */
const SIGNS = /[\\^$.|?+()[\]{}]/g

/** Which commands agents may run on this machine, and the calls that are blocked besides. */
export interface Commands {
  runs: "all" | "read_only" | "none"
  blocked: BlockedCall[]
}

export interface PartValues extends Record<SetPart, ItemSet> {
  commands: Commands
  changes_only_in_projects: true
  effort: string
  budget: Budget
}
/** One part of the limits of a space, by its path in the document. Only `commands` stands for several of them. */
export type Part = keyof PartValues
/** What a change says of a part: the whole of it, but of the commands only what it changes. */
export type PartChange<P extends Part> = P extends "commands" ? Partial<Commands> : PartValues[P]

/** Every part, in the groups and the order the page shows them. */
export const PART_GROUPS: { title: string; parts: Part[] }[] = [
  { title: "Tools and commands", parts: ["tools", "commands", "changes_only_in_projects", "mcp_servers", "skills", "profiles"] },
  { title: "Websites and services", parts: ["websites", "connections", "repositories"] },
  { title: "Models", parts: ["models.chat", "models.decisions", "models.embeddings", "models.images", "provider_accounts", "effort"] },
  { title: "Budget", parts: ["budget"] },
]
export const PARTS: Part[] = PART_GROUPS.flatMap(({ parts }) => parts)

const isModelPart = (part: Part): part is ModelPart => Object.hasOwn(MODEL_PARTS, part)

const blocksShell = (tools: ItemSet): boolean => namesIn(tools).some((name) => covering("tools", name)(SHELL)) !== "only" in tools

const NO_LIMIT_ON_COMMANDS: Commands = { runs: "all", blocked: [] }

/** The three limits that decide about commands, as one part: the tool that runs them, whether they may only read, and the
 * calls that are blocked one by one. */
function commandsOf({ tools, read_only_commands, blocked = [] }: Limits): Commands | undefined {
  const runs = tools && blocksShell(tools) ? "none" : read_only_commands ? "read_only" : "all"
  return runs === "all" && blocked.length === 0 ? undefined : { runs, blocked }
}

/** `tools` with the shell allowed or blocked, and the other tools as they are. */
function withShell(tools: ItemSet | undefined, allowed: boolean): ItemSet | undefined {
  if (allowed !== (tools !== undefined && blocksShell(tools))) return tools
  const listed = tools === undefined ? [] : namesIn(tools)
  // An empty list of the other kind says the same as one with `*`, and takes the shell as its one exception.
  const all = listed.includes(EVERYTHING)
  const names = all ? [] : listed
  const only = tools !== undefined && "only" in tools !== all
  const next = only === allowed ? withNames("tools", names, [SHELL]) : withoutNames("tools", names, [SHELL], [])
  if (only) return { only: next }
  return next.length === 0 ? undefined : { except: next }
}

/** The patterns of `tools` that go once commands run as `runs` says, although they hold for other tools than the shell too. */
export function patternsLost({ tools }: Limits, runs: Commands["runs"]): string[] {
  if (tools === undefined || blocksShell(tools) === (runs === "none") || namesIn(tools).includes(EVERYTHING)) return []
  return namesIn(tools).filter((name) => name !== SHELL && covering("tools", name)(SHELL))
}

function withCommands(limits: Limits, change: Partial<Commands>): Limits {
  const { runs, blocked } = { ...NO_LIMIT_ON_COMMANDS, ...commandsOf(limits), ...change }
  return {
    ...limits,
    tools: withShell(limits.tools, runs !== "none"),
    read_only_commands: runs === "read_only" || undefined,
    blocked: blocked.length === 0 ? undefined : blocked,
  }
}

/** What `limits` say of `part` themselves, or undefined when they leave it to the spaces around. */
export function partOf<P extends Part>(limits: Limits, part: P): PartValues[P] | undefined {
  const value = part === "commands" ? commandsOf(limits) : isModelPart(part) ? limits.models?.[MODEL_PARTS[part]] : limits[part as Exclude<Part, ModelPart | "commands">]
  return value as PartValues[P] | undefined
}

/** `limits` with `value` as their `part`, or without that part when `value` is undefined. */
export function withPart<P extends Part>(limits: Limits, part: P, value: PartChange<P> | undefined): Limits {
  if (part === "commands") return withCommands(limits, (value as Partial<Commands> | undefined) ?? NO_LIMIT_ON_COMMANDS)
  return isModelPart(part) ? { ...limits, models: { ...limits.models, [MODEL_PARTS[part]]: value } } : { ...limits, [part]: value }
}

/** The names in `set`, which it either allows alone or blocks. */
export const namesIn = (set: ItemSet): string[] => ("only" in set ? set.only : set.except)

/** `site` the way a link spells it. */
const hostOf = (site: string) => (URL.canParse(`https://${site}`) ? new URL(`https://${site}`).hostname.replace(/\.$/, "") : site)

/** Tells which items the entry `name` of `part` holds for, as the server reads it. Of the signs of a pattern it knows only
 * `*`, and of a model only the name in the list. */
export function covering(part: SetPart, name: string): (item: string) => boolean {
  if (part === "websites") {
    const host = `.${hostOf(name)}`
    return (item) => `.${hostOf(item)}`.endsWith(host)
  }
  const [before, after] = AROUND[part] ?? ["", ""]
  const covered = new RegExp(`^${before}${name.replace(SIGNS, "\\$&").replaceAll("*", ".*")}${after}$`, ANY_CASE.has(part) ? "i" : "")
  return (item) => covered.test(item)
}

/** `names` and each of `items` that none of them covers, without the names one of `items` covers. */
export function withNames(part: SetPart, names: string[], items: string[]): string[] {
  const held = new Map(names.map((name) => [name, covering(part, name)]))
  for (const item of items) {
    if ([...held.values()].some((covers) => covers(item))) continue
    const covers = covering(part, item)
    for (const name of held.keys()) if (covers(name)) held.delete(name)
    held.set(item, covers)
  }
  return [...held.keys()].toSorted()
}

/** `names` without `items`. A name that holds for one of them and for more gives way to what else of `known` it holds for. */
export function withoutNames(part: SetPart, names: string[], items: string[], known: string[]): string[] {
  const gone = items.map((item) => covering(part, item))
  const goes = (name: string) => gone.some((holds) => holds(name)) || items.some(covering(part, name))
  const cut = names.filter(goes).map((name) => covering(part, name))
  const left = known.filter((name) => cut.some((holds) => holds(name)) && !goes(name))
  return withNames(part, names.filter((name) => !goes(name)), left)
}

/** Every one of `items` and `wholes` that `names` hold for, with the entry that alone can give it up. That is undefined for
 * one with an entry of its own, and for one held by the name of its group in `wholes`, which gives way to the names of the
 * others. The tools of a server or an app are no such names, so one of them can only go with its server or app. */
export function heldBy(part: SetPart, names: string[], items: string[], wholes: string[]): Map<string, string | undefined> {
  const entries = names.map((name) => ({ name, covers: covering(part, name), whole: wholes.includes(name) }))
  const listed = new Set(part === "tools" ? items.filter((item) => !wholes.includes(item)) : [])
  const around = (tool: string) => [...tool.matchAll(BELOW)].map(({ index }) => tool.slice(0, index)).find((start) => listed.has(start))
  return new Map([...items, ...wholes].flatMap((id) => {
    const by = entries.filter(({ covers }) => covers(id))
    const wider = by.find(({ name, whole }) => name !== id && !whole && !covering(part, id)(name))?.name
    return by.length > 0 ? [[id, wider ?? (by.some(({ whole }) => whole) ? around(id) : undefined)] as const] : []
  }))
}

export function spaceOf(view: SpacesView, id: SpaceId): SpaceView | undefined {
  return view.spaces.find((space) => space.id === id)
}

/** Whether `id` names one of the two spaces that always exist, which nobody renames, moves or deletes. */
export const isFixed = (id: SpaceId) => id === ALL_SPACES || id === GENERAL

/** Whether there is a space besides General, so people have spaces to choose between. */
export const divided = (view: SpacesView) => view.spaces.some(({ id }) => !isFixed(id))

/** The spaces around `id`, the outermost first. */
export function ancestors(view: SpacesView, id: SpaceId): SpaceView[] {
  const parent = spaceOf(view, id)?.parent
  const around = parent ? spaceOf(view, parent) : undefined
  return around ? [...ancestors(view, around.id), around] : []
}

/** `id` and every space in it. */
export function within(view: SpacesView, id: SpaceId): ReadonlySet<SpaceId> {
  const held = new Set([id])
  for (const space of view.spaces) if (space.parent !== null && held.has(space.parent)) held.add(space.id)
  return held
}

/** Each space around `id` that sets `part`, with its value, the outermost first. */
export function inherited<P extends Part>(view: SpacesView, id: SpaceId, part: P): { space: SpaceView; value: PartValues[P] }[] {
  return ancestors(view, id).flatMap((space) => {
    const value = partOf(space.limits, part)
    return value === undefined ? [] : [{ space, value }]
  })
}

/** Which commands may run in the space `id`, by its own limits and those of the spaces around it. */
export function commandsIn(view: SpacesView, id: SpaceId): Commands["runs"] {
  const own = spaceOf(view, id)
  if (!own?.shell) return "none"
  return [own, ...ancestors(view, id)].some(({ limits }) => limits.read_only_commands) ? "read_only" : "all"
}

/** The space whose pause holds `id`: itself, or the innermost one around it. */
export function pausedBy(view: SpacesView, id: SpaceId): SpaceView | null {
  const own = spaceOf(view, id)
  return own?.paused ? own : (ancestors(view, id).findLast((space) => space.paused) ?? null)
}

/** The mode that `machine` starts the sessions of `space` in at most, null when that is no lower than the space says. */
export function modeCap({ default_mode }: SpaceView, machine: LinkedNode): Mode | null {
  if (default_mode === null) return null
  const below = MODES.slice(0, MODES.indexOf(default_mode))
  return below.find((mode) => machine.instances.some(({ policy }) => policy.max_permission_mode === mode)) ?? null
}

const REFUSED_PARTS = {
  tool: "tools", website: "websites", provider_account: "provider_accounts", profile: "profiles", skill: "skills", mcp_server: "mcp_servers", connection: "connections", repository: "repositories",
} as const
const REFUSED_MODELS = { chat: "models.chat", decision: "models.decisions", embedding: "models.embeddings", image: "models.images" } as const

/** The part of an access check, by its path in the limits document. */
export const ACCESS_PARTS = Object.fromEntries<LimitPart>([
  ...Object.entries(REFUSED_PARTS).map(([name, path]) => [path, name as keyof typeof REFUSED_PARTS] as const),
  ...Object.entries(REFUSED_MODELS).map(([name, path]) => [path, { model: name as keyof typeof REFUSED_MODELS }] as const),
])

/** A refusal by the limits of a space, and not by those of a task or an agent. */
export type SpaceRefusal = Extract<Refusal, { by: LevelOwner }> & { by: Extract<LevelOwner, { space: unknown }> }

export const isBySpace = (refusal: Refusal): refusal is SpaceRefusal => "by" in refusal && "space" in refusal.by

/** Where the space that refused has the limit to change, nowhere in particular for a pause. Null when `allowancesOf` says
 * what to allow instead. */
export function limitToOpen(refusal: SpaceRefusal): { edit?: Part } | null {
  switch (refusal.refusal) {
    case "unnamed":
      return { edit: typeof refusal.part === "string" ? REFUSED_PARTS[refusal.part] : REFUSED_MODELS[refusal.part.model] }
    case "not_read_only":
      return { edit: "commands" }
    case "outside_projects":
      return { edit: "changes_only_in_projects" }
    case "spent":
    case "unpriced":
      return { edit: "budget" }
    case "paused":
      return {}
    case "blocked":
    case "blocked_call":
      return null
  }
}

/** The ways to allow again what `refusal` blocked, the one that allows least first, and the space that blocked it, as the
 * tree has it now. Null for any other refusal, for one by a task or an agent, once the space is gone, and where a hub
 * decides over the spaces. */
export function allowancesOf(view: SpacesView, refusal: Refusal): { space: SpaceView; allowances: Allowance[] } | null {
  if (view.managed_by !== null || (refusal.refusal !== "blocked" && refusal.refusal !== "blocked_call")) return null
  const space = "space" in refusal.by ? spaceOf(view, refusal.by.space.id) : undefined
  if (space === undefined) return null
  if (refusal.refusal === "blocked_call") return { space, allowances: [{ call: refusal.call }] }
  const item = { part: refusal.part, item: refusal.item }
  return { space, allowances: refusal.reads ? [{ read_only_commands: true }, item] : [item] }
}

/** Whether a computer belongs to `id` or a space in it, or is shared with one of them. Nobody can rule that out while the
 * items cannot be read. */
export function mayHoldComputer(view: SpacesView, id: SpaceId, { spaceItems, spaceItemsError }: Pick<AppState, "spaceItems" | "spaceItemsError">): boolean {
  const held = within(view, id)
  const holds = ({ kind, home, shared }: SpaceItem) => kind === "computer" && (held.has(home) || shared.some(({ space }) => held.has(space)))
  return spaceItemsError !== null || (spaceItems?.items.some(holds) ?? false)
}

/** The space of the chat `session`, while the chat asks before it uses a tool and the space sets no tools itself. Null
 * for any other, for a chat no one put in a space yet, and while spaces are unused. */
export function askingSpace({ spaces, statuses, sessions }: Pick<AppState, "spaces" | "statuses" | "sessions">, session: string): SpaceView | null {
  const status = statuses[session]
  const mode = sessions[session]?.configOptions.find(({ id }) => id === PERMISSIONS_OPTION)?.currentValue
  if (!spaces?.used || !status || status.space === null || mode !== ASKS) return null
  const space = spaceOf(spaces, status.space ?? GENERAL)
  return space && space.limits.tools === undefined ? space : null
}

/** How much of its budget `space` spent, from 0 to 1 and beyond, null without one. */
export function spentShare({ spent, limits: { budget } }: SpaceView): number | null {
  if (budget === undefined) return null
  const share = (used: number, limit = Infinity) => (limit === 0 ? 1 : used / limit)
  return Math.max(share(spent.usd, budget.usd), share(spent.tokens, budget.tokens))
}

/** The kinds that go by their name in the space they are in, so they can be shared but not moved. */
const NAMED_KINDS: ReadonlySet<ItemKind> = new Set(["topic", "secret"])
const READABLE_KINDS: ReadonlySet<ItemKind> = new Set(["project", "memory", "topic"])
const MACHINE_KINDS: ReadonlySet<ItemKind> = new Set(["browser_profile", "app", "secret"])

export const itemKey = ({ kind, item }: ItemRef) => `${kind}/${item}`
/** What a dialog remembers of a ticked `item`. It holds the space the item is in, so an item that is moved elsewhere loses
 * its tick. */
export const tickOf = (item: SpaceItem) => `${itemKey(item)} in ${item.home}`
/** `items` by name, which the server lists by id. */
export const byName = (items: SpaceItem[]) => items.toSorted((left, right) => left.name.localeCompare(right.name))
export const isMovable = (kind: ItemKind) => !NAMED_KINDS.has(kind)
/** Whether a space can be let read an item of `kind` without using it. */
export const isReadable = (kind: ItemKind) => READABLE_KINDS.has(kind)
/** Whether an item of `kind` stays on its machine, which decides over it also while a hub manages the machine. */
export const staysHere = (kind: ItemKind) => MACHINE_KINDS.has(kind)
/** The access to propose for `items`: notes are only read, as `caudra space share` has it. */
export const proposedAccess = (items: ItemRef[]): Access => (items.some(({ kind }) => kind === "memory") ? "read" : "use")

export interface SpaceCounts {
  running: number
  waiting: number
}

/** The sessions that run and the ones that wait on the user, in each space and those in it. A session no one put in a
 * space yet counts nowhere. */
export function countsBySpace(view: SpacesView, state: Pick<AppState, "statuses" | "sessions" | "unseenSessions">): Record<SpaceId, SpaceCounts> {
  const counts = Object.fromEntries(view.spaces.map(({ id }) => [id, { running: 0, waiting: 0 }]))
  for (const { session, space = GENERAL } of Object.values(state.statuses)) {
    const pill = sessionAttention(state, session)
    if (space === null || (pill !== "working" && !needsUser(pill))) continue
    for (const id of [space, ...ancestors(view, space).map((around) => around.id)]) {
      const count = counts[id]
      if (count) count[pill === "working" ? "running" : "waiting"] += 1
    }
  }
  return counts
}

/** The space a new chat asks for: `picked` where the project at its place may be used there, or where no project is.
 * Null leaves it to the server. */
export function startSpace(picked: SpaceId | null, project: { spaces?: SpaceId[] } | null): SpaceId | null {
  if (picked === null || project === null) return picked
  return project.spaces?.includes(picked) ? picked : null
}
