import { PLACE_SEPARATOR } from "@/projects/api"
import { GENERAL, type AffectedSession, type ItemSet, type Mode, type SpaceId, type SpacesView, type SpaceView } from "@/spaces/api"
import { spaceOf, type Part, type PartValues } from "@/spaces/model"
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

export const SAME_AS_ABOVE = "Same as above"
export const MACHINE_DEFAULT = "The machine's default"
export const MODE_NAMES: Record<Mode, string> = { ask: "Ask", auto: "Auto", yolo: "YOLO" }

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

export const partTitle = (part: Part) => PART_TITLES[part]

/** What stands under a limit whose change takes nothing from an open session. */
export const quietText = (part: Part) => (RECORDED_PARTS.has(part) ? NOTHING_USED : HOLDS_FOR_OPEN)

/** `names` as "a, b and c", or as "a, b and 9 more" when there are many. */
export function listText(names: string[]): string {
  const words = names.length > MOST_NAMES ? [...names.slice(0, MOST_NAMES - 1), `${names.length - MOST_NAMES + 1} more`] : names
  return words.length < 2 ? words.join() : `${words.slice(0, -1).join(", ")} and ${words.at(-1)}`
}

const dollars = (usd: number) => (Number.isInteger(usd) ? DOLLARS : CENTS).format(usd)

function budgetText({ usd, tokens, per }: Budget): string {
  const amounts = [usd !== undefined && dollars(usd), tokens !== undefined && `${COUNT.format(tokens)} tokens`]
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

/** What a space spent of its budget, or this month without one. */
export function spendText({ spent, limits: { budget } }: SpaceView): string {
  const amounts = budget && [
    budget.usd !== undefined && `${CENTS.format(spent.usd)} of ${dollars(budget.usd)}`,
    budget.tokens !== undefined && `${COUNT.format(spent.tokens)} of ${COUNT.format(budget.tokens)} tokens`,
  ]
  return `${amounts ? amounts.filter(Boolean).join(", ") : CENTS.format(spent.usd)} ${PERIOD_NOW[spent.per]}`
}

/** What a change takes from an open session in the space at `path`, which a space still to be made does not have. */
export function affectedText({ name, loses, stops }: AffectedSession, path?: string): string {
  const session = path === undefined ? name : `${name} in ${path}`
  return stops ? `${session} stops.` : `${session} loses ${listText(loses)}.`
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
