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
  pinTab,
  reconcileTabs,
  replaceTab,
  resize,
  splitWith,
  tabId,
  targetTab,
  worktreeKey,
  worktreeRef,
  type CenterLayout,
  type CenterTab,
  type DiffTarget,
  type Edge,
  type GroupId,
  type OpenOptions,
  type TabId,
  type WorktreeRef,
} from "@/center/model"
import { randomId } from "@/lib/random-id"
import type { AppState } from "@/store"
import type { TokenStorage } from "@/store/shell"

/** Where a file tab's editor scrolls to: a new `nonce` scrolls again to the same line. */
export interface Reveal {
  line: number
  nonce: number
}

export interface OpenFileOptions {
  line?: number
  /** Keeps the tab open rather than opening it as the preview. */
  pin?: boolean
}

export type DiffOptions = Pick<OpenFileOptions, "pin"> & { revision?: string; base?: string; from?: string }

/** The commit a graph tab selects and scrolls to: a new `nonce` does it again. */
export interface CommitReveal {
  commit: string
  nonce: number
}

/** The file the worktree's Files tree expands to, selects and scrolls to: a new `nonce` does it again. */
export interface PathReveal {
  path: string
  nonce: number
}

/** The tabs beside the chat, in groups the page splits and sizes, kept in
 * this browser for every session. */
export interface CenterState {
  center: CenterLayout
  reveal: Record<TabId, Reveal>
  revealCommit: Record<TabId, CommitReveal>
  /** Keyed by `worktreeKey`. */
  revealPath: Record<string, PathReveal>
  /** The file tab whose unsaved edits wait on the user before it closes. */
  closingTab: TabId | null
  openCenterTab: (tab: CenterTab, options?: OpenOptions) => void
  openFile: (worktree: WorktreeRef, path: string, options?: OpenFileOptions) => void
  openDiff: (worktree: WorktreeRef, path: string, target: DiffTarget, options?: DiffOptions) => void
  /** Opens the worktree's commit graph, or shows the one open, at `commit` when given. */
  openGraph: (worktree: WorktreeRef, commit?: string) => void
  openCommit: (worktree: WorktreeRef, id: string) => void
  /** Asks the worktree's Files tree to show `path`. */
  revealInFiles: (worktree: WorktreeRef, path: string) => void
  pinCenterTab: (id: TabId) => void
  replaceCenterTab: (from: TabId, tab: CenterTab) => void
  setClosingTab: (id: TabId | null) => void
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
      reveal: {},
      revealCommit: {},
      revealPath: {},
      closingTab: null,
      openCenterTab: (tab, options) => update((layout) => openTab(layout, tab, options)),
      openFile: (worktree, path, options = {}) => {
        const tab: CenterTab = { kind: "file", ...worktreeRef(worktree), path }
        update((layout) => openTab(layout, tab, { focus: true, preview: !options.pin }))
        if (options.line === undefined) return
        const id = tabId(tab)
        const nonce = (get().reveal[id]?.nonce ?? 0) + 1
        set({ reveal: { ...get().reveal, [id]: { line: options.line, nonce } } })
      },
      openDiff: (worktree, path, target, { pin, revision, base, from } = {}) =>
        update((layout) => openTab(layout, { kind: "diff", ...worktreeRef(worktree), path, target, ...(revision ? { revision } : {}), ...(base ? { base } : {}), ...(from ? { from } : {}) }, { focus: true, preview: !pin })),
      openGraph: (worktree, commit) => {
        const tab: CenterTab = { kind: "graph", ...worktreeRef(worktree) }
        update((layout) => openTab(layout, tab, { focus: true }))
        if (commit === undefined) return
        const id = tabId(tab)
        const nonce = (get().revealCommit[id]?.nonce ?? 0) + 1
        set({ revealCommit: { ...get().revealCommit, [id]: { commit, nonce } } })
      },
      openCommit: (worktree, id) => update((layout) => openTab(layout, { kind: "commit", ...worktreeRef(worktree), id }, { focus: true })),
      revealInFiles: (worktree, path) => {
        const key = worktreeKey(worktree)
        const nonce = (get().revealPath[key]?.nonce ?? 0) + 1
        set({ revealPath: { ...get().revealPath, [key]: { path, nonce } } })
      },
      pinCenterTab: (id) => update((layout) => pinTab(layout, id)),
      replaceCenterTab: (from, tab) => update((layout) => replaceTab(layout, from, tab)),
      setClosingTab: (id) => set({ closingTab: id }),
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
