import { z } from "zod"

import { APP_NAME } from "@/apps/name"
import { canonicalNodePath, nodeIdSchema, type NodeId } from "@/lib/node"
import { movedPath, within } from "@/lib/paths"
import type { SessionGroup } from "@/projects/api"

/** Where a browser kept its one layout before each scope had its own. */
export const CENTER_LAYOUT_KEY = "caudra-center-layout"
export const CENTER_LAYOUTS_KEY = "caudra-center-layouts"
export const MAX_SAVED_SCOPES = 32
export const MAX_GROUPS = 8
/** The key of the layout shown while no project or worktree is picked. */
export const ALL_SCOPE = "all"
const LAYOUT_VERSION = 2
const LAYOUTS_VERSION = 1
const SINGLE_CHAT_VERSION = 1
const SINGLE_CHAT_TAB = "chat"
const CHAT_PREFIX = "chat:"
const NEW_CHAT_PREFIX = "chat-new:"
const FIRST_CHAT_NONCE = "first"
const MAX_RECENT = 32
const FULL = 100
const HALF = 50
const MAIN_GROUP = "main"
const NEW_BROWSER_PREFIX = "browser-new:"
const INCOGNITO_PREFIX = "incognito:"
const UNTITLED_PREFIX = "untitled:"
const HOME_ID = "home"
export const UNTITLED = "Untitled"
/** The longest revision spec a compare tab keeps, as the server resolves none longer. */
export const MAX_REVISION_SPEC = 256
const WORKTREE_KINDS: ReadonlySet<string> = new Set(["file", "diff", "graph", "board", "commit", "merge", "compare", "merge-preview"])

export type TabId = string
export type GroupId = string
export type Orientation = "horizontal" | "vertical"
export type Edge = "left" | "right" | "top" | "bottom"

/** A checkout files and diffs come from, on the machine that listed it. */
export interface WorktreeRef {
  node: NodeId
  worktree: string
}

/** What a diff tab compares, or, for `revision`, the file as a commit left it, read-only. */
export type DiffTarget = "working" | "staged" | "commit" | "range" | "revision" | "compare"

/** One side of a comparison: the revision `rev` names, else the working tree,
 * whole or at the folder `path`. */
export interface CompareSide {
  rev?: string
  path?: string
}

export type CenterTab =
  /** The overview of what goes on in the scope, and where new sessions start. */
  | { kind: "home" }
  /** A session's chat, on the machine it was shown on. */
  | { kind: "chat"; session: string; node: NodeId }
  /** A chat yet to start, which asks where, beside `cwd` on `node` when given, offering `prompt` as its first. */
  | { kind: "chat-new"; nonce: string; node?: NodeId; cwd?: string; prompt?: string }
  | { kind: "incognito"; id: string }
  | { kind: "change-request"; host: string; repo: string; number: number }
  | { kind: "pull-requests"; host?: string; repo?: string }
  /** An app's UI, at the revision the server runs. */
  | { kind: "app"; app: string }
  | { kind: "terminal"; id: number; node: NodeId }
  /** The desktop of computer `name` on `node`. */
  | { kind: "computer"; node: NodeId; name: string }
  | { kind: "browser"; node: NodeId; project: string; page: string; target?: string }
  | { kind: "browser-new"; node: NodeId; project: string; nonce: string; target?: string; incognito?: true }
  /** `language` names the language the user picked for the editor over the one its name suggests. */
  | ({ kind: "file"; path: string; language?: string } & WorktreeRef)
  /** A file not saved anywhere yet, its text kept in this browser, titled
   * `Untitled-<number>`, in the language the user picked when `language`. */
  | { kind: "untitled"; nonce: string; number: number; language?: string }
  /** A commit diff, or a file at a commit, names the commit as its `revision`;
   * a range diff runs from `base` to `revision`. A renamed file's diff reads
   * its old side at `from`. A compare diff reads `base` against `revision`,
   * each the working tree when absent, names them as `label`, and steps
   * through the files that changed between its `folders`. */
  | ({ kind: "diff"; path: string; target: DiffTarget; revision?: string; base?: string; from?: string; label?: string; folders?: CompareFolders } & WorktreeRef)
  | ({ kind: "graph" } & WorktreeRef)
  /** The personal board of the worktree's repository. */
  | ({ kind: "board" } & WorktreeRef)
  /** One commit: its message and every file's change. */
  | ({ kind: "commit"; id: string } & WorktreeRef)
  /** A conflicted file's three-way merge. */
  | ({ kind: "merge"; path: string } & WorktreeRef)
  /** What `head` changed against `base`, by the names they had when it opened,
   * which it reads again on each refresh. Two whole revisions compare from
   * where they met, unless `direct`. */
  | ({ kind: "compare"; base: CompareSide; head: CompareSide; direct?: true } & WorktreeRef)
  /** One file as merging commit `head` into commit `base` would leave it, read-only. */
  | ({ kind: "merge-preview"; path: string; from?: string; base: string; head: string; baseLabel: string; headLabel: string } & WorktreeRef)

/** The folders a compare diff's two sides list their changed files in, the whole tree when empty. */
export type CompareFolders = { base: string; head: string }

export type WorktreeTab = Extract<CenterTab, { kind: "file" | "diff" | "graph" | "board" | "commit" | "merge" | "compare" | "merge-preview" }>
export type ChatTab = Extract<CenterTab, { kind: "chat" }>

/** Where a session's chat shows when the page shows it:
 * - `route`: the address only, the tabs as they are
 * - `follow`: the address changed, so its tab comes to the front unless it
 *   is the focused chat already, else the focused chat shows it
 * - `retarget`: its tab comes to the front, else the focused chat shows it
 * - `tab`: its tab comes to the front, else the focused chat shows it when
 *   it is a new chat, else a new tab opens
 * - `group`: in that pane, at `index` among its tabs when given
 * - `split`: in a new pane on the `split` edge of pane `beside`
 * - `bind`: in place of the new chat tab that started it
 * - `background`: nowhere, leaving the address and the tabs as they are */
export type ChatPlacement =
  | "route"
  | "background"
  | "follow"
  | "retarget"
  | "tab"
  | DropPlacement
  | { bind: TabId }

export interface TabGroup {
  tabs: TabId[]
  active: TabId
  /** Most recently shown first, so closing a tab shows the one shown before it. */
  recent: TabId[]
  /** The tab the next file opened here replaces, until it is kept. */
  preview?: TabId
  /** How many of the first tabs are pinned. Bulk closing skips them, and
   * other tabs open after them. */
  pinned?: number
}

