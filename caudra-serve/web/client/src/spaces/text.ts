import type { LinkedNode } from "@/nodes/api"
import { PLACE_SEPARATOR } from "@/projects/api"
import { GENERAL, type AffectedSession, type ItemSet, type Mode, type SpaceId, type SpacesView, type SpaceView } from "@/spaces/api"
import { partOf, PARTS, pausedBy, spaceOf, type Part, type PartValues } from "@/spaces/model"
import type { Budget, Period } from "@/spaces/refusal"

const LOCALE = "en"
const CENTS = new Intl.NumberFormat(LOCALE, { style: "currency", currency: "USD" })
const DOLLARS = new Intl.NumberFormat(LOCALE, { style: "currency", currency: "USD", maximumFractionDigits: 0 })
const COUNT = new Intl.NumberFormat(LOCALE)
/** A longer list names one less than this and counts the rest. */
const MOST_NAMES = 3

export const CANCEL = "Cancel"
export const SAVE = "Save"
export const TRY_AGAIN = "Try again"
export const SPACE_CHANGED = "This space changed. Review it again before saving."
export const WHO_THIS_AFFECTS = "Who this affects"
export const NOTHING_USED = "No open session has used anything this blocks."
export const HOLDS_FOR_OPEN = "This also holds for the sessions that are open now."
export const LINKED_SESSIONS = "Sessions on linked machines follow the same limits and are not listed here."
export const MACHINES_STOP = "Once you use spaces, these machines open no more sessions:"
export const andMore = (count: number) => `and ${count} more`

export const SPACES = "Spaces"
export const BACK_TO_SPACES = "Back to spaces"
export const READING_SPACES = "Reading the spaces…"
export const SPACES_FAILED = "The spaces could not be loaded."
export const KEEP_WORK_APART = "Keep work apart"
export const WHAT_SPACES_DO = "A space holds projects, notes and computers that belong together. Agents in it see nothing of other spaces, and you decide what they may use and spend."
export const LIMIT_EVERYTHING = "Set limits for everything"
export const HOLDS_EVERYWHERE = "These limits hold in every space."
export const CHANGE_ON_HUB = "Change spaces on the hub that manages this machine."
export const managedBy = (hub: string) => `Managed by ${hub}`

export const PAUSED = "Paused"
export const SHOW_SESSIONS = "Show the sessions on Home"
export const runningText = (count: number) => `${count} running`
export const waitingText = (count: number) => `${count} waiting`

export const HOW_SESSIONS_START = "How sessions start"
export const SESSIONS_START_IN = "New sessions start in"
export const MODE_NAMES: Record<Mode, string> = { ask: "Ask", auto: "Auto", yolo: "YOLO" }
export const MACHINE_DEFAULT = "The machine's default"
export const modeCapped = (machine: string, mode: Mode) => `${machine} limits this space to ${MODE_NAMES[mode]}.`
export const modeSaved = (space: string, mode: Mode | null) => `New sessions in ${space} start in ${mode === null ? "the machine's default mode" : MODE_NAMES[mode]}.`

export const SAME_AS_ABOVE = "Same as above"
export const NO_LIMIT = "No limit"
export const CHANGE = "Change"
export const SHELL_GETS_AROUND = "An agent with shell on this machine runs as you and can get around a space."
export const limitsSaved = (space: string) => `Saved the limits of ${space}.`

export const ONLY_THESE = "Only these"
export const ONLY_THESE_DETAIL = "Everything else is blocked, also what is added later."
export const ALL_EXCEPT_THESE = "All except these"
export const ALL_EXCEPT_THESE_DETAIL = "Everything else is allowed, also what is added later."
export const FILTER_OR_TYPE = "Filter or type a name"
export const TYPE_A_NAME = "Type a name"
export const READING_LIST = "Reading the list…"
export const LIST_FAILED = "The list could not be loaded."
export const TYPE_INSTEAD = "You can type names."
export const addName = (name: string) => `Add ${name}`

export const TOOL = "Tool"
export const PATTERN = "Pattern"
export const PATTERN_EXAMPLE = "git push *"
export const ADD_PATTERN = "Add a pattern"
export const REMOVE_PATTERN = "Remove this pattern"
export const PATTERNS_WORK = "Patterns work as in permission rules."

export const IN_DOLLARS = "Dollars"
export const IN_TOKENS = "Tokens"
export const PER = "Per"
export const PERIOD_NAMES: Record<Period, string> = { day: "Day", week: "Week", month: "Month" }
export const NO_BUDGET_HERE = "Leave both empty for no budget here."
export const SLIGHTLY_OVER = "Replies that are already running may finish, so a space can go slightly over."
export const OFFLINE_SPENDING = "An offline machine can spend what remained when it last synced. Other machines can spend that amount too. Replies already running can finish."
export const NOT_DOLLARS = "Write the dollars as a number, such as 20 or 7.50."
export const NOT_TOKENS = "Write the tokens as a whole number, such as 5,000,000."

export const UNDO = "Undo"
export const UNDO_CHANGE = "Undo this change?"
export const UNDID = "Undid the change."

const PART_TITLES: Record<Part, string> = {
  tools: "Tools",
  blocked: "Blocked commands",
  mcp_servers: "MCP servers",
  skills: "Skills",
  profiles: "Prompt profiles",
  websites: "Websites",
  connections: "Connections",
  repositories: "Repositories",
  "models.chat": "Chat models",
  "models.decisions": "Decision models",
  "models.embeddings": "Embedding models",
  "models.images": "Image models",
  provider_accounts: "Provider accounts",
  effort: "Highest effort",
  budget: "Budget",
}
/** The parts whose use an open session records, so the server knows who loses something. */
const RECORDED_PARTS: ReadonlySet<Part> = new Set(["tools", "mcp_servers", "models.chat", "models.decisions", "models.embeddings", "models.images"])
const PERIOD_NOW: Record<Period, string> = { day: "today", week: "this week", month: "this month" }

