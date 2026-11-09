import type { TokenStorage } from "@/store/shell"
import { mediaHashSchema } from "@/media/schema"

export const PANEL_IDS = ["files", "changes", "preview", "tasks", "docs"] as const
export type PanelId = (typeof PANEL_IDS)[number]
export type PanelSelection = PanelId | "chat"
/** Panels that moved into the center tabs, which older links still name. */
const CENTER_PANELS = ["terminal", "browser"] as const
export type CenterLink = (typeof CENTER_PANELS)[number]
const SEARCH_FLAGS = ["regex", "case", "word", "ignored"] as const
type SearchFlag = (typeof SEARCH_FLAGS)[number]
export interface SearchLink extends Partial<Record<SearchFlag, true>> {
  search?: string
  include?: string
  exclude?: string
}
export const CLEARED_SEARCH_LINK: Record<keyof SearchLink, undefined> = {
  search: undefined,
  include: undefined,
  exclude: undefined,
  regex: undefined,
  case: undefined,
  word: undefined,
  ignored: undefined,
}
export interface PanelSearch extends SearchLink {
  panel?: PanelSelection
  /** An older link's terminal or browser panel, which opens a center tab. */
  center?: CenterLink
  file?: string
  diff?: string
  browser?: string
  tab?: string
  media?: string
  task?: string
  /** The docs page and section the Docs panel shows. Never the fragment,
   * which carries sign-in codes. */
  doc?: string
  section?: string
}
export interface SessionLayout {
  panel: PanelSelection
  right: number
  sidebar: number
}

export const DEFAULT_LAYOUT: SessionLayout = { panel: "chat", right: 35, sidebar: 20 }
const LAYOUT_PREFIX = "caudra-layout:"
const MAX_LINK_VALUE = 4096

export function isPanel(value: unknown): value is PanelSelection {
  return value === "chat" || PANEL_IDS.some((id) => value === id)
}

export function panelSearch(search: Record<string, unknown>): PanelSearch {
  const result: PanelSearch = {}
  if (isPanel(search.panel)) result.panel = search.panel
  const center = CENTER_PANELS.find((panel) => panel === search.panel)
  if (center !== undefined) result.center = center
  const media = mediaHashSchema.safeParse(search.media)
  if (media.success) result.media = media.data
  for (const key of ["file", "diff", "browser", "tab", "task", "doc", "section"] as const) {
    const value = search[key]
    if (typeof value === "string" && value.length <= MAX_LINK_VALUE) result[key] = value
  }
  const query = linkText(search.search)
  if (!query) return result
  result.search = query
  result.panel ??= "files"
  for (const key of ["include", "exclude"] as const) {
    const value = linkText(search[key])
    if (value) result[key] = value
  }
  for (const flag of SEARCH_FLAGS) if (search[flag] === true || search[flag] === 1) result[flag] = true
  return result
}

/** `value` as link text. The router reads `?search=42` as a number. */
function linkText(value: unknown): string | null {
  const text = typeof value === "number" || typeof value === "boolean" ? String(value) : value
  return typeof text === "string" && text.length <= MAX_LINK_VALUE ? text : null
}

export function readLayout(storage: Pick<TokenStorage, "getItem">, sessionId: string | null): SessionLayout {
  try {
    const value = JSON.parse(storage.getItem(LAYOUT_PREFIX + (sessionId ?? "home")) ?? "null")
    if (!value || typeof value !== "object") return DEFAULT_LAYOUT
    return {
      panel: isPanel(value.panel) ? value.panel : DEFAULT_LAYOUT.panel,
      right: validWidth(value.right) ? value.right : DEFAULT_LAYOUT.right,
      sidebar: validWidth(value.sidebar) ? value.sidebar : DEFAULT_LAYOUT.sidebar,
    }
  } catch {
    return DEFAULT_LAYOUT
  }
}

function validWidth(value: unknown): value is number {
  return typeof value === "number" && Number.isFinite(value) && value >= 10 && value <= 70
}

export function saveLayout(storage: TokenStorage, sessionId: string | null, patch: Partial<SessionLayout>) {
  try {
    storage.setItem(LAYOUT_PREFIX + (sessionId ?? "home"), JSON.stringify({ ...readLayout(storage, sessionId), ...patch }))
  } catch {
    // Private browsing and full storage must not prevent panel navigation.
  }
}