export type LayoutNode =
  | { kind: "group"; id: GroupId }
  | { kind: "split"; id: string; orientation: Orientation; children: LayoutNode[]; sizes: number[] }

export interface CenterLayout {
  version: typeof LAYOUT_VERSION
  root: LayoutNode
  groups: Record<GroupId, TabGroup>
  tabs: Record<TabId, CenterTab>
  activeGroup: GroupId
  /** The panes by when they were last active, latest first, once the
   * active pane has changed. */
  recentGroups?: GroupId[]
  /** The chat tab focused last, whose session the address names. */
  chat: TabId | null
}

/** Where a tab opens: in a pane, or in a new pane split off `beside`. */
export type TabPlacement = { group: GroupId } | { split: Edge; beside: GroupId }

/** Where a tab drops: in a pane, at `index` among its tabs when given, or in a new pane split off `beside`. */
export type DropPlacement = { group: GroupId; index?: number } | { split: Edge; beside: GroupId }

/** The tab every layout holds once, pinned first in its pane, which never closes or moves. */
export const HOME: CenterTab = { kind: "home" }
export const HOME_TAB = tabId(HOME)
const FIRST_CHAT: CenterTab = { kind: "chat-new", nonce: FIRST_CHAT_NONCE }
const FIRST_CHAT_TAB = tabId(FIRST_CHAT)

export const DEFAULT_LAYOUT: CenterLayout = {
  version: LAYOUT_VERSION,
  root: { kind: "group", id: MAIN_GROUP },
  groups: { [MAIN_GROUP]: { tabs: [HOME_TAB], active: HOME_TAB, recent: [HOME_TAB], pinned: 1 } },
  tabs: { [HOME_TAB]: HOME },
  activeGroup: MAIN_GROUP,
  chat: null,
}

/** A layout put aside for the sidebar row `scope`, or for every project
 * when null, and when it was shown last. */
export interface SavedLayout {
  scope: SessionGroup | null
  layout: CenterLayout
  used: number
}

/** The layouts this browser keeps, by {@link scopeKey}. */
export type SavedLayouts = Record<string, SavedLayout>

/** Tells a project row from its main checkout's row, which share a root. */
export function scopeKey(scope: SessionGroup | null): string {
  return scope === null ? ALL_SCOPE : scope.sessions
}

/** `layouts` with `layout` kept for `scope`, less the ones shown longest
 * ago beyond {@link MAX_SAVED_SCOPES}. */
export function keepLayout(layouts: SavedLayouts, scope: SessionGroup | null, layout: CenterLayout, used: number): SavedLayouts {
  const key = scopeKey(scope)
  const others = Object.entries(layouts)
    .filter(([other]) => other !== key)
    .sort(([, a], [, b]) => b.used - a.used)
    .slice(0, MAX_SAVED_SCOPES - 1)
  return Object.fromEntries([[key, { scope, layout: withoutIncognito(layout), used }], ...others])
}

/** Every tab some layout in `layouts` holds. */
export function savedTabs(layouts: SavedLayouts): CenterTab[] {
  return Object.values(layouts).flatMap(({ layout }) => Object.values(layout.tabs))
}

export function chatTab(session: string, node: NodeId): ChatTab {
  return { kind: "chat", session, node }
}

export function chatTabId(session: string): TabId {
  return `${CHAT_PREFIX}${encodeURIComponent(session)}`
}

export function isChatTab(tab: CenterTab | undefined): tab is Extract<CenterTab, { kind: "chat" | "chat-new" }> {
  return tab?.kind === "chat" || tab?.kind === "chat-new"
}

/** The sessions whose chats their panes show now. */
export function shownSessions(layout: CenterLayout): string[] {
  return Object.values(layout.groups).flatMap(({ active }) => {
    const tab = layout.tabs[active]
    return tab?.kind === "chat" ? [tab.session] : []
  })
}

/** The session the focused chat shows, or null for a new chat or none. */
export function focusedSession(layout: CenterLayout): string | null {
  const tab = layout.chat === null ? undefined : layout.tabs[layout.chat]
  return tab?.kind === "chat" ? tab.session : null
}

export function browserProjectKey(node: NodeId, project: string): string {
  return `${node}/${encodeURIComponent(project)}`
}

export function worktreeKey({ node, worktree }: WorktreeRef): string {
  return [node, worktree].map(encodeURIComponent).join("/")
}

export function isWorktreeTab(tab: CenterTab): tab is WorktreeTab {
  return WORKTREE_KINDS.has(tab.kind)
}

function compareSideKey({ rev, path }: CompareSide): string {
  return `${encodeURIComponent(rev ?? "")}:${encodeURIComponent(path ?? "")}`
}

function diffRevisions({ target, base, revision }: Extract<CenterTab, { kind: "diff" }>): string {
  if (target === "compare") return `@${base ?? ""}..${revision ?? ""}`
  return revision ? `@${base ? `${base}..` : ""}${revision}` : ""
}

export function worktreeRef({ node, worktree }: WorktreeRef): WorktreeRef {
  return { node, worktree }
}

export function tabId(tab: CenterTab): TabId {
  switch (tab.kind) {
    case "home":
      return HOME_ID
    case "chat":
      return chatTabId(tab.session)
    case "chat-new":
      return `${NEW_CHAT_PREFIX}${tab.nonce}`
    case "incognito":
      return `${INCOGNITO_PREFIX}${tab.id}`
    case "change-request":
      return `change-request:${encodeURIComponent(tab.host)}/${encodeURIComponent(tab.repo)}/${tab.number}`
    case "pull-requests":
      return `pull-requests:${encodeURIComponent(tab.host?.toLowerCase() ?? "")}/${encodeURIComponent(tab.repo ?? "")}`
    case "app":
      return `app:${tab.app}`
    case "terminal":
      return `terminal:${tab.node}/${tab.id}`
    case "computer":
      return `computer:${tab.node}/${encodeURIComponent(tab.name)}`
    case "browser":
      return `browser:${browserProjectKey(tab.node, tab.project)}/${encodeURIComponent(tab.page)}`
    case "browser-new":
      return `${NEW_BROWSER_PREFIX}${tab.nonce}`
    case "untitled":
      return `${UNTITLED_PREFIX}${tab.nonce}`
    case "file":
      return `file:${worktreeKey(tab)}/${tab.path}`
    case "diff":
      return `diff:${worktreeKey(tab)}/${tab.target}${diffRevisions(tab)}/${tab.target === "compare" && tab.from ? `${encodeURIComponent(tab.from)}:` : ""}${tab.path}`
    case "graph":
      return `graph:${worktreeKey(tab)}`
    case "board":
      return `board:${worktreeKey(tab)}`
    case "commit":
      return `commit:${worktreeKey(tab)}/${tab.id}`
    case "merge":
      return `merge:${worktreeKey(tab)}/${tab.path}`
    case "compare":
      return `compare:${worktreeKey(tab)}/${tab.direct ? ".." : "..."}/${compareSideKey(tab.base)}/${compareSideKey(tab.head)}`
    case "merge-preview":
      return `merge-preview:${worktreeKey(tab)}/${tab.base}...${tab.head}/${tab.path}`
  }
}

