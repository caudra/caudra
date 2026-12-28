import type { StateCreator } from "zustand/vanilla"
import { z } from "zod"

import {
  activeTab,
  bindOrOpenTab,
  bindTab,
  CENTER_LAYOUT_KEY,
  CENTER_LAYOUTS_KEY,
  closeTab,
  DEFAULT_LAYOUT,
  dropTabs,
  focusGroup,
  focusTab,
  groupOf,
  isIncognitoTab,
  isWorktreeTab,
  moveTab,
  newlyFocusedFile,
  openTab,
  parseLayout,
  keepLayout,
  keepTab,
  movedFiles,
  moveFileTabs,
  languageTab,
  parseLayouts,
  pinTab,
  placeChat,
  placeTab,
  reconcileTabs,
  replaceTab,
  resize,
  savedTabs,
  scopeKey,
  splitWith,
  storedLayouts,
  tabId,
  targetGroup,
  targetTab,
  unpinTab,
  untitledNonces,
  untitledTab,
  worktreeKey,
  worktreeRef,
  type CenterLayout,
  type CenterTab,
  type ChatPlacement,
  type ChatTab,
  type CompareFolders,
  type CompareSide,
  type DiffTarget,
  type DropPlacement,
  type Edge,
  type GroupId,
  type OpenOptions,
  type SavedLayout,
  type SavedLayouts,
  type TabId,
  type WorktreeRef,
} from "@/center/model"
import { nodeIdSchema, nodeOf, type NodeId } from "@/lib/node"
import { canonicalNodeKey } from "@/lib/node-id"
import { randomId } from "@/lib/random-id"
import type { SessionGroup, Worktree } from "@/projects/api"
import type { AppState } from "@/store"
import { storedGroup } from "@/store/sessions"
import type { TokenStorage } from "@/store/shell"
import type { OpenTarget } from "@/terminal/open"
import { CAUDRA_KINDS, type CaudraKind, type CaudraMount } from "@/workbench/schema"
import type { NewFileKind } from "@/workbench/new-file"
import { untitledDrafts, type UntitledDrafts } from "@/workbench/untitled"

export const LOOSE_WORKTREES_KEY = "caudra-loose-worktrees"
export const CAUDRA_MOUNTS_KEY = "caudra-mounts"

const looseSchema = z.record(
  z.string(),
  z.object({ id: z.string().min(1), root: z.string().min(1), branch: z.string().nullable(), node: nodeIdSchema })
)
const mountsSchema = z.record(
  z.string(),
  z.object({ id: z.string().min(1), root: z.string().min(1), kind: z.enum(CAUDRA_KINDS), node: nodeIdSchema })
)

/** One of Caudra's own directories, which the workbench serves as a worktree of its own. */
export type CaudraWorktree = Worktree & { kind: CaudraKind }

/** Where a file tab's editor scrolls to: a new `nonce` scrolls again to the same line. */
export interface Reveal {
  line: number
  column?: number
  nonce: number
}

/** How a tab opens. One opened from tab `source` opens elsewhere when it can,
 * so `source` stays in sight, and then takes the keyboard only when kept. */
export interface Placing {
  /** Keeps the tab open rather than opening it as the preview. */
  keep?: boolean
  source?: TabId
  /** Opens it in the pane after `source`'s, or in a new one split off. */
  side?: boolean
  /** Leaves the keyboard where it is. */
  background?: boolean
}

/** The kind of file the New file dialog creates, the pane it opens in, and the worktree it suggests. */
export type CreatingFile = { kind: NewFileKind; group: GroupId; worktree?: WorktreeRef }

export type OpenFileOptions = Placing & { line?: number; column?: number }

export type DiffOptions = Placing & { revision?: string; base?: string; from?: string; label?: string; folders?: CompareFolders }

export type CompareOptions = Placing & { direct?: boolean }

/** The commit a graph tab selects and scrolls to: a new `nonce` does it again. */
export interface CommitReveal {
  commit: string
  nonce: number
}

