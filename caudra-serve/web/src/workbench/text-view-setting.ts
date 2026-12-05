import { useSyncExternalStore } from "react"

import type { TabId } from "@/center/model"
import type { MediaItem, PreviewKind } from "@/media/model"
import { useApp } from "@/store"
import type { TextView } from "@/store/center"
import { useSmallScreen } from "#web/hooks/use-mobile"
import { choiceSetting, type ChoiceSetting } from "#web/lib/choice-setting"

const TEXT_VIEWS: readonly TextView[] = ["preview", "split", "source"]
/** The views a small screen offers, too narrow for two panes side by side. */
const NARROW_VIEWS: readonly TextView[] = ["preview", "source"]
export const MIN_SPLIT = 0.2
export const MAX_SPLIT = 0.8
const EVEN_SPLIT = 0.5

/** The formats that remember how their files show, CSV and TSV together as tables. */
export type ViewFamily = "markdown" | "html" | "table"
const FAMILIES: Partial<Record<PreviewKind, ViewFamily>> = { markdown: "markdown", html: "html", csv: "table", tsv: "table" }
const DEFAULT_VIEWS: Record<ViewFamily, ChoiceSetting<TextView>> = {
  markdown: choiceSetting("caudra-text-view-markdown", TEXT_VIEWS, "preview"),
  html: choiceSetting("caudra-text-view-html", TEXT_VIEWS, "preview"),
  table: choiceSetting("caudra-text-view-table", TEXT_VIEWS, "preview"),
}
const useMarkdownView = DEFAULT_VIEWS.markdown.use
const useHtmlView = DEFAULT_VIEWS.html.use
const useTableView = DEFAULT_VIEWS.table.use

/** The family of `media`, null for a format without the three views. */
export function viewFamily(media: MediaItem | null): ViewFamily | null {
  return media === null ? null : FAMILIES[media.kind] ?? null
}

/** Remembers `view` as how files of `family` open. */
export function rememberTextView(family: ViewFamily, view: TextView) {
  DEFAULT_VIEWS[family].set(view)
}

/** The views this screen offers. */
export function useTextViews(): readonly TextView[] {
  return useSmallScreen() ? NARROW_VIEWS : TEXT_VIEWS
}

/** How tab `id` shows `media`: as the person chose for it, else as its family last opened. A
 * small screen shows the preview for a split. Null for a format without the three views. */
export function useTextView(id: TabId, media: MediaItem | null): TextView | null {
  const family = viewFamily(media)
  const chosen = useApp(state => state.textView[id])
  const remembered = { markdown: useMarkdownView(), html: useHtmlView(), table: useTableView() }[family ?? "markdown"]
  const small = useSmallScreen()
  if (family === null) return null
  const view = chosen ?? remembered
  return small && view === "split" ? "preview" : view
}

/** Shows tab `id`, of `family`, as `view`, and opens files of the family so from now on. */
export function useChooseTextView(id: TabId, family: ViewFamily) {
  const setTextView = useApp(state => state.setTextView)
  return (view: TextView) => {
    setTextView(id, view)
    rememberTextView(family, view)
  }
}

/** `ratio` kept between `MIN_SPLIT` and `MAX_SPLIT`, the even split for one that is no number. */
export function clampSplit(ratio: number): number {
  return Number.isFinite(ratio) ? Math.min(MAX_SPLIT, Math.max(MIN_SPLIT, ratio)) : EVEN_SPLIT
}

/** The share of a split the editor takes, which this browser remembers under `key`. */
function splitSetting(key: string): () => [number, (next: number) => void] {
  const listeners = new Set<() => void>()
  let ratio: number | null = null
  const read = () => {
    if (ratio !== null) return ratio
    try {
      const stored = localStorage.getItem(key)
      return (ratio = stored === null ? EVEN_SPLIT : clampSplit(Number(stored)))
    } catch {
      return (ratio = EVEN_SPLIT)
    }
  }
  const subscribe = (listener: () => void) => {
    listeners.add(listener)
    return () => void listeners.delete(listener)
  }
  const set = (next: number) => {
    ratio = clampSplit(next)
    try {
      localStorage.setItem(key, String(ratio))
    } catch {
      // The current page still follows the split.
    }
    for (const listener of listeners) listener()
  }
  return () => [useSyncExternalStore(subscribe, read, read), set]
}

const useMarkdownSplit = splitSetting("caudra-split-markdown")
const useHtmlSplit = splitSetting("caudra-split-html")
const useTableSplit = splitSetting("caudra-split-table")

/** The share of a split of `family` the editor takes, and how to change it. */
export function useSplit(family: ViewFamily): [number, (next: number) => void] {
  return { markdown: useMarkdownSplit(), html: useHtmlSplit(), table: useTableSplit() }[family]
}