/** The groups in the order the tree shows them, left to right and top to bottom. */
export function groupOrder(node: LayoutNode): GroupId[] {
  return node.kind === "group" ? [node.id] : node.children.flatMap(groupOrder)
}

/** The group in the top right corner, which the right panel opens beside. */
export function topRightGroup(node: LayoutNode): GroupId {
  if (node.kind === "group") return node.id
  return topRightGroup(node.orientation === "horizontal" ? node.children.at(-1)! : node.children[0]!)
}

export function groupOf(layout: CenterLayout, id: TabId): GroupId | undefined {
  return Object.keys(layout.groups).find((group) => layout.groups[group]!.tabs.includes(id))
}

/** Every tab in the order the tree shows them, for a screen that shows one group. */
export function flatTabs(layout: CenterLayout): TabId[] {
  return groupOrder(layout.root).flatMap((group) => layout.groups[group]!.tabs)
}

/** The panes, the active one first, then by when they were last active,
 * then in the order the tree shows them. */
function groupsByRecency(layout: CenterLayout): GroupId[] {
  return [...new Set([layout.activeGroup, ...(layout.recentGroups ?? []), ...groupOrder(layout.root)])]
}

/** Where a tab opened from tab `source` goes, so `source` stays in sight:
 * - `beside`: the pane active last other than `source`'s, else `source`'s
 *   own, or the active pane when `source` is not open
 * - `side`: the pane after `source`'s, or after the active one when `source`
 *   is not open, else a new pane split off to its right, else that pane */
export function targetGroup(layout: CenterLayout, source: TabId | undefined, place: "beside" | "side"): TabPlacement {
  const own = source === undefined ? undefined : groupOf(layout, source)
  if (place === "beside") return { group: own === undefined ? layout.activeGroup : (groupsByRecency(layout).find((group) => group !== own) ?? own) }
  const origin = own ?? layout.activeGroup
  const order = groupOrder(layout.root)
  const next = order[order.indexOf(origin) + 1]
  if (next !== undefined) return { group: next }
  return order.length < MAX_GROUPS ? { split: "right", beside: origin } : { group: origin }
}

/** Opens `tab` as `placement` says, or where it is open already. A new
 * pane takes it kept, and becomes the active one only when `focus`. */
export function placeTab(layout: CenterLayout, tab: CenterTab, placement: TabPlacement, options: OpenOptions, newId: () => string): CenterLayout {
  if ("group" in placement) return openTab(layout, tab, { ...options, group: placement.group })
  if (layout.tabs[tabId(tab)] !== undefined) return openTab(layout, tab, options)
  const split = splitWith(openTab(layout, tab, { group: placement.beside }), tabId(tab), placement.beside, placement.split, newId)
  return options.focus ? split : focusGroup(split, layout.activeGroup)
}

export function activeTab(layout: CenterLayout): TabId {
  return layout.groups[layout.activeGroup]!.active
}

/** The file tab `after` focuses and keeps, when `before` did not already. A preview is not kept. */
export function newlyFocusedFile(before: CenterLayout, after: CenterLayout): Extract<CenterTab, { kind: "file" }> | null {
  const id = activeTab(after)
  const tab = after.tabs[id]
  if (tab?.kind !== "file" || after.groups[after.activeGroup]!.preview === id) return null
  return activeTab(before) === id && before.groups[before.activeGroup]!.preview !== id ? null : tab
}

function remember(recent: TabId[], id: TabId): TabId[] {
  return [id, ...recent.filter((other) => other !== id)].slice(0, MAX_RECENT)
}

function withGroup(layout: CenterLayout, group: GroupId, update: TabGroup): CenterLayout {
  return { ...layout, groups: { ...layout.groups, [group]: update } }
}

function isChatId(layout: CenterLayout, id: TabId): boolean {
  return isChatTab(layout.tabs[id])
}

/** Keeps `chat` naming the chat focused last: the active pane's shown tab
 * when it is a chat, else the one it named while it is open, else the
 * active pane's chat shown last, else the first chat. */
function settleChat(layout: CenterLayout): CenterLayout {
  const shown = activeTab(layout)
  const chat = isChatId(layout, shown)
    ? shown
    : layout.chat !== null && isChatId(layout, layout.chat)
      ? layout.chat
      : (layout.groups[layout.activeGroup]!.recent.find((id) => isChatId(layout, id)) ?? flatTabs(layout).find((id) => isChatId(layout, id)) ?? null)
  return chat === layout.chat ? layout : { ...layout, chat }
}

/** Makes `group` the active pane, remembering it as the pane active last. */
function activate(layout: CenterLayout, group: GroupId): CenterLayout {
  return { ...layout, activeGroup: group, recentGroups: [...new Set([group, layout.activeGroup, ...(layout.recentGroups ?? [])])] }
}

export function focusGroup(layout: CenterLayout, group: GroupId): CenterLayout {
  return layout.groups[group] && layout.activeGroup !== group ? settleChat(activate(layout, group)) : layout
}

/** Brings `id` to the front of its pane, leaving the active pane as it is. */
function showTab(layout: CenterLayout, id: TabId): CenterLayout {
  const group = groupOf(layout, id)
  if (group === undefined || layout.groups[group]!.active === id) return layout
  const current = layout.groups[group]!
  return settleChat(withGroup(layout, group, { ...current, active: id, recent: remember(current.recent, id) }))
}

export function focusTab(layout: CenterLayout, id: TabId): CenterLayout {
  const group = groupOf(layout, id)
  return group === undefined ? layout : focusGroup(showTab(layout, id), group)
}

