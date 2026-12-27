import type { MessagingSearch } from "#web/messaging/model"
import { itemKindSchema, type ItemKind } from "@/inbox/api"

export const MESSAGING = "Agents and topics"
export const MESSAGING_PATH = "/hub/messaging"
export const MESSAGING_VIEWS = ["overview", "inbox", "participants", "topics", "work", "activity", "map"] as const
export type MessagingView = (typeof MESSAGING_VIEWS)[number]
/** The views a space has of its own. The others show every space at once. */
export const SPACE_VIEWS: readonly MessagingView[] = ["participants", "topics", "work", "activity"]
export const INBOX_BOXES = ["review", "messages"] as const
export type InboxBox = (typeof INBOX_BOXES)[number]
/** The view the page opens on, which the address leaves out. */
export const DEFAULT_VIEW: MessagingView = "overview"
/** The box Inbox opens on, which the address leaves out. */
export const DEFAULT_BOX: InboxBox = "review"
/** Longer than any id the hub hands out, so an address naming more is not one of them. */
const MAX_KEY_LENGTH = 512
const KEYS: readonly string[] = ["view", "node", "session", "participant", "topic", "seq", "box", "status", "group", "kind"]

/** An id as the address holds it. The router reads `?topic=42` as a number, which names the same topic. */
function key(value: unknown): string | undefined {
  if (typeof value === "number" && Number.isFinite(value)) return String(value)
  return typeof value === "string" && value !== "" && value.length <= MAX_KEY_LENGTH ? value : undefined
}

function sequence(value: unknown): number | undefined {
  const number = typeof value === "string" ? Number(value) : value
  return typeof number === "number" && Number.isSafeInteger(number) && number >= 0 ? number : undefined
}

/** The Messaging page's address: its view, the machine it is scoped to, and what the view shows. Anything else, or
 * a value no view could use, is dropped. */
export function messagingSearch(search: Record<string, unknown>): MessagingSearch {
  const view = MESSAGING_VIEWS.find((known) => known === search.view && known !== DEFAULT_VIEW)
  const box = INBOX_BOXES.find((known) => known === search.box && known !== DEFAULT_BOX)
  const parsed: MessagingSearch = {
    view,
    node: key(search.node),
    session: key(search.session),
    participant: key(search.participant),
    topic: key(search.topic),
    seq: sequence(search.seq),
    box,
    status: key(search.status),
    group: key(search.group),
    kind: itemKindSchema.safeParse(search.kind).data,
  }
  return Object.fromEntries(Object.entries(parsed).filter(([, value]) => value !== undefined)) as MessagingSearch
}

/** The address of `kind`'s own queue in Inbox, where a shortcut to it leads. */
export function reviewQueue(kind: ItemKind): MessagingSearch {
  return { view: "inbox", kind }
}

/** The view `search` shows. */
export function viewOf(search: MessagingSearch): MessagingView {
  return search.view ?? DEFAULT_VIEW
}

/** The address after `change`: the keys it names take its values, an undefined one taken out. Changing the view keeps
 * only the machine scope, so no selection or filter of one view carries into another. Keys of other pages, such as
 * the Docs panel's, stay. */
export function nextSearch(previous: Record<string, unknown>, change: MessagingSearch): Record<string, unknown> {
  const current = messagingSearch(previous)
  const others = Object.fromEntries(Object.entries(previous).filter(([name]) => !KEYS.includes(name)))
  const changesView = "view" in change && (change.view ?? DEFAULT_VIEW) !== viewOf(current)
  return { ...others, ...messagingSearch({ ...(changesView ? { node: current.node } : current), ...change }) }
}