/** The conflict a merge tab scrolls to, by its place among the file's conflicts: a new `nonce` does it again. */
export interface ConflictReveal {
  index: number
  nonce: number
}

/** How a file tab shows a text format with a preview: the preview alone, it beside its editor, or the editor alone. */
export type TextView = "preview" | "split" | "source"

/** The place in a file's preview, by its fragment, that the preview scrolls to: a new `nonce` does it again. */
export interface FragmentReveal {
  fragment: string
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
  /** The file tabs that show their text in the editor rather than its preview. */
  sourceOpen: Record<TabId, boolean>
  /** How each file tab of a text format with a preview shows it, once the person chose. */
  textView: Record<TabId, TextView>
  /** The fragment each file tab's preview scrolls to. */
  previewFragment: Record<TabId, FragmentReveal>
  /** The `.typ` file tabs whose PDF preview is hidden; it shows beside the editor by default. */
  typstPreviewHidden: Record<TabId, boolean>
  /** A nonce per file tab that opens its editor's find panel whenever it changes. */
  find: Record<TabId, number>
  revealCommit: Record<TabId, CommitReveal>
  revealConflict: Record<TabId, ConflictReveal>
  /** Keyed by `worktreeKey`. */
  revealPath: Record<string, PathReveal>
  /** The tabs waiting on the user before they close, because closing them
   * loses unsaved edits or ends terminals. */
  closingTabs: TabId[] | null
  untitled: UntitledDrafts
  /** The untitled file the Save As dialog saves, closing its tab after when `close`. */
  savingAs: { id: TabId; close?: boolean } | null
  /** The kind of file the New file dialog creates, and the pane it opens in. */
  creatingFile: CreatingFile | null
  /** The language each editor tab shows, by name, once its editor loaded it. */
  shownLanguage: Record<TabId, string>
  /** The editor tab whose language the language picker sets. */
  choosingLanguage: TabId | null
  /** Folders outside every listed worktree that terminals opened files in,
   * keyed by `worktreeKey`, kept in this browser while a tab shows one. */
  looseWorktrees: Record<string, Worktree>
  /** Caudra's directories the Files panel listed or a tab shows, keyed by
   * `worktreeKey`, kept in this browser so a restored tab finds its own. */
  caudraMounts: Record<string, CaudraWorktree>
  /** The keys of the Caudra directories each worktree listed last, in the
   * order the panel stacks them, keyed by the worktree's `worktreeKey`. */
  caudraListings: Record<string, string[]>
  /** Keeps the Caudra directories the worktree `parent` lists. */
  setCaudraMounts: (parent: WorktreeRef, mounts: CaudraMount[]) => void
  /** Opens the file a program in terminal tab `terminal` on `node` asked
   * for, pinned, beside the terminal. */
  openFromTerminal: (terminal: TabId, node: NodeId, target: OpenTarget) => void
  openCenterTab: (tab: CenterTab, options?: OpenOptions) => void
  /** Opens a new untitled file in `group`, else the active pane, and focuses it. */
  openUntitled: (group?: GroupId) => void
  /** Sets the language of a file's editor, or lets its name decide when null. */
  setTabLanguage: (id: TabId, language: string | null) => void
  placeChat: (tab: ChatTab, placement: ChatPlacement) => void
  openFile: (worktree: WorktreeRef, path: string, options?: OpenFileOptions) => void
  /** Opens the files `paths` where they drop, kept, or moves the tabs of those open there. */
  dropFiles: (worktree: WorktreeRef, paths: string[], placement: DropPlacement) => void
  openDiff: (worktree: WorktreeRef, path: string, target: DiffTarget, options?: DiffOptions) => void
  /** Opens the worktree's commit graph, or shows the one open, at `commit` when given. */
  openGraph: (worktree: WorktreeRef, commit?: string) => void
  /** Opens the commit's tab, kept unless `keep` is false. */
  openCommit: (worktree: WorktreeRef, id: string, options?: Placing) => void
  /** Opens the conflicted file's merge editor, or shows the one open, at its `conflict`th conflict when given. */
  openMerge: (worktree: WorktreeRef, path: string, conflict?: number) => void
  /** Opens what `head` changed against `base`, kept unless `keep` is false. */
  openCompare: (worktree: WorktreeRef, base: CompareSide, head: CompareSide, options?: CompareOptions) => void
  /** Asks the worktree's Files tree to show `path`. */
  revealInFiles: (worktree: WorktreeRef, path: string) => void
  setSourceOpen: (id: TabId, open: boolean) => void
  setTextView: (id: TabId, view: TextView) => void
  /** Scrolls the preview of file tab `id` to `fragment`, again each call. */
  revealFragment: (id: TabId, fragment: string) => void
  setTypstPreviewHidden: (id: TabId, hidden: boolean) => void
  openFind: (id: TabId) => void
  keepCenterTab: (id: TabId) => void
  pinCenterTab: (id: TabId) => void
  unpinCenterTab: (id: TabId) => void
  replaceCenterTab: (from: TabId, tab: CenterTab) => void
  setClosingTabs: (ids: TabId[] | null) => void
  setSavingAs: (saving: { id: TabId; close?: boolean } | null) => void
  setCreatingFile: (creating: CreatingFile | null) => void
  setShownLanguage: (id: TabId, name: string) => void
  setChoosingLanguage: (id: TabId | null) => void
  focusCenterTab: (id: TabId) => void
  focusCenterGroup: (group: GroupId) => void
  /** Takes the tab out of the layout. What it shows stays open. */
  dropCenterTab: (id: TabId) => void
  moveCenterTab: (id: TabId, group: GroupId, index: number) => void
  splitCenterTab: (id: TabId, group: GroupId, edge: Edge) => void
  resizeCenterSplit: (split: string, sizes: number[]) => void
  /** Closes the tabs `drop` names in every scope's layout, and opens those of
   * `add` that no layout holds in the one shown. */
  reconcileCenterTabs: (drop: (tab: CenterTab) => boolean, add: CenterTab[]) => void
  /** Keeps every scope's file tabs of `worktree` on their files once the entry `from` moved to `to`,
   * each showing its file as it did. */
  moveFileTabs: (worktree: WorktreeRef, from: string, to: string) => void
  /** Focuses `tab` where it is open: in the layout shown, else in the layout
   * put aside that showed last, whose scope it picks. A tab no layout holds
   * opens in the shown one, after picking a row that lists `cwd` when given. */
  revealCenterTab: (tab: CenterTab & { node: NodeId }, cwd?: string) => void
  /** Puts the layout shown aside and shows the one of `scope`, with the tabs `kept` open, the last of them in front. */
  showScope: (scope: SessionGroup | null, kept?: CenterTab[]) => void
  /** Forgets the layouts of the scopes `gone` names, but never the one shown. */
  dropScopes: (gone: (scope: SessionGroup) => boolean) => void
  /** When the layout of `scope` was shown last, if this browser keeps one. */
  scopeShownAt: (scope: SessionGroup | null) => number | undefined
  bindCenterTab: (from: TabId, tab: CenterTab) => void
  /** Binds `from` to `tab`, or opens `tab` when `from` is already gone. */
  bindOrOpenCenterTab: (from: TabId, tab: CenterTab) => void
  /** The session a browser tab adds to; null follows the open chat. */
  setBrowserTarget: (id: TabId, sessionId: string | null) => void
}