export interface OpenOptions {
  group?: GroupId
  focus?: boolean
  /** Brings it to the front of its pane without making that pane the active one. */
  show?: boolean
  /** Opens it in the group's preview tab, which the next preview replaces.
   * Without it, a preview tab it is already in is kept. */
  preview?: boolean
}

/** Adds `tab` after the shown tab of the active group, or of `group`, unless
 * it is open already. Either way it comes to the front when `focus` or `show`. */
export function openTab(layout: CenterLayout, tab: CenterTab, options: OpenOptions = {}): CenterLayout {
  const id = tabId(tab)
  const reveal = (opened: CenterLayout) => (options.focus ? focusTab(opened, id) : options.show ? showTab(opened, id) : opened)
  if (layout.tabs[id] !== undefined) return reveal(options.preview ? layout : keepTab(layout, id))
  const group = options.group !== undefined && layout.groups[options.group] ? options.group : layout.activeGroup
  const current = layout.groups[group]!
  if (options.preview && current.preview !== undefined) return reveal(renameTab(layout, current.preview, id, tab))
  const index = Math.max(current.tabs.indexOf(current.active) + 1, pinnedCount(current))
  const tabs = [...current.tabs.slice(0, index), id, ...current.tabs.slice(index)]
  const opened = withGroup({ ...layout, tabs: { ...layout.tabs, [id]: tab } }, group, options.preview ? { ...current, tabs, preview: id } : { ...current, tabs })
  return reveal(settleChat(opened))
}

/** Keeps `id` open when the next preview opens. */
export function keepTab(layout: CenterLayout, id: TabId): CenterLayout {
  const group = groupOf(layout, id)
  if (group === undefined || layout.groups[group]!.preview !== id) return layout
  return withGroup(layout, group, withoutPreview(layout.groups[group]!))
}

function withoutPreview({ preview: _preview, ...group }: TabGroup): TabGroup {
  return group
}

export function pinnedCount(group: TabGroup): number {
  return group.pinned ?? 0
}

function withPinned({ pinned: _pinned, ...group }: TabGroup, pinned: number): TabGroup {
  return pinned > 0 ? { ...group, pinned } : group
}

export function isPinned(layout: CenterLayout, id: TabId): boolean {
  const group = groupOf(layout, id)
  return group !== undefined && layout.groups[group]!.tabs.indexOf(id) < pinnedCount(layout.groups[group]!)
}

/** Pins `id`: it moves after the group's other pinned tabs and is kept. */
export function pinTab(layout: CenterLayout, id: TabId): CenterLayout {
  const group = groupOf(layout, id)
  if (group === undefined || isPinned(layout, id)) return layout
  const current = keepTab(layout, id).groups[group]!
  const pinned = pinnedCount(current)
  const without = current.tabs.filter((other) => other !== id)
  return withGroup(layout, group, withPinned({ ...current, tabs: [...without.slice(0, pinned), id, ...without.slice(pinned)] }, pinned + 1))
}

/** Unpins `id`: it moves to the first place after the pinned tabs. */
export function unpinTab(layout: CenterLayout, id: TabId): CenterLayout {
  const group = groupOf(layout, id)
  if (group === undefined || id === HOME_TAB || !isPinned(layout, id)) return layout
  const current = layout.groups[group]!
  const pinned = pinnedCount(current) - 1
  const without = current.tabs.filter((other) => other !== id)
  return withGroup(layout, group, withPinned({ ...current, tabs: [...without.slice(0, pinned), id, ...without.slice(pinned)] }, pinned))
}

export type CloseScope = "others" | "right" | "saved" | "all"

/** The tabs of `id`'s group that a bulk close closes: never a pinned tab,
 * and for `saved`, none that `unsaved` names. */
export function closeTargets(layout: CenterLayout, id: TabId, scope: CloseScope, unsaved: (id: TabId) => boolean = () => false): TabId[] {
  const group = groupOf(layout, id)
  if (group === undefined) return []
  const current = layout.groups[group]!
  const index = current.tabs.indexOf(id)
  const chosen: Record<CloseScope, (other: TabId, position: number) => boolean> = {
    others: (other) => other !== id,
    right: (_, position) => position > index,
    saved: (other) => !unsaved(other),
    all: () => true,
  }
  return current.tabs.filter((other, position) => position >= pinnedCount(current) && chosen[scope](other, position))
}

/** Gives `from` the identity of `tab` where it stands: its place, focus,
 * pin and whether it is the preview. */
function renameTab(layout: CenterLayout, from: TabId, id: TabId, tab: CenterTab): CenterLayout {
  const rename = (other: TabId) => (other === from ? id : other)
  const groups = Object.fromEntries(
    Object.entries(layout.groups).map(([group, current]) => {
      const renamed: TabGroup = { ...current, tabs: current.tabs.map(rename), active: rename(current.active), recent: current.recent.map(rename) }
      return [group, current.preview === undefined ? renamed : { ...renamed, preview: rename(current.preview) }]
    })
  )
  const tabs = { ...layout.tabs, [id]: tab }
  delete tabs[from]
  return settleChat({ ...layout, groups, tabs, chat: layout.chat === null ? null : rename(layout.chat) })
}

/** Shows `tab` in place of `from`, keeping its place, focus and preview, or
 * shows the copy of `tab` already open and closes `from`. */
export function replaceTab(layout: CenterLayout, from: TabId, tab: CenterTab): CenterLayout {
  const id = tabId(tab)
  if (layout.tabs[from] === undefined || from === id || from === HOME_TAB) return layout
  if (layout.tabs[id] !== undefined) return focusTab(closeTab(layout, from), id)
  return renameTab(layout, from, id, tab)
}

function clampIndex(index: number, length: number): number {
  return Math.max(0, Math.min(index, length))
}

/** Takes `id` out of its group, leaving its record, and drops the group it emptied. */
function detach(layout: CenterLayout, id: TabId): CenterLayout {
  const group = groupOf(layout, id)
  if (group === undefined) return layout
  const current = layout.groups[group]!
  const tabs = current.tabs.filter((other) => other !== id)
  if (tabs.length === 0) return removeGroup(layout, group)
  const recent = current.recent.filter((other) => other !== id && tabs.includes(other))
  const index = current.tabs.indexOf(id)
  const active = current.active !== id ? current.active : (recent[0] ?? tabs[Math.min(index, tabs.length - 1)]!)
  const kept = withPinned({ tabs, active, recent: remember(recent, active) }, pinnedCount(current) - (index < pinnedCount(current) ? 1 : 0))
  return withGroup(layout, group, current.preview === undefined || current.preview === id ? kept : { ...kept, preview: current.preview })
}

