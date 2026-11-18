import { DENSITY_KEY } from "#web/chat/density"
import { CENTER_LAYOUT_KEY, CENTER_LAYOUTS_KEY, chatTabId } from "@/center/model"
import { LAYOUT_PREFIX } from "#web/lib/layout"
import { currentSessionId } from "@/lib/typeid"
import { VISITS_KEY } from "#web/palette/ranking"
import { CARD_LINKS_KEY } from "@/store/board"
import { COMPOSER_STORAGE } from "@/store/composer"
import { UNSEEN_KEY } from "@/store/status"

/** Which spelling of ids this browser's storage holds. */
export const STORED_IDS_KEY = "caudra-stored-ids"
/** Session ids spelled `ses_<TypeID>`, a child's subagent `tsk_<slug>`. */
const STORED_IDS_VERSION = "1"
/** What this browser keeps by session id, with the session's id as each key. */
const BY_SESSION_KEYS = [DENSITY_KEY, VISITS_KEY, CARD_LINKS_KEY, COMPOSER_STORAGE]

type Storage = Pick<globalThis.Storage, "length" | "key" | "getItem" | "setItem" | "removeItem">
type Json = Record<string, unknown>

function isRecord(value: unknown): value is Json {
  return typeof value === "object" && value !== null && !Array.isArray(value)
}

/** `entries` with each session id spelled the current way, an entry under
 * the current spelling winning over one under the old. */
function bySession(entries: Json): Json {
  const current: Json = {}
  for (const [id, value] of Object.entries(entries)) {
    const upgraded = currentSessionId(id)
    if (upgraded === id || !Object.hasOwn(entries, upgraded)) current[upgraded] = value
  }
  return current
}

/** A center layout whose chat tabs name sessions the current way, their tab ids with them. */
function centerLayout(layout: unknown): unknown {
  if (!isRecord(layout) || !isRecord(layout.tabs) || !isRecord(layout.groups)) return layout
  const renamed = new Map<string, string>()
  const tabs: Json = {}
  for (const [id, tab] of Object.entries(layout.tabs)) {
    if (!isRecord(tab) || tab.kind !== "chat" || typeof tab.session !== "string" || currentSessionId(tab.session) === tab.session) {
      tabs[id] = tab
      continue
    }
    const session = currentSessionId(tab.session)
    const next = chatTabId(session)
    renamed.set(id, next)
    tabs[next] = { ...tab, session }
  }
  if (renamed.size === 0) return layout
  const rename = (id: unknown) => (typeof id === "string" ? (renamed.get(id) ?? id) : id)
  const renameAll = (ids: unknown) => (Array.isArray(ids) ? ids.map(rename) : ids)
  const groups = Object.fromEntries(
    Object.entries(layout.groups).map(([group, tabGroup]) => [
      group,
      isRecord(tabGroup)
        ? { ...tabGroup, tabs: renameAll(tabGroup.tabs), recent: renameAll(tabGroup.recent), active: rename(tabGroup.active), ...("preview" in tabGroup ? { preview: rename(tabGroup.preview) } : {}) }
        : tabGroup,
    ])
  )
  return { ...layout, tabs, groups, chat: rename(layout.chat) }
}

function centerLayouts(stored: unknown): unknown {
  if (!isRecord(stored) || !isRecord(stored.sets)) return stored
  const sets = Object.fromEntries(Object.entries(stored.sets).map(([key, set]) => [key, isRecord(set) ? { ...set, layout: centerLayout(set.layout) } : set]))
  return { ...stored, sets }
}

/** Rewrites the JSON under `key` with `upgrade`. A value that does not parse stays as it is. */
function rewrite(storage: Storage, key: string, upgrade: (value: unknown) => unknown) {
  const text = storage.getItem(key)
  if (text === null) return
  let value: unknown
  try {
    value = JSON.parse(text)
  } catch {
    return
  }
  const next = JSON.stringify(upgrade(value))
  if (next !== text) storage.setItem(key, next)
}

function sessionLayouts(storage: Storage) {
  const keys = Array.from({ length: storage.length }, (_, index) => storage.key(index)).filter(
    (key): key is string => key?.startsWith(LAYOUT_PREFIX) ?? false
  )
  for (const key of keys) {
    const id = key.slice(LAYOUT_PREFIX.length)
    const upgraded = LAYOUT_PREFIX + currentSessionId(id)
    if (upgraded === key) continue
    const value = storage.getItem(key)
    if (value !== null && storage.getItem(upgraded) === null) storage.setItem(upgraded, value)
    storage.removeItem(key)
  }
}

/** Spells the session ids this browser stored before ids had prefixes the
 * way the server spells them now, once. A failure leaves the rest for the
 * next page load. */
export function migrateStoredIds(storage: Storage) {
  try {
    if (storage.getItem(STORED_IDS_KEY) === STORED_IDS_VERSION) return
    for (const key of BY_SESSION_KEYS) rewrite(storage, key, (value) => (isRecord(value) ? bySession(value) : value))
    rewrite(storage, UNSEEN_KEY, (ids) => (Array.isArray(ids) ? [...new Set(ids.map((id) => (typeof id === "string" ? currentSessionId(id) : id)))] : ids))
    rewrite(storage, CENTER_LAYOUTS_KEY, centerLayouts)
    rewrite(storage, CENTER_LAYOUT_KEY, centerLayout)
    sessionLayouts(storage)
    storage.setItem(STORED_IDS_KEY, STORED_IDS_VERSION)
  } catch (error) {
    console.debug("Caudra could not update the ids this browser stored", error)
  }
}
