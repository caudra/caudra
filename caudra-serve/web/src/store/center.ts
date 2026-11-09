import type { StateCreator } from "zustand/vanilla"

import {
  bindTab,
  CENTER_LAYOUT_KEY,
  closeTab,
  DEFAULT_LAYOUT,
  focusGroup,
  focusTab,
  moveTab,
  openTab,
  parseLayout,
  reconcileTabs,
  resize,
  splitWith,
  targetTab,
  type CenterLayout,
  type CenterTab,
  type Edge,
  type GroupId,
  type OpenOptions,
  type TabId,
} from "@/center/model"
import { randomId } from "@/lib/random-id"
import type { AppState } from "@/store"
import type { TokenStorage } from "@/store/shell"

/** The tabs beside the chat, in groups the page splits and sizes, kept in
 * this browser for every session. */
export interface CenterState {
  center: CenterLayout
  openCenterTab: (tab: CenterTab, options?: OpenOptions) => void
  focusCenterTab: (id: TabId) => void
  focusCenterGroup: (group: GroupId) => void
  /** Takes the tab out of the layout. What it shows stays open. */
  dropCenterTab: (id: TabId) => void
  moveCenterTab: (id: TabId, group: GroupId, index: number) => void
  splitCenterTab: (id: TabId, group: GroupId, edge: Edge) => void
  resizeCenterSplit: (split: string, sizes: number[]) => void
  reconcileCenterTabs: (drop: (tab: CenterTab) => boolean, add: CenterTab[]) => void
  bindCenterTab: (from: TabId, tab: CenterTab) => void
  /** The session a browser tab adds to; null follows the open chat. */
  setBrowserTarget: (id: TabId, sessionId: string | null) => void
}

export function createCenterSlice(
  storage: TokenStorage,
  newId: () => string = randomId
): StateCreator<AppState, [], [], CenterState> {
  return (set, get) => {
    let center: CenterLayout
    try {
      center = parseLayout(storage.getItem(CENTER_LAYOUT_KEY))
    } catch {
      center = DEFAULT_LAYOUT
    }

    function update(change: (layout: CenterLayout) => CenterLayout) {
      const current = get().center
      const next = change(current)
      if (next === current) return
      set({ center: next })
      try {
        storage.setItem(CENTER_LAYOUT_KEY, JSON.stringify(next))
      } catch {
        // Private browsing and full storage keep the layout for this page only.
      }
    }

    return {
      center,
      openCenterTab: (tab, options) => update((layout) => openTab(layout, tab, options)),
      focusCenterTab: (id) => update((layout) => focusTab(layout, id)),
      focusCenterGroup: (group) => update((layout) => focusGroup(layout, group)),
      dropCenterTab: (id) => update((layout) => closeTab(layout, id)),
      moveCenterTab: (id, group, index) => update((layout) => moveTab(layout, id, group, index)),
      splitCenterTab: (id, group, edge) => update((layout) => splitWith(layout, id, group, edge, newId)),
      resizeCenterSplit: (split, sizes) => update((layout) => resize(layout, split, sizes)),
      reconcileCenterTabs: (drop, add) => update((layout) => reconcileTabs(layout, drop, add)),
      bindCenterTab: (from, tab) => update((layout) => bindTab(layout, from, tab)),
      setBrowserTarget: (id, sessionId) => update((layout) => targetTab(layout, id, sessionId)),
    }
  }
}