/** Closes `id`, unless it is Home. */
export function closeTab(layout: CenterLayout, id: TabId): CenterLayout {
  if (layout.tabs[id] === undefined || id === HOME_TAB) return layout
  const detached = detach(layout, id)
  const tabs = { ...detached.tabs }
  delete tabs[id]
  return settleChat({ ...detached, tabs })
}

function removeGroup(layout: CenterLayout, group: GroupId): CenterLayout {
  const root = prune(layout.root, (id) => id !== group)
  if (root === null) return layout
  const groups = { ...layout.groups }
  delete groups[group]
  const recentGroups = layout.recentGroups?.filter((other) => other !== group)
  const activeGroup = layout.activeGroup === group ? (recentGroups?.[0] ?? groupOrder(root)[0]!) : layout.activeGroup
  return { ...layout, root, groups, activeGroup, ...(recentGroups && { recentGroups }) }
}

/** Moves `id` into `group` at `index`, or reorders it there, and keeps it.
 * Within its group it ends up pinned when it lands among the pinned tabs.
 * Into another group a pinned tab stays pinned, and another one pins only
 * when dropped among that group's pinned tabs. Home stays where it is, and
 * a tab dropped before it lands after it. */
export function moveTab(layout: CenterLayout, id: TabId, group: GroupId, index: number): CenterLayout {
  const source = groupOf(layout, id)
  if (source === undefined || !layout.groups[group] || id === HOME_TAB) return layout
  const wasPinned = isPinned(layout, id)
  const first = (tabs: TabId[]) => Number(tabs[0] === HOME_TAB)
  if (source === group) {
    const current = keepTab(layout, id).groups[group]!
    const pinned = pinnedCount(current)
    const without = current.tabs.filter((other) => other !== id)
    const at = Math.max(first(without), clampIndex(index > current.tabs.indexOf(id) ? index - 1 : index, without.length))
    const tabs = [...without.slice(0, at), id, ...without.slice(at)]
    const nowPinned = at < pinned
    return focusTab(withGroup(layout, group, withPinned({ ...current, tabs }, pinned + Number(nowPinned) - Number(wasPinned))), id)
  }
  const detached = detach(layout, id)
  const target = detached.groups[group]!
  const pinned = pinnedCount(target)
  const dropped = Math.max(first(target.tabs), clampIndex(index, target.tabs.length))
  const at = wasPinned ? Math.min(dropped, pinned) : dropped
  const tabs = [...target.tabs.slice(0, at), id, ...target.tabs.slice(at)]
  return focusTab(withGroup(detached, group, withPinned({ ...target, tabs }, at < pinned || wasPinned ? pinned + 1 : pinned)), id)
}

/** Splits `target` on `edge`, putting `id` in the new group beside it. A
 * split that already runs that way takes the new group beside `target`,
 * which gives it half its room. */
export function splitWith(layout: CenterLayout, id: TabId, target: GroupId, edge: Edge, newId: () => string): CenterLayout {
  const source = groupOf(layout, id)
  const targetGroup = layout.groups[target]
  if (source === undefined || targetGroup === undefined || id === HOME_TAB) return layout
  if (Object.keys(layout.groups).length >= MAX_GROUPS) return layout
  if (source === target && targetGroup.tabs.length === 1) return layout
  const detached = detach(layout, id)
  const group = newId()
  const orientation: Orientation = edge === "left" || edge === "right" ? "horizontal" : "vertical"
  const before = edge === "left" || edge === "top"
  const leaf: LayoutNode = { kind: "group", id: group }
  const root = insertBeside(detached.root, target, leaf, orientation, before, newId)
  const groups = { ...detached.groups, [group]: withPinned({ tabs: [id], active: id, recent: [id] }, Number(isPinned(layout, id))) }
  return settleChat(activate({ ...detached, root, groups }, group))
}

/** Opens `tab` where it drops, kept and focused, or moves it there when it is open. */
export function dropTab(layout: CenterLayout, tab: CenterTab, placement: DropPlacement, newId: () => string): CenterLayout {
  const id = tabId(tab)
  const open = layout.tabs[id] !== undefined
  if ("group" in placement) {
    const { group, index } = placement
    if (index === undefined) return open && groupOf(layout, id) !== group ? moveTab(layout, id, group, layout.groups[group]!.tabs.length) : openTab(layout, tab, { group, focus: true })
    if (open) return moveTab(layout, id, group, index)
    const opened = openTab(layout, tab, { group })
    return moveTab(opened, id, group, index > opened.groups[group]!.tabs.indexOf(id) ? index + 1 : index)
  }
  const opened = open ? layout : openTab(layout, tab, { group: placement.beside })
  const split = splitWith(opened, id, placement.beside, placement.split, newId)
  return split === opened ? focusTab(opened, id) : split
}

/** Drops `tabs` as {@link dropTab} does the first, each next one right after the one before. */
export function dropTabs(layout: CenterLayout, tabs: CenterTab[], placement: DropPlacement, newId: () => string): CenterLayout {
  let next = layout
  let place = placement
  for (const tab of tabs) {
    next = dropTab(next, tab, place, newId)
    const group = groupOf(next, tabId(tab))!
    place = { group, index: next.groups[group]!.tabs.indexOf(tabId(tab)) + 1 }
  }
  return next
}

/** Shows the chat `tab` as `placement` says. */
export function placeChat(layout: CenterLayout, tab: ChatTab, placement: ChatPlacement, newId: () => string): CenterLayout {
  if (placement === "route" || placement === "background") return layout
  const id = tabId(tab)
  if (typeof placement === "object") {
    if ("bind" in placement) {
      return layout.tabs[placement.bind] === undefined ? placeChat(layout, tab, "tab", newId) : focusTab(bindTab(layout, placement.bind, tab), id)
    }
    return layout.groups["group" in placement ? placement.group : placement.beside] ? dropTab(layout, tab, placement, newId) : placeChat(layout, tab, "tab", newId)
  }
  if (layout.tabs[id] !== undefined) return placement === "follow" && layout.chat === id ? layout : focusTab(layout, id)
  if (layout.chat !== null && (placement !== "tab" || layout.tabs[layout.chat]?.kind === "chat-new")) {
    return focusTab(replaceTab(layout, layout.chat, tab), id)
  }
  return openTab(layout, tab, { focus: true })
}

