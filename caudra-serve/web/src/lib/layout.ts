import type { ArtifactChoice } from "@/media/artifacts"
import type { TokenStorage } from "@/store/shell"
import { mediaHashSchema } from "@/media/schema"
import { parseGraphLink, type GraphAddress } from "@/graph/link"
import { presentSearchOf, type PresentSearch } from "#web/media/present/link"

export const PANEL_IDS = ["files", "changes", "preview", "tasks", "docs"] as const
export type PanelId = (typeof PANEL_IDS)[number]
export type PanelSelection = PanelId | "chat"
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
export interface PanelSearch extends SearchLink, ArtifactChoice, PresentSearch {
  sessionNode?: string
  panel?: PanelSelection
  /** A file to open in a tab, with an optional `:line`. */
  file?: string
  /** A changed file whose diff opens in a tab, staged with `staged`. */
  diff?: string
  staged?: true
  task?: string
  /** The docs page and section the Docs panel shows. Never the fragment,
   * which carries sign-in codes. */
  doc?: string
  section?: string
  /** What the graph tab with the keyboard shows. */
  graph?: GraphAddress
}
export interface SessionLayout {
  panel: PanelSelection
  right: number
  sidebar: number
  /** The user closed the Artifacts panel and has not opened it since, so nothing opens it for them. */
  artifactsClosed?: true
}

export const DEFAULT_LAYOUT: SessionLayout = { panel: "chat", right: 35, sidebar: 20 }
/** How wide the collapsed sidebar is: its buttons in one column. */
export const SIDEBAR_RAIL_PX = 48
export const LAYOUT_PREFIX = "caudra-layout:"
const MAX_LINK_VALUE = 4096

export function isPanel(value: unknown): value is PanelSelection {
  return value === "chat" || PANEL_IDS.some((id) => value === id)
}

export function panelSearch(search: Record<string, unknown>): PanelSearch {
  const result: PanelSearch = {}
  if (isPanel(search.panel)) result.panel = search.panel
  const media = mediaHashSchema.safeParse(search.media)
  if (media.success) result.media = media.data
  for (const key of ["sessionNode", "task", "doc", "section", "artifact", "origin"] as const) {
    const value = search[key]
    if (typeof value === "string" && value.length <= MAX_LINK_VALUE) result[key] = value
  }
  for (const key of ["file", "diff"] as const) {
    const value = linkText(search[key])
    if (value) result[key] = value
  }
  if (result.diff !== undefined && isFlag(search.staged)) result.staged = true
  if (result.file !== undefined) Object.assign(result, presentSearchOf(search))
  const graph = parseGraphLink(search.graph)
  if (graph) result.graph = graph
  const query = linkText(search.search)
  if (!query) return result
  result.search = query
  result.panel ??= "files"
  for (const key of ["include", "exclude"] as const) {
    const value = linkText(search[key])
    if (value) result[key] = value
  }
  for (const flag of SEARCH_FLAGS) if (isFlag(search[flag])) result[flag] = true
  return result
}

/** What a fleet page's address keeps of the panel search: the Docs panel beside the page and the place it reads,
 * which stays when the panel closes, as the workspace's does. */
export function fleetSearch(search: Record<string, unknown>): PanelSearch {
  const { panel, doc, section } = panelSearch(search)
  return { ...(panel === "docs" && { panel }), doc, section }
}

function isFlag(value: unknown): boolean {
  return value === true || value === 1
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
      ...(value.artifactsClosed === true && { artifactsClosed: true }),
    }
  } catch {
    return DEFAULT_LAYOUT
  }
}

function validWidth(value: unknown): value is number {
  return typeof value === "number" && Number.isFinite(value) && value >= 10 && value <= 70
}

/** The widths to remember from a layout the user dragged. A sidebar collapsed to its rail, and a
 * right panel closed, keep the widths they had. */
export function draggedWidths(sizes: Record<string, number>, railed: boolean): Partial<SessionLayout> {
  return {
    ...(sizes.right > 0 ? { right: sizes.right } : {}),
    ...(railed ? {} : { sidebar: sizes.sidebar }),
  }
}

export function saveLayout(storage: TokenStorage, sessionId: string | null, patch: Partial<SessionLayout>) {
  try {
    storage.setItem(LAYOUT_PREFIX + (sessionId ?? "home"), JSON.stringify({ ...readLayout(storage, sessionId), ...patch }))
  } catch {
    // Private browsing and full storage must not prevent panel navigation.
  }
}
