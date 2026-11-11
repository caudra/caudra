import { z } from "zod"

import { nodeIdSchema, type NodeId } from "@/lib/node"

export const CENTER_LAYOUT_KEY = "caudra-center-layout"
export const CHAT_TAB = "chat"
export const MAX_GROUPS = 8
const LAYOUT_VERSION = 1
const MAX_RECENT = 32
const FULL = 100
const HALF = 50
const MAIN_GROUP = "main"
const NEW_BROWSER_PREFIX = "browser-new:"

export type TabId = string
export type GroupId = string
export type Orientation = "horizontal" | "vertical"
export type Edge = "left" | "right" | "top" | "bottom"

/** A checkout files and diffs come from, on the machine and instance that listed it. */
export interface WorktreeRef {
  node: NodeId
  instance?: string
  worktree: string
}

/** What a diff tab compares, or, for `revision`, the file as a commit left it, read-only. */
export type DiffTarget = "working" | "staged" | "commit" | "range" | "revision"

export type CenterTab =
  | { kind: "chat" }
  | { kind: "change-request"; host: string; repo: string; number: number }
  | { kind: "terminal"; id: number; node: NodeId }
  | { kind: "browser"; node: NodeId; project: string; page: string; target?: string }
  | { kind: "browser-new"; node: NodeId; project: string; nonce: string; target?: string }
  | ({ kind: "file"; path: string } & WorktreeRef)
  /** A commit diff, or a file at a commit, names the commit as its `revision`;
   * a range diff runs from `base` to `revision`. A renamed file's diff reads
   * its old side at `from`. */
  | ({ kind: "diff"; path: string; target: DiffTarget; revision?: string; base?: string; from?: string } & WorktreeRef)
  | ({ kind: "graph" } & WorktreeRef)
  /** One commit: its message and every file's change. */
  | ({ kind: "commit"; id: string } & WorktreeRef)
  /** A conflicted file's three-way merge. */
  | ({ kind: "merge"; path: string } & WorktreeRef)

export type WorktreeTab = Extract<CenterTab, { kind: "file" | "diff" | "graph" | "commit" | "merge" }>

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
}

export const DEFAULT_LAYOUT: CenterLayout = {
  version: LAYOUT_VERSION,
  root: { kind: "group", id: MAIN_GROUP },
  groups: { [MAIN_GROUP]: { tabs: [CHAT_TAB], active: CHAT_TAB, recent: [CHAT_TAB] } },
  tabs: { [CHAT_TAB]: { kind: "chat" } },
  activeGroup: MAIN_GROUP,
}

export function browserProjectKey(node: NodeId, project: string): string {
  return `${node}/${encodeURIComponent(project)}`
}

export function worktreeKey({ node, instance, worktree }: WorktreeRef): string {
  return [node, instance ?? "", worktree].map(encodeURIComponent).join("/")
}

export function isWorktreeTab(tab: CenterTab): tab is WorktreeTab {
  return tab.kind === "file" || tab.kind === "diff" || tab.kind === "graph" || tab.kind === "commit" || tab.kind === "merge"
}

export function worktreeRef({ node, instance, worktree }: WorktreeRef): WorktreeRef {
  return instance === undefined ? { node, worktree } : { node, instance, worktree }
}