function insertBeside(
  node: LayoutNode,
  target: GroupId,
  leaf: LayoutNode,
  orientation: Orientation,
  before: boolean,
  newId: () => string
): LayoutNode {
  if (node.kind === "group") {
    if (node.id !== target) return node
    return { kind: "split", id: newId(), orientation, children: before ? [leaf, node] : [node, leaf], sizes: [HALF, HALF] }
  }
  const index = node.children.findIndex((child) => child.kind === "group" && child.id === target)
  if (index >= 0 && node.orientation === orientation) {
    const half = node.sizes[index]! / 2
    const at = before ? index : index + 1
    const sizes = node.sizes.map((size, position) => (position === index ? half : size))
    return {
      ...node,
      children: [...node.children.slice(0, at), leaf, ...node.children.slice(at)],
      sizes: [...sizes.slice(0, at), half, ...sizes.slice(at)],
    }
  }
  return { ...node, children: node.children.map((child) => insertBeside(child, target, leaf, orientation, before, newId)) }
}

/** The tree without the groups `keep` refuses: an emptied split goes, a
 * split left with one child becomes that child, and a split inside one that
 * runs the same way joins it. */
function prune(node: LayoutNode, keep: (group: GroupId) => boolean): LayoutNode | null {
  if (node.kind === "group") return keep(node.id) ? node : null
  const children: LayoutNode[] = []
  const sizes: number[] = []
  node.children.forEach((child, index) => {
    const kept = prune(child, keep)
    if (kept === null) return
    const size = node.sizes[index]!
    if (kept.kind === "split" && kept.orientation === node.orientation) {
      children.push(...kept.children)
      sizes.push(...kept.sizes.map((inner) => (inner * size) / FULL))
    } else {
      children.push(kept)
      sizes.push(size)
    }
  })
  if (children.length === 0) return null
  if (children.length === 1) return children[0]!
  return { ...node, children, sizes: normalizeSizes(sizes) }
}

function normalizeSizes(sizes: number[]): number[] {
  const total = sizes.reduce((sum, size) => sum + size, 0)
  if (!(total > 0) || sizes.some((size) => !Number.isFinite(size) || size <= 0)) return sizes.map(() => FULL / sizes.length)
  return sizes.map((size) => (size * FULL) / total)
}

export function resize(layout: CenterLayout, split: string, sizes: number[]): CenterLayout {
  const apply = (node: LayoutNode): LayoutNode => {
    if (node.kind === "group") return node
    if (node.id === split) return sizes.length === node.children.length ? { ...node, sizes: normalizeSizes(sizes) } : node
    return { ...node, children: node.children.map(apply) }
  }
  return { ...layout, root: apply(layout.root) }
}

/** Sets the session a browser tab adds to, or lets it follow the open chat
 * when `target` is null. */
export function targetTab(layout: CenterLayout, id: TabId, target: string | null): CenterLayout {
  const tab = layout.tabs[id]
  if ((tab?.kind !== "browser" && tab?.kind !== "browser-new") || (tab.target ?? null) === target) return layout
  const { target: _previous, ...rest } = tab
  return { ...layout, tabs: { ...layout.tabs, [id]: target === null ? rest : { ...rest, target } } }
}

/** A new untitled file, numbered with the lowest number no tab in `tabs` holds. */
export function untitledTab(tabs: CenterTab[], nonce: string): Extract<CenterTab, { kind: "untitled" }> {
  const taken = new Set(tabs.flatMap((tab) => (tab.kind === "untitled" ? [tab.number] : [])))
  let number = 1
  while (taken.has(number)) number++
  return { kind: "untitled", nonce, number }
}

export function untitledNonces(tabs: CenterTab[]): string[] {
  return tabs.flatMap((tab) => (tab.kind === "untitled" ? [tab.nonce] : []))
}

export function untitledTitle({ number }: { number: number }): string {
  return `${UNTITLED}-${number}`
}

/** Sets the language the editor of `id` uses, or lets its name decide when `language` is null. */
export function languageTab(layout: CenterLayout, id: TabId, language: string | null): CenterLayout {
  const tab = layout.tabs[id]
  if ((tab?.kind !== "file" && tab?.kind !== "untitled") || (tab.language ?? null) === language) return layout
  const { language: _previous, ...rest } = tab
  return { ...layout, tabs: { ...layout.tabs, [id]: language === null ? rest : { ...rest, language } } }
}

/** Gives the placeholder `from` the identity of the page it created, keeping
 * its place, focus and target. A copy discovery opened first closes. */
export function bindTab(layout: CenterLayout, from: TabId, created: CenterTab): CenterLayout {
  const id = tabId(created)
  const placeholder = layout.tabs[from]
  if (placeholder === undefined || from === id) return layout
  const tab = placeholder.kind === "browser-new" && placeholder.target !== undefined && created.kind === "browser" ? { ...created, target: placeholder.target } : created
  return renameTab(layout.tabs[id] === undefined ? layout : closeTab(layout, id), from, id, tab)
}

/** Keeps the file tabs of `worktree` on their files once the entry `from` moved to `to`. A tab
 * already open at a file's new place closes. */
export function moveFileTabs(layout: CenterLayout, worktree: WorktreeRef, from: string, to: string): CenterLayout {
  return movedFiles(Object.values(layout.tabs), worktree, from, to).reduce((next, [id, tab]) => bindTab(next, id, tab), layout)
}

/** The file tabs among `tabs` that moving the entry `from` to `to` moves, by their ids, as they are after. */
export function movedFiles(tabs: CenterTab[], worktree: WorktreeRef, from: string, to: string): [TabId, CenterTab][] {
  const key = worktreeKey(worktree)
  return tabs.flatMap((tab): [TabId, CenterTab][] =>
    tab.kind === "file" && worktreeKey(tab) === key && within(from, tab.path) ? [[tabId(tab), { ...tab, path: movedPath(tab.path, from, to) }]] : []
  )
}

/** Like {@link bindTab}, but opens `created` focused when `from` is already gone. */
export function bindOrOpenTab(layout: CenterLayout, from: TabId, created: CenterTab): CenterLayout {
  return layout.tabs[from] === undefined ? openTab(layout, created, { focus: true }) : bindTab(layout, from, created)
}