function parseLoose(text: string | null): Record<string, Worktree> {
  if (text === null) return {}
  const parsed = looseSchema.parse(JSON.parse(text))
  return Object.fromEntries(Object.entries(parsed).map(([key, tree]) => [canonicalNodeKey(key), { ...tree, main: false, sessions: [] }]))
}

function parseMounts(text: string | null): Record<string, CaudraWorktree> {
  if (text === null) return {}
  const parsed = mountsSchema.parse(JSON.parse(text))
  return Object.fromEntries(Object.entries(parsed).map(([key, tree]) => [canonicalNodeKey(key), { ...tree, branch: null, main: false, sessions: [] }]))
}

function storedMount(tree: CaudraWorktree): z.input<typeof mountsSchema>[string] {
  const { id, root, kind } = tree
  return { id, root, kind, node: nodeOf(tree) }
}

export function createCenterSlice(
  storage: TokenStorage,
  tabStorage: TokenStorage = storage,
  newId: () => string = randomId,
  now: () => number = Date.now
): StateCreator<AppState, [], [], CenterState> {
  return (set, get) => {
    let scope = storedGroup(tabStorage, storage)
    /** The layouts kept for this page alone while storage refuses or drops them. */
    let unstored: SavedLayouts = {}
    const asideIncognito: Record<string, { tabs: Extract<CenterTab, { kind: "incognito" }>[]; shown: TabId | null }> = {}

    function savedLayouts(): SavedLayouts {
      try {
        const stored = storage.getItem(CENTER_LAYOUTS_KEY)
        return stored === null ? unstored : parseLayouts(stored)
      } catch {
        return unstored
      }
    }

    function keepLayouts(layouts: SavedLayouts) {
      unstored = layouts
      try {
        storage.setItem(CENTER_LAYOUTS_KEY, storedLayouts(layouts))
      } catch {
        // Private browsing and full storage keep the layouts for this page only.
      }
    }

    /** The one layout an earlier version kept becomes this scope's. */
    function upgradeLayout() {
      try {
        const single = storage.getItem(CENTER_LAYOUT_KEY)
        if (single === null || storage.getItem(CENTER_LAYOUTS_KEY) !== null) return
        keepLayouts(keepLayout({}, scope, parseLayout(single), now()))
        storage.removeItem(CENTER_LAYOUT_KEY)
      } catch {
        // Storage that refuses leaves the old layout where it is.
      }
    }

    upgradeLayout()
    const center = savedLayouts()[scopeKey(scope)]?.layout ?? DEFAULT_LAYOUT
    let looseWorktrees: Record<string, Worktree>
    try {
      looseWorktrees = parseLoose(storage.getItem(LOOSE_WORKTREES_KEY))
    } catch {
      looseWorktrees = {}
    }
    const untitled = untitledDrafts(storage, new Set(untitledNonces([...Object.values(center.tabs), ...savedTabs(savedLayouts())])))
    let caudraMounts: Record<string, CaudraWorktree>
    try {
      caudraMounts = parseMounts(storage.getItem(CAUDRA_MOUNTS_KEY))
    } catch {
      caudraMounts = {}
    }

    function update(change: (layout: CenterLayout) => CenterLayout) {
      const current = get().center
      const next = change(current)
      if (next === current) return
      set({ center: next })
      keepLayouts(keepLayout(savedLayouts(), scope, next, now()))
      const focused = newlyFocusedFile(current, next)
      if (focused !== null) get().recordRecentFile(focused)
      const shown = new Set(untitledNonces(Object.values(next.tabs)))
      const closed = untitledNonces(Object.values(current.tabs)).filter((nonce) => !shown.has(nonce))
      if (closed.length === 0) return
      const open = new Set(untitledNonces(everyTab()))
      for (const nonce of closed) if (!open.has(nonce)) get().untitled.drop(nonce)
    }

    function openPlaced(tab: CenterTab, { keep, source, side, background }: Placing) {
      update((layout) => {
        const placement = targetGroup(layout, source, side ? "side" : "beside")
        const origin = (source === undefined ? undefined : groupOf(layout, source)) ?? layout.activeGroup
        const away = !("group" in placement) || placement.group !== origin
        return placeTab(layout, tab, placement, { focus: !away || (!!keep && !background), show: true, preview: !keep }, newId)
      })
    }

    /** Every tab of the layout shown and of those put aside. */
    function everyTab(): CenterTab[] {
      return [...Object.values(get().center.tabs), ...savedTabs(savedLayouts())]
    }

    /** Changes every layout put aside, and answers them. */
    function updateAside(change: (layout: CenterLayout) => CenterLayout): CenterLayout[] {
      const layouts = savedLayouts()
      const aside = Object.entries(layouts).filter(([key]) => key !== scopeKey(scope))
      const changed = aside.map(([key, saved]): [string, SavedLayout] => [key, { ...saved, layout: change(saved.layout) }])
      if (changed.some(([, { layout }], index) => layout !== aside[index]![1].layout)) keepLayouts({ ...layouts, ...Object.fromEntries(changed) })
      return changed.map(([, { layout }]) => layout)
    }

    function reconcileCenterTabs(drop: (tab: CenterTab) => boolean, add: CenterTab[]) {
      const elsewhere = new Set(updateAside((layout) => reconcileTabs(layout, drop, [])).flatMap((layout) => Object.keys(layout.tabs)))
      update((layout) => reconcileTabs(layout, drop, add.filter((tab) => !elsewhere.has(tabId(tab)))))
    }

    return {
      center,
      reveal: {},
      sourceOpen: {},
      textView: {},
      previewFragment: {},
      typstPreviewHidden: {},
      find: {},
      revealCommit: {},
      revealConflict: {},
      revealPath: {},
      closingTabs: null,
      untitled,
      savingAs: null,
      creatingFile: null,
      shownLanguage: {},
      choosingLanguage: null,
      looseWorktrees,
      caudraMounts,
      caudraListings: {},
      setCaudraMounts: (parent, mounts) => {
        const node = parent.node
        const listed = Object.fromEntries(mounts.map(({ id, root, kind }): [string, CaudraWorktree] => {
          const tree: CaudraWorktree = { id, root, kind, branch: null, main: false, sessions: [], node }
          return [worktreeKey({ node, worktree: id }), tree]
        }))
        const caudraListings = { ...get().caudraListings, [worktreeKey(parent)]: Object.keys(listed) }
        const kept = new Set([...Object.values(caudraListings).flat(), ...everyTab().filter(isWorktreeTab).map(worktreeKey)])
        const next = Object.fromEntries(Object.entries({ ...get().caudraMounts, ...listed }).filter(([key]) => kept.has(key)))
        set({ caudraListings, caudraMounts: next })
        try {
          storage.setItem(CAUDRA_MOUNTS_KEY, JSON.stringify(Object.fromEntries(Object.entries(next).map(([key, tree]) => [key, storedMount(tree)]))))
        } catch {
          // Private browsing and full storage keep them for this page only.
        }
      },
      openFromTerminal: (terminal, node, target) => {
        const ref = { node, worktree: target.worktree }
        if (target.loose) {
          const key = worktreeKey(ref)
          const shown = new Set(everyTab().filter(isWorktreeTab).map(worktreeKey))
          const kept = Object.fromEntries(Object.entries(get().looseWorktrees).filter(([other]) => shown.has(other)))
          const next = { ...kept, [key]: { id: target.worktree, root: target.root, branch: target.branch, main: false, sessions: [], node } }
          set({ looseWorktrees: next })
          try {
            storage.setItem(LOOSE_WORKTREES_KEY, JSON.stringify(next))
          } catch {
            // Private browsing and full storage keep it for this page only.
          }
        }
        get().openFile(ref, target.path, {
          keep: true,
          source: terminal,
          line: target.line ?? undefined,
          column: target.column ?? undefined,
        })
      },
      openCenterTab: (tab, options) => update((layout) => openTab(layout, tab, options)),
      openUntitled: (group) => update((layout) => openTab(layout, untitledTab(everyTab(), newId()), { group, focus: true })),
      setTabLanguage: (id, language) => update((layout) => languageTab(layout, id, language)),
      placeChat: (tab, placement) => update((layout) => placeChat(layout, tab, placement, newId)),
      openFile: (worktree, path, { line, column, ...placing } = {}) => {
        const tab: CenterTab = { kind: "file", ...worktreeRef(worktree), path }
        openPlaced(tab, placing)
        if (line === undefined) return
        const id = tabId(tab)
        const nonce = (get().reveal[id]?.nonce ?? 0) + 1
        set({ reveal: { ...get().reveal, [id]: { line, column, nonce } } })
      },
      dropFiles: (worktree, paths, placement) => update((layout) => dropTabs(layout, paths.map((path) => ({ kind: "file", ...worktreeRef(worktree), path })), placement, newId)),
      openDiff: (worktree, path, target, { revision, base, from, label, folders, ...placing } = {}) =>
        openPlaced({ kind: "diff", ...worktreeRef(worktree), path, target, ...(revision ? { revision } : {}), ...(base ? { base } : {}), ...(from ? { from } : {}), ...(label ? { label } : {}), ...(folders ? { folders } : {}) }, placing),
      openCompare: (worktree, base, head, { direct, keep = true, ...placing } = {}) =>
        openPlaced({ kind: "compare", ...worktreeRef(worktree), base, head, ...(direct ? { direct } : {}) }, { keep, ...placing }),
      openGraph: (worktree, commit) => {
        const tab: CenterTab = { kind: "graph", ...worktreeRef(worktree) }
        update((layout) => openTab(layout, tab, { focus: true }))
        if (commit === undefined) return
        const id = tabId(tab)
        const nonce = (get().revealCommit[id]?.nonce ?? 0) + 1
        set({ revealCommit: { ...get().revealCommit, [id]: { commit, nonce } } })
      },
      openCommit: (worktree, id, { keep = true, ...placing } = {}) => openPlaced({ kind: "commit", ...worktreeRef(worktree), id }, { keep, ...placing }),
      openMerge: (worktree, path, conflict) => {
        const tab: CenterTab = { kind: "merge", ...worktreeRef(worktree), path }
        update((layout) => openTab(layout, tab, { focus: true }))
        if (conflict === undefined) return
        const id = tabId(tab)
        const nonce = (get().revealConflict[id]?.nonce ?? 0) + 1
        set({ revealConflict: { ...get().revealConflict, [id]: { index: conflict, nonce } } })
      },
      revealInFiles: (worktree, path) => {
        const key = worktreeKey(worktree)
        const nonce = (get().revealPath[key]?.nonce ?? 0) + 1
        set({ revealPath: { ...get().revealPath, [key]: { path, nonce } } })
      },
      setSourceOpen: (id, open) => set({ sourceOpen: { ...get().sourceOpen, [id]: open } }),
      setTextView: (id, view) => set({ textView: { ...get().textView, [id]: view } }),
      revealFragment: (id, fragment) => set({ previewFragment: { ...get().previewFragment, [id]: { fragment, nonce: (get().previewFragment[id]?.nonce ?? 0) + 1 } } }),
      setTypstPreviewHidden: (id, hidden) => set({ typstPreviewHidden: { ...get().typstPreviewHidden, [id]: hidden } }),
      openFind: (id) => set({ find: { ...get().find, [id]: (get().find[id] ?? 0) + 1 } }),
      keepCenterTab: (id) => update((layout) => keepTab(layout, id)),
      pinCenterTab: (id) => update((layout) => pinTab(layout, id)),
      unpinCenterTab: (id) => update((layout) => unpinTab(layout, id)),
      replaceCenterTab: (from, tab) => update((layout) => replaceTab(layout, from, tab)),
      setClosingTabs: (ids) => set({ closingTabs: ids }),
      setSavingAs: (savingAs) => set({ savingAs }),
      setCreatingFile: (creatingFile) => set({ creatingFile }),
      setShownLanguage: (id, name) => {
        if (get().shownLanguage[id] !== name) set({ shownLanguage: { ...get().shownLanguage, [id]: name } })
      },
      setChoosingLanguage: (choosingLanguage) => set({ choosingLanguage }),
      focusCenterTab: (id) => update((layout) => focusTab(layout, id)),
      focusCenterGroup: (group) => update((layout) => focusGroup(layout, group)),
      dropCenterTab: (id) => update((layout) => closeTab(layout, id)),
      moveCenterTab: (id, group, index) => update((layout) => moveTab(layout, id, group, index)),
      splitCenterTab: (id, group, edge) => update((layout) => splitWith(layout, id, group, edge, newId)),
      resizeCenterSplit: (split, sizes) => update((layout) => resize(layout, split, sizes)),
      reconcileCenterTabs,
      moveFileTabs: (worktree, from, to) => {
        const ids = new Map(movedFiles(everyTab(), worktree, from, to).map(([id, tab]) => [id, tabId(tab)]))
        if (ids.size === 0) return
        const follow = <T>(shown: Record<TabId, T>) => Object.fromEntries(Object.entries(shown).map(([id, value]) => [ids.get(id) ?? id, value]))
        set({ sourceOpen: follow(get().sourceOpen), textView: follow(get().textView), typstPreviewHidden: follow(get().typstPreviewHidden) })
        const move = (layout: CenterLayout) => moveFileTabs(layout, worktree, from, to)
        updateAside(move)
        update(move)
      },
      revealCenterTab: (tab, cwd) => {
        const id = tabId(tab)
        if (get().center.tabs[id] === undefined) {
          const holding = Object.values(savedLayouts())
            .filter((saved) => scopeKey(saved.scope) !== scopeKey(scope) && saved.layout.tabs[id] !== undefined)
            .reduce<SavedLayout | null>((last, saved) => (last === null || saved.used > last.used ? saved : last), null)
          if (holding !== null) get().pickProject(holding.scope)
          else if (cwd !== undefined) get().pickScopeAt(tab.node, cwd)
        }
        update((layout) => (layout.tabs[id] === undefined ? openTab(layout, tab, { focus: true }) : focusTab(layout, id)))
      },
      showScope: (next, kept = []) => {
        if (scopeKey(next) === scopeKey(scope)) return
        const leaving = get().center
        const layouts = keepLayout(savedLayouts(), scope, leaving, now())
        const hidden = Object.values(leaving.tabs).filter(isIncognitoTab)
        if (hidden.length > 0) asideIncognito[scopeKey(scope)] = { tabs: hidden, shown: isIncognitoTab(leaving.tabs[activeTab(leaving)]!) ? activeTab(leaving) : null }
        scope = next
        const stored = layouts[scopeKey(next)]?.layout ?? DEFAULT_LAYOUT
        const aside = asideIncognito[scopeKey(next)]
        delete asideIncognito[scopeKey(next)]
        const open = get().incognito.getState()
        const own = (aside?.tabs ?? [])
          .filter((tab) => open[tab.id] !== undefined)
          .reduce((shown, tab) => openTab(shown, tab, { focus: tabId(tab) === aside!.shown }), stored)
        const layout = kept.reduce((shown, tab) => openTab(shown, tab, { focus: true }), own)
        keepLayouts(keepLayout(layouts, next, layout, now()))
        set({ center: layout })
      },
      dropScopes: (gone) => {
        const layouts = savedLayouts()
        const kept = Object.entries(layouts).filter(([key, saved]) => key === scopeKey(scope) || saved.scope === null || !gone(saved.scope))
        if (kept.length < Object.keys(layouts).length) keepLayouts(Object.fromEntries(kept))
      },
      scopeShownAt: (other) => savedLayouts()[scopeKey(other)]?.used,
      bindCenterTab: (from, tab) => update((layout) => bindTab(layout, from, tab)),
      bindOrOpenCenterTab: (from, tab) => update((layout) => bindOrOpenTab(layout, from, tab)),
      setBrowserTarget: (id, sessionId) => update((layout) => targetTab(layout, id, sessionId)),
    }
  }
}