export function tabId(tab: CenterTab): TabId {
  switch (tab.kind) {
    case "chat":
      return CHAT_TAB
    case "change-request":
      return `change-request:${encodeURIComponent(tab.host)}/${encodeURIComponent(tab.repo)}/${tab.number}`
    case "terminal":
      return `terminal:${tab.node}/${tab.id}`
    case "browser":
      return `browser:${browserProjectKey(tab.node, tab.project)}/${encodeURIComponent(tab.page)}`
    case "browser-new":
      return `${NEW_BROWSER_PREFIX}${tab.nonce}`
    case "file":
      return `file:${worktreeKey(tab)}/${tab.path}`
    case "diff":
      return `diff:${worktreeKey(tab)}/${tab.target}${tab.revision ? `@${tab.base ? `${tab.base}..` : ""}${tab.revision}` : ""}/${tab.path}`
    case "graph":
      return `graph:${worktreeKey(tab)}`
    case "commit":
      return `commit:${worktreeKey(tab)}/${tab.id}`
    case "merge":
      return `merge:${worktreeKey(tab)}/${tab.path}`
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

/** Where a tab opened from tab `id` goes, so `id` stays in sight: the
 * active group unless `id` is in it, else the first other group, else its
 * own. */
export function groupBeside(layout: CenterLayout, id: TabId): GroupId {
  const own = groupOf(layout, id)
  if (own !== layout.activeGroup) return layout.activeGroup
  return groupOrder(layout.root).find((group) => group !== own) ?? own
}

export function activeTab(layout: CenterLayout): TabId {
  return layout.groups[layout.activeGroup]!.active
}

function remember(recent: TabId[], id: TabId): TabId[] {
  return [id, ...recent.filter((other) => other !== id)].slice(0, MAX_RECENT)
}

function withGroup(layout: CenterLayout, group: GroupId, update: TabGroup): CenterLayout {
  return { ...layout, groups: { ...layout.groups, [group]: update } }
}

export function focusGroup(layout: CenterLayout, group: GroupId): CenterLayout {
  return layout.groups[group] && layout.activeGroup !== group ? { ...layout, activeGroup: group } : layout
}

export function focusTab(layout: CenterLayout, id: TabId): CenterLayout {
  const group = groupOf(layout, id)
  if (group === undefined) return layout
  const current = layout.groups[group]!
  if (current.active === id && layout.activeGroup === group) return layout
  return { ...withGroup(layout, group, { ...current, active: id, recent: remember(current.recent, id) }), activeGroup: group }
}

export interface OpenOptions {
  group?: GroupId
  focus?: boolean
  /** Opens it in the group's preview tab, which the next preview replaces.
   * Without it, a preview tab it is already in is kept. */
  preview?: boolean
}

/** Adds `tab` after the shown tab of the active group, or of `group`, unless
 * it is open already. Either way it comes to the front when `focus`. */
export function openTab(layout: CenterLayout, tab: CenterTab, options: OpenOptions = {}): CenterLayout {
  const id = tabId(tab)
  if (layout.tabs[id] !== undefined) {
    const kept = options.preview ? layout : keepTab(layout, id)
    return options.focus ? focusTab(kept, id) : kept
  }
  const group = options.group !== undefined && layout.groups[options.group] ? options.group : layout.activeGroup
  const current = layout.groups[group]!
  if (options.preview && current.preview !== undefined) {
    const replaced = renameTab(layout, current.preview, id, tab)
    return options.focus ? focusTab(replaced, id) : replaced
  }
  const index = Math.max(current.tabs.indexOf(current.active) + 1, pinnedCount(current))
  const tabs = [...current.tabs.slice(0, index), id, ...current.tabs.slice(index)]
  const opened = withGroup({ ...layout, tabs: { ...layout.tabs, [id]: tab } }, group, options.preview ? { ...current, tabs, preview: id } : { ...current, tabs })
  return options.focus ? focusTab(opened, id) : opened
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
  if (group === undefined || !isPinned(layout, id)) return layout
  const current = layout.groups[group]!
  const pinned = pinnedCount(current) - 1
  const without = current.tabs.filter((other) => other !== id)
  return withGroup(layout, group, withPinned({ ...current, tabs: [...without.slice(0, pinned), id, ...without.slice(pinned)] }, pinned))
}

export type CloseScope = "others" | "right" | "saved" | "all"

/** The tabs of `id`'s group that a bulk close closes: never a pinned tab or
 * the chat, and for `saved`, none that `unsaved` names. */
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
  return current.tabs.filter((other, position) => position >= pinnedCount(current) && other !== CHAT_TAB && chosen[scope](other, position))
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
  return { ...layout, groups, tabs }
}

/** Shows `tab` in place of `from`, keeping its place, focus and preview, or
 * shows the copy of `tab` already open and closes `from`. */
export function replaceTab(layout: CenterLayout, from: TabId, tab: CenterTab): CenterLayout {
  const id = tabId(tab)
  if (layout.tabs[from] === undefined || from === id) return layout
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

/** Closes `id`. Chat never closes. */
export function closeTab(layout: CenterLayout, id: TabId): CenterLayout {
  if (id === CHAT_TAB || layout.tabs[id] === undefined) return layout
  const detached = detach(layout, id)
  const tabs = { ...detached.tabs }
  delete tabs[id]
  return { ...detached, tabs }
}

function removeGroup(layout: CenterLayout, group: GroupId): CenterLayout {
  const root = prune(layout.root, (id) => id !== group)
  if (root === null) return layout
  const groups = { ...layout.groups }
  delete groups[group]
  const activeGroup = layout.activeGroup === group ? groupOrder(root)[0]! : layout.activeGroup
  return { ...layout, root, groups, activeGroup }
}

/** Moves `id` into `group` at `index`, or reorders it there, and keeps it.
 * Within its group it ends up pinned when it lands among the pinned tabs.
 * Into another group a pinned tab stays pinned, and another one pins only
 * when dropped among that group's pinned tabs. */
export function moveTab(layout: CenterLayout, id: TabId, group: GroupId, index: number): CenterLayout {
  const source = groupOf(layout, id)
  if (source === undefined || !layout.groups[group]) return layout
  const wasPinned = isPinned(layout, id)
  if (source === group) {
    const current = keepTab(layout, id).groups[group]!
    const pinned = pinnedCount(current)
    const without = current.tabs.filter((other) => other !== id)
    const at = clampIndex(index > current.tabs.indexOf(id) ? index - 1 : index, without.length)
    const tabs = [...without.slice(0, at), id, ...without.slice(at)]
    const nowPinned = at < pinned
    return focusTab(withGroup(layout, group, withPinned({ ...current, tabs }, pinned + Number(nowPinned) - Number(wasPinned))), id)
  }
  const detached = detach(layout, id)
  const target = detached.groups[group]!
  const pinned = pinnedCount(target)
  const at = wasPinned ? Math.min(clampIndex(index, target.tabs.length), pinned) : clampIndex(index, target.tabs.length)
  const tabs = [...target.tabs.slice(0, at), id, ...target.tabs.slice(at)]
  return focusTab(withGroup(detached, group, withPinned({ ...target, tabs }, at < pinned || wasPinned ? pinned + 1 : pinned)), id)
}

/** Splits `target` on `edge`, putting `id` in the new group beside it. A
 * split that already runs that way takes the new group beside `target`,
 * which gives it half its room. */
export function splitWith(layout: CenterLayout, id: TabId, target: GroupId, edge: Edge, newId: () => string): CenterLayout {
  const source = groupOf(layout, id)
  const targetGroup = layout.groups[target]
  if (source === undefined || targetGroup === undefined) return layout
  if (Object.keys(layout.groups).length >= MAX_GROUPS) return layout
  if (source === target && targetGroup.tabs.length === 1) return layout
  const detached = detach(layout, id)
  const group = newId()
  const orientation: Orientation = edge === "left" || edge === "right" ? "horizontal" : "vertical"
  const before = edge === "left" || edge === "top"
  const leaf: LayoutNode = { kind: "group", id: group }
  const root = insertBeside(detached.root, target, leaf, orientation, before, newId)
  const groups = { ...detached.groups, [group]: withPinned({ tabs: [id], active: id, recent: [id] }, Number(isPinned(layout, id))) }
  return { ...detached, root, groups, activeGroup: group }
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

/** Gives the placeholder `from` the identity of the page it created, keeping
 * its place, focus and target. A copy discovery opened first closes. */
export function bindTab(layout: CenterLayout, from: TabId, created: CenterTab): CenterLayout {
  const id = tabId(created)
  const placeholder = layout.tabs[from]
  if (placeholder === undefined || from === id) return layout
  const tab = placeholder.kind === "browser-new" && placeholder.target !== undefined && created.kind === "browser" ? { ...created, target: placeholder.target } : created
  return renameTab(layout.tabs[id] === undefined ? layout : closeTab(layout, id), from, id, tab)
}

/** Closes the tabs `drop` names and opens `add` behind the shown ones. */
export function reconcileTabs(layout: CenterLayout, drop: (tab: CenterTab) => boolean, add: CenterTab[]): CenterLayout {
  let next = layout
  for (const [id, tab] of Object.entries(layout.tabs)) if (drop(tab)) next = closeTab(next, id)
  for (const tab of add) next = openTab(next, tab)
  return next
}

const commitId = z.string().regex(/^[0-9a-f]+$/)
const worktreeRefFields = { node: nodeIdSchema, instance: z.string().min(1).optional(), worktree: z.string().min(1) }
const worktreeFields = { ...worktreeRefFields, path: z.string().min(1) }
const tabSchema = z.discriminatedUnion("kind", [
  z.strictObject({ kind: z.literal("chat") }),
  z.strictObject({ kind: z.literal("change-request"), host: z.string().min(1), repo: z.string().min(1), number: z.number().int().positive() }),
  z.strictObject({ kind: z.literal("terminal"), id: z.number().int().nonnegative(), node: nodeIdSchema }),
  z.strictObject({ kind: z.literal("browser"), node: nodeIdSchema, project: z.string().min(1), page: z.string().min(1), target: z.string().min(1).optional() }),
  z.strictObject({ kind: z.literal("browser-new"), node: nodeIdSchema, project: z.string().min(1), nonce: z.string().min(1), target: z.string().min(1).optional() }),
  z.strictObject({ kind: z.literal("file"), ...worktreeFields }),
  z.strictObject({ kind: z.literal("diff"), ...worktreeFields, target: z.enum(["working", "staged", "commit", "range", "revision"]), revision: commitId.optional(), base: commitId.optional(), from: z.string().min(1).optional() }),
  z.strictObject({ kind: z.literal("graph"), ...worktreeRefFields }),
  z.strictObject({ kind: z.literal("commit"), ...worktreeRefFields, id: commitId }),
  z.strictObject({ kind: z.literal("merge"), ...worktreeFields }),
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
})

/** The layout `text` holds, repaired to keep every rule the operations
 * keep, or the default one. A placeholder for a page never made goes, since
 * opening it again would make another page. */
export function parseLayout(text: string | null): CenterLayout {
  if (text === null) return DEFAULT_LAYOUT
  let parsed: z.infer<typeof layoutSchema>
  try {
    const result = layoutSchema.safeParse(JSON.parse(text))
    if (!result.success) return DEFAULT_LAYOUT
    parsed = result.data
  } catch {
    return DEFAULT_LAYOUT
  }
  const tabs: Record<TabId, CenterTab> = {}
  const groups: Record<GroupId, TabGroup> = {}
  for (const group of groupOrder(parsed.root)) {
    const stored = parsed.groups[group]
    if (stored === undefined || groups[group] !== undefined) continue
    const kept = stored.tabs.filter((id) => {
      const tab = parsed.tabs[id]
      if (tab === undefined || tab.kind === "browser-new" || tabs[id] !== undefined || tabId(tab) !== id) return false
      tabs[id] = tab
      return true
    })
    if (kept.length === 0) continue
    const recent = stored.recent.filter((id) => kept.includes(id))
    const active = kept.includes(stored.active) ? stored.active : (recent[0] ?? kept[0]!)
    const pinned = kept.filter((id) => stored.tabs.indexOf(id) < (stored.pinned ?? 0)).length
    const repaired = withPinned({ tabs: kept, active, recent: remember(recent, active) }, pinned)
    groups[group] = stored.preview !== undefined && kept.indexOf(stored.preview) >= pinned ? { ...repaired, preview: stored.preview } : repaired
  }
  const placed = new Set<GroupId>()
  const placeOnce = (group: GroupId) => {
    if (groups[group] === undefined || placed.has(group)) return false
    placed.add(group)
    return true
  }
  const root = prune(repairSizes(parsed.root), placeOnce)
  if (root === null || Object.keys(groups).length > MAX_GROUPS) return DEFAULT_LAYOUT
  const order = groupOrder(root)
  if (tabs[CHAT_TAB] === undefined) {
    const first = groups[order[0]!]!
    tabs[CHAT_TAB] = { kind: "chat" }
    const pinned = pinnedCount(first)
    groups[order[0]!] = { ...first, tabs: [...first.tabs.slice(0, pinned), CHAT_TAB, ...first.tabs.slice(pinned)] }
  }
  const activeGroup = groups[parsed.activeGroup] ? parsed.activeGroup : order[0]!
  return { version: LAYOUT_VERSION, root, groups, tabs, activeGroup }
}

function repairSizes(node: LayoutNode): LayoutNode {
  if (node.kind === "group") return node
  const sizes = node.sizes.length === node.children.length ? node.sizes : node.children.map(() => FULL / node.children.length)
  return { ...node, children: node.children.map(repairSizes), sizes: normalizeSizes(sizes) }
}