/** Closes the tabs `drop` names and opens `add` behind the shown ones. */
export function reconcileTabs(layout: CenterLayout, drop: (tab: CenterTab) => boolean, add: CenterTab[]): CenterLayout {
  let next = layout
  for (const [id, tab] of Object.entries(layout.tabs)) if (drop(tab)) next = closeTab(next, id)
  for (const tab of add) next = openTab(next, tab)
  return next
}

const commitId = z.string().regex(/^[0-9a-f]+$/)
const worktreeRefFields = { node: nodeIdSchema, worktree: z.string().min(1) }
const worktreeFields = { ...worktreeRefFields, path: z.string().min(1) }
const compareSide = z.strictObject({ rev: z.string().min(1).max(MAX_REVISION_SPEC).optional(), path: z.string().min(1).optional() })
const tabSchema = z.discriminatedUnion("kind", [
  z.strictObject({ kind: z.literal("home") }),
  z.strictObject({ kind: z.literal("chat"), session: z.string().min(1), node: nodeIdSchema }),
  z.strictObject({ kind: z.literal("chat-new"), nonce: z.string().min(1), node: nodeIdSchema.optional(), cwd: z.string().min(1).optional(), prompt: z.string().optional() }),
  z.strictObject({ kind: z.literal("incognito"), id: z.string().min(1) }),
  z.strictObject({ kind: z.literal("change-request"), host: z.string().min(1), repo: z.string().min(1), number: z.number().int().positive() }),
  z.strictObject({ kind: z.literal("pull-requests"), host: z.string().min(1).optional(), repo: z.string().min(1).optional() }).refine(tab => !tab.repo || !!tab.host),
  z.strictObject({ kind: z.literal("app"), app: z.string().regex(APP_NAME) }),
  z.strictObject({ kind: z.literal("terminal"), id: z.number().int().nonnegative(), node: nodeIdSchema }),
  z.strictObject({ kind: z.literal("computer"), node: nodeIdSchema, name: z.string().min(1) }),
  z.strictObject({ kind: z.literal("browser"), node: nodeIdSchema, project: z.string().min(1), page: z.string().min(1), target: z.string().min(1).optional() }),
  z.strictObject({ kind: z.literal("browser-new"), node: nodeIdSchema, project: z.string().min(1), nonce: z.string().min(1), target: z.string().min(1).optional(), incognito: z.literal(true).optional() }),
  z.strictObject({ kind: z.literal("file"), ...worktreeFields, language: z.string().min(1).optional() }),
  z.strictObject({ kind: z.literal("untitled"), nonce: z.string().min(1), number: z.number().int().positive(), language: z.string().min(1).optional() }),
  z.strictObject({
    kind: z.literal("diff"), ...worktreeFields, target: z.enum(["working", "staged", "commit", "range", "revision", "compare"]), revision: commitId.optional(), base: commitId.optional(), from: z.string().min(1).optional(),
    label: z.string().min(1).optional(), folders: z.strictObject({ base: z.string(), head: z.string() }).optional(),
  }),
  z.strictObject({ kind: z.literal("graph"), ...worktreeRefFields }),
  z.strictObject({ kind: z.literal("board"), ...worktreeRefFields }),
  z.strictObject({ kind: z.literal("commit"), ...worktreeRefFields, id: commitId }),
  z.strictObject({ kind: z.literal("merge"), ...worktreeFields }),
  z.strictObject({ kind: z.literal("compare"), ...worktreeRefFields, base: compareSide, head: compareSide, direct: z.literal(true).optional() }),
  z.strictObject({
    kind: z.literal("merge-preview"), ...worktreeFields, from: z.string().min(1).optional(), base: commitId, head: commitId, baseLabel: z.string().min(1), headLabel: z.string().min(1),
  }),
])
const nodeSchema: z.ZodType<LayoutNode> = z.lazy(() =>
  z.union([
    z.strictObject({ kind: z.literal("group"), id: z.string().min(1) }),
    z.strictObject({
      kind: z.literal("split"),
      id: z.string().min(1),
      orientation: z.enum(["horizontal", "vertical"]),
      children: z.array(nodeSchema).min(1),
      sizes: z.array(z.number()),
    }),
  ])
)
const layoutSchema = z.strictObject({
  version: z.literal(LAYOUT_VERSION),
  root: nodeSchema,
  groups: z.record(
    z.string(),
    z.strictObject({ tabs: z.array(z.string()), active: z.string(), recent: z.array(z.string()), preview: z.string().optional(), pinned: z.number().int().positive().optional() })
  ),
  tabs: z.record(z.string(), tabSchema),
  activeGroup: z.string(),
  recentGroups: z.array(z.string()).optional(),
  chat: z.string().nullable().optional(),
})

/** A layout from before chats were tabs of their own, its one chat tab a
 * new chat that the session the address names then fills. */
function upgradeSingleChat(stored: unknown): unknown {
  const layout = stored as { version?: unknown; groups: Record<string, Partial<TabGroup>>; tabs: Record<TabId, unknown> }
  if (layout?.version !== SINGLE_CHAT_VERSION) return stored
  const rename = (id: TabId) => (id === SINGLE_CHAT_TAB ? FIRST_CHAT_TAB : id)
  const groups = Object.fromEntries(
    Object.entries(layout.groups).map(([group, { tabs, recent, active, preview, ...rest }]) => [
      group,
      { ...rest, tabs: tabs?.map(rename), recent: recent?.map(rename), active: active && rename(active), ...(preview === undefined ? {} : { preview: rename(preview) }) },
    ])
  )
  const tabs = Object.fromEntries(Object.entries(layout.tabs).map(([id, tab]) => (id === SINGLE_CHAT_TAB ? [FIRST_CHAT_TAB, FIRST_CHAT] : [id, tab])))
  return { ...layout, version: LAYOUT_VERSION, groups, tabs }
}

/** `stored` less the process of its node it named, which tabs and scopes
 * saved before the hub routed each session to its holder did. */
function withoutInstance(stored: unknown): unknown {
  if (stored === null || typeof stored !== "object" || !("instance" in stored)) return stored
  const { instance: _, ...rest } = stored
  return rest
}

function withoutInstances(stored: unknown): unknown {
  const layout = stored as { tabs?: unknown } | null
  if (layout?.tabs === null || typeof layout?.tabs !== "object") return stored
  return { ...layout, tabs: Object.fromEntries(Object.entries(layout.tabs).map(([id, tab]) => [id, withoutInstance(tab)])) }
}