/** How the names of a part are written, where its list does not show it. */
const SPELLINGS: Partial<Record<Part, string>> = {
  tools: "Use * for any text, as in browser:*. A tool of an MCP server is written as mcp:github.list_issues.",
  websites: "example.com also covers docs.example.com.",
  "models.images": "Write a model with its provider, as in openai/gpt-image-2.5-flare. Use * for any text, as in openai/*.",
}

export const partTitle = (part: Part) => PART_TITLES[part]
export const spellingText = (part: Part) => SPELLINGS[part]
export const partInSpace = (part: Part, space: string) => `${partTitle(part)} in ${space}`
/** What the button that changes `part` is called, as every row has one. */
export const changePart = (part: Part) => `${CHANGE} ${partTitle(part)}`

/** What stands under a limit whose change takes nothing from an open session. */
export const quietText = (part: Part) => (RECORDED_PARTS.has(part) ? NOTHING_USED : HOLDS_FOR_OPEN)

/** `names` as "a, b and c", or as "a, b and 9 more" when there are many. */
export function listText(names: string[]): string {
  const words = names.length > MOST_NAMES ? [...names.slice(0, MOST_NAMES - 1), `${names.length - MOST_NAMES + 1} more`] : names
  return words.length < 2 ? words.join() : `${words.slice(0, -1).join(", ")} and ${words.at(-1)}`
}

const dollars = (usd: number) => (Number.isInteger(usd) ? DOLLARS : CENTS).format(usd)
export const countText = (count: number) => COUNT.format(count)

function budgetText({ usd, tokens, per }: Budget): string {
  const amounts = [usd !== undefined && dollars(usd), tokens !== undefined && `${countText(tokens)} tokens`]
  return `${amounts.filter(Boolean).join(" or ")} a ${per}`
}

function setText(set: ItemSet): string {
  if ("only" in set) return set.only.length === 0 ? "Nothing" : `Only ${listText(set.only)}`
  return set.except.length === 0 ? "Everything" : `All except ${listText(set.except)}`
}

/** What one part of the limits says, in words. */
export function partWords(value: PartValues[Part]): string {
  if (typeof value === "string") return value
  if (Array.isArray(value)) return listText(value.map(({ tool, scope }) => `${tool} ${scope}`))
  return "per" in value ? budgetText(value) : setText(value)
}

/** What a space around another sets for a part of the limits: "Caudra: All except shell". */
export const setBy = ({ name }: SpaceView, value: PartValues[Part]) => `${name}: ${partWords(value)}`

/** `title` as it stands inside a sentence. "MCP servers" stays as it is. */
const inSentence = (title: string) => title.replace(/^[A-Z](?=[a-z])/, (letter) => letter.toLowerCase())

/** What a space holds and sets itself, in one line: the names of its projects, how sessions start and which parts it
 * limits. Its budget is left out, as what it spent stands beside this. */
export function spaceSummary({ limits, default_mode }: SpaceView, projects: string[]): string {
  const limited = PARTS.filter((part) => part !== "budget" && partOf(limits, part) !== undefined).map((part) => inSentence(partTitle(part)))
  return [listText(projects), default_mode && `starts in ${MODE_NAMES[default_mode]}`, limited.length > 0 && `limits ${limited.join(", ")}`].filter(Boolean).join(PLACE_SEPARATOR)
}

/** What a space spent of its budget, or this month without one. */
export function spendText({ spent, limits: { budget } }: SpaceView): string {
  const amounts = budget && [
    budget.usd !== undefined && `${CENTS.format(spent.usd)} of ${dollars(budget.usd)}`,
    budget.tokens !== undefined && `${countText(spent.tokens)} of ${countText(budget.tokens)} tokens`,
  ]
  return `${amounts ? amounts.filter(Boolean).join(", ") : CENTS.format(spent.usd)} ${PERIOD_NOW[spent.per]}`
}

/** What a change takes from an open session in the space at `path`, which a space still to be made does not have. */
export function affectedText({ name, loses, stops }: AffectedSession, path?: string): string {
  const session = path === undefined ? name : `${name} in ${path}`
  return stops ? `${session} stops.` : `${session} loses ${listText(loses)}.`
}

/** What keeps the linked `machine` from following the space `id` as the hub has it: why it opens no sessions, and a pause
 * it has not heard of. */
export function machineNotes(view: SpacesView, id: SpaceId, { label, online, spaces }: LinkedNode): string[] {
  if (!spaces) return []
  const pausing = online ? `Caudra is pausing this space. ${label} has not confirmed revision ${view.revision} yet.` : `${label} is offline. It pauses this space when it connects.`
  const unheard = pausedBy(view, id) !== null && (spaces.confirmed ?? 0) < view.revision
  return [...(spaces.blocked === null ? [] : [spaces.blocked]), ...(unheard ? [pausing] : [])]
}

const WEB_ACTOR = "web:"
const ACTORS: Record<string, string> = { cli: "Command line", tui: "Terminal" }

/** Who changed the spaces: a signed-in browser by its name, the user's own terminal, or Caudra itself. */
export function actorName(actor: string): string {
  return actor.startsWith(WEB_ACTOR) ? actor.slice(WEB_ACTOR.length) : (ACTORS[actor] ?? "Caudra")
}

/** `place` after the name of the space `space`, unless that is General or not known. */
export function placeInSpace(view: SpacesView | null, space: SpaceId | null | undefined, place: string): string {
  const name = view !== null && space && space !== GENERAL && spaceOf(view, space)?.name
  return name ? `${name}${PLACE_SEPARATOR}${place}` : place
}
