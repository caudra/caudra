import type { TokenStorage } from "@/store/shell"
import { mediaHashSchema } from "@/media/schema"

export const PANEL_IDS = ["files", "changes", "browser", "terminal", "preview", "tasks"] as const
export type PanelId = (typeof PANEL_IDS)[number]
export type PanelSelection = PanelId | "chat"
export interface PanelSearch {
  panel?: PanelSelection
  file?: string
  diff?: string
  browser?: string
  tab?: string
  media?: string
  task?: string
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
  const media = mediaHashSchema.safeParse(search.media)
  if (media.success) result.media = media.data
  for (const key of ["file", "diff", "browser", "tab", "task"] as const) {
    const value = search[key]
    if (typeof value === "string" && value.length <= MAX_LINK_VALUE) result[key] = value
  }
  return result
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