/** The layout `text` holds, repaired to keep every rule the operations
 * keep, or the default one. A placeholder for a page never made goes, since
 * opening it again would make another page. */
export function parseLayout(text: string | null): CenterLayout {
  if (text === null) return DEFAULT_LAYOUT
  try {
    return repairLayout(JSON.parse(text))
  } catch {
    return DEFAULT_LAYOUT
  }
}

const scopeSchema = z.preprocess(withoutInstance, z.strictObject({ root: z.string().min(1), sessions: z.string().min(1), node: nodeIdSchema.optional() }))
const layoutsSchema = z.strictObject({
  version: z.literal(LAYOUTS_VERSION),
  sets: z.record(z.string(), z.strictObject({ scope: scopeSchema.nullable(), layout: z.unknown(), used: z.number() })),
})

/** The layouts `text` holds, each repaired as {@link parseLayout} does, at
 * most {@link MAX_SAVED_SCOPES} of them, or none. */
export function parseLayouts(text: string | null): SavedLayouts {
  if (text === null) return {}
  let parsed: z.infer<typeof layoutsSchema>
  try {
    const result = layoutsSchema.safeParse(JSON.parse(text))
    if (!result.success) return {}
    parsed = result.data
  } catch {
    return {}
  }
  const layouts: SavedLayouts = {}
  const kept = Object.values(parsed.sets)
    .sort((a, b) => b.used - a.used)
    .slice(0, MAX_SAVED_SCOPES)
  for (const { scope: stored, layout, used } of kept) {
    const scope = stored && { ...stored, sessions: canonicalNodePath(stored.sessions) }
    layouts[scopeKey(scope)] ??= { scope, layout: repairLayout(layout), used }
  }
  return layouts
}

export function isIncognitoTab(tab: CenterTab): tab is Extract<CenterTab, { kind: "incognito" }> {
  return tab.kind === "incognito"
}

function withoutIncognito(layout: CenterLayout): CenterLayout {
  return reconcileTabs(layout, isIncognitoTab, [])
}

export function storedLayouts(layouts: SavedLayouts): string {
  const sets = Object.fromEntries(Object.entries(layouts).map(([key, saved]) => [key, { ...saved, layout: withoutIncognito(saved.layout) }]))
  return JSON.stringify({ version: LAYOUTS_VERSION, sets })
}

function repairLayout(stored: unknown): CenterLayout {
  let parsed: z.infer<typeof layoutSchema>
  try {
    const result = layoutSchema.safeParse(withoutInstances(upgradeSingleChat(stored)))
    if (!result.success) return DEFAULT_LAYOUT
    parsed = result.data
  } catch {
    return DEFAULT_LAYOUT
  }
  const tabs: Record<TabId, CenterTab> = {}
  const groups: Record<GroupId, TabGroup> = {}
  /** The id the tab saved under `key` has now, which a key saved before node ids took their `node_` form lacks. */
  const idOf = (key: TabId | undefined) => {
    const tab = key === undefined ? undefined : parsed.tabs[key]
    return tab && tabId(tab)
  }
  for (const group of groupOrder(parsed.root)) {
    const stored = parsed.groups[group]
    if (stored === undefined || groups[group] !== undefined) continue
    const kept: TabId[] = []
    let pinned = 0
    stored.tabs.forEach((key, index) => {
      const tab = parsed.tabs[key]
      if (tab === undefined || tab.kind === "browser-new" || tab.kind === "incognito") return
      const id = tabId(tab)
      if (tabs[id] !== undefined) return
      tabs[id] = tab
      kept.push(id)
      if (index < (stored.pinned ?? 0)) pinned++
    })
    if (kept.length === 0) continue
    const recent = stored.recent.map(idOf).filter((id): id is TabId => id !== undefined && kept.includes(id))
    const storedActive = idOf(stored.active)
    const active = storedActive !== undefined && kept.includes(storedActive) ? storedActive : (recent[0] ?? kept[0]!)
    const repaired = withPinned({ tabs: kept, active, recent: remember(recent, active) }, pinned)
    const preview = idOf(stored.preview)
    groups[group] = preview !== undefined && kept.indexOf(preview) >= pinned ? { ...repaired, preview } : repaired
  }
  const placed = new Set<GroupId>()
  const placeOnce = (group: GroupId) => {
    if (groups[group] === undefined || placed.has(group)) return false
    placed.add(group)
    return true
  }
  const root = prune(repairSizes(parsed.root), placeOnce)
  if (root === null || Object.keys(groups).length > MAX_GROUPS) return DEFAULT_LAYOUT
  const recentGroups = parsed.recentGroups && [...new Set(parsed.recentGroups)].filter((group) => groups[group] !== undefined)
  const activeGroup = groups[parsed.activeGroup] ? parsed.activeGroup : (recentGroups?.[0] ?? groupOrder(root)[0]!)
  return settleChat(withHome({ version: LAYOUT_VERSION, root, groups, tabs, activeGroup, ...(recentGroups && { recentGroups }), chat: parsed.chat ?? null }))
}

/** `layout` with Home first and pinned in the pane that holds it, else in the first pane. */
function withHome(layout: CenterLayout): CenterLayout {
  const group = groupOf(layout, HOME_TAB) ?? groupOrder(layout.root)[0]!
  const current = layout.groups[group]!
  const pinned = pinnedCount(current)
  if (current.tabs[0] === HOME_TAB && pinned > 0) return layout
  const index = current.tabs.indexOf(HOME_TAB)
  const homePinned = index >= 0 && index < pinned
  const tabs = [HOME_TAB, ...current.tabs.filter((id) => id !== HOME_TAB)]
  const recent = current.recent.includes(HOME_TAB) ? current.recent : [...current.recent.slice(0, MAX_RECENT - 1), HOME_TAB]
  const { preview, ...rest } = withPinned({ ...current, tabs, recent }, pinned + Number(!homePinned))
  const repaired = preview === undefined || preview === HOME_TAB ? rest : { ...rest, preview }
  return { ...withGroup(layout, group, repaired), tabs: { ...layout.tabs, [HOME_TAB]: HOME } }
}

function repairSizes(node: LayoutNode): LayoutNode {
  if (node.kind === "group") return node
  const sizes = node.sizes.length === node.children.length ? node.sizes : node.children.map(() => FULL / node.children.length)
  return { ...node, children: node.children.map(repairSizes), sizes: normalizeSizes(sizes) }
}
