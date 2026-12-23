import { memo, useEffect, useEffectEvent, useMemo, useRef, useState, type ReactNode, type SyntheticEvent } from "react"
import { cn } from "cn"
import {
  ChevronsDownUpIcon, CopyIcon, DownloadIcon, FileArchiveIcon, FilePlusIcon, FolderPlusIcon, FolderUpIcon, GitCompareArrowsIcon, MoreHorizontalIcon,
  PencilIcon, PlusIcon, RefreshCwIcon, StickyNoteIcon, Trash2Icon, UploadIcon,
} from "lucide-react"
import { toast } from "sonner"

import { isSidecar, originalPath } from "@/annotate/sidecar"
import { worktreeKey } from "@/center/model"
import { endDrag, startFilesDrag } from "#web/center/dnd"
import { FileTypeIcon } from "#web/components/file-icon"
import { Button } from "#web/components/ui/button"
import { ContextMenuContent } from "#web/components/ui/context-menu"
import { DropdownMenu, DropdownMenuContent, DropdownMenuTrigger } from "#web/components/ui/dropdown-menu"
import { LazyContextMenu } from "#web/components/ui/lazy-context-menu"
import { menuParts, type MenuKind } from "#web/components/ui/menu-parts"
import { useCoarsePointer } from "#web/hooks/use-mobile"
import { useStableHandlers } from "#web/hooks/use-stable-handlers"
import { errorMessage } from "@/lib/error-message"
import { HOLD_FOR_MENU } from "#web/lib/long-press"
import { shared } from "@/lib/share"
import { within } from "@/lib/paths"
import { nodeOf } from "@/lib/node"
import { fileMentions } from "@/sessions/send-to"
import type { WorktreeFile } from "@/sessions/source"
import { SessionMenuFor } from "#web/sessions/send-to-session"
import { MENTIONS } from "#web/sessions/use-send-to"
import { downloadUrl } from "#web/media/client"
import { useApp } from "@/store"
import type { CompareItem } from "@/workbench/compare"
import { COMPARE_LABELS, CompareItems, useOpenComparison } from "./compare-selection"
import { WorkbenchDialog, type ActionDialog } from "./dialogs"
import type { HostedWorkbench } from "./editors"
import { useNotesFilesShown } from "./files-view-setting"
import { useFolders } from "./listings"
import { dirty, projectTree, statusDecorations, type TreeOrder, type TreeRow } from "@/workbench/model"
import { planMoves } from "@/workbench/moves"
import { useOpenInTab } from "./open"
import { NO_SELECTION, pick, pickOf, type Pick, type Selection } from "./selection"
import { placeOf, useUploads } from "./uploads/flow"
import { fromDrop } from "./uploads/items"
import { TREE_ROW, useFileDrop } from "./uploads/use-drop"
import type { Status } from "./source-control/model"
import { Action, Chevron, ChevronSpace, Indent, ON_HOVER, ROW, Section, StatusLetter, TREE_START, treeMove, useRowHeight } from "./source-control/parts"
import { PinnedFolder, StickyBand, STICKY_ROW, useStickyRows } from "./sticky-band"
import { useMoves } from "./use-moves"
import { keyOf, worktreeRefOf } from "./use-worktree"
import { useVirtualRows } from "./virtual-rows"
import { copy, counted } from "#web/lib/clipboard"

const MENU_NOTE = "max-w-52 text-xs font-normal text-muted-foreground"
/** What has a menu of its own, which a press on it opens instead of the tree's. */
const OWN_MENU = `${TREE_ROW}, ${STICKY_ROW}, [role="menu"]`
const DROP_SHOWN = "data-[drop=inside]:bg-primary/5 data-[drop=target]:bg-primary/10 data-[drop=target]:ring-1 data-[drop=target]:ring-primary data-[drop=target]:ring-inset"
const UNSAVED = "Save or close unsaved tabs before renaming or deleting."
const UNSAVED_DELETE = "Save or close unsaved tabs before deleting."
export const HAS_NOTES = "Has notes"
export const SHOW_NOTES_FILES = "Show notes files"
/** How a screen reader describes a row git ignores, which the tree draws greyed. */
export const IGNORED = "Ignored"
const OVERSCAN = 8
/** The keys that open a menu button's dropdown, as Radix's trigger takes them. */
const OPENING_KEYS = new Set(["Enter", " ", "ArrowDown"])

/** Keeps a press in a row's dropdown from reaching the row, whose own menu opens on a right click or a held finger. */
const stop = (event: SyntheticEvent) => event.stopPropagation()

const noMenu = (event: SyntheticEvent) => {
  event.stopPropagation()
  event.preventDefault()
}

/** Runs `change`, then `settle`, whether `change` went through or not. Outside
 * the component, as the React Compiler leaves one with a `finally` as written. */
async function settling(change: () => Promise<void>, settle: () => Promise<void>) {
  try {
    await change()
  } finally {
    await settle()
  }
}

/** Adds mentions of the files `paths` of `worktree` to a session that works where they are, the
 * first naming what they came from. */
function AddFiles({ kind, worktree, paths }: { kind: MenuKind; worktree: HostedWorkbench["worktree"]; paths: string[] }) {
  const source: WorktreeFile = { kind: "file", node: nodeOf(worktree), root: worktree.root, path: paths[0]! }
  return <SessionMenuFor kind={kind} source={source} options={MENTIONS} build={fileMentions(source, paths)} />
}

/** A file tree drawn as a collapsible part of a panel, its actions in its header. */
export type TreeSection = { title: string; open: boolean; toggle: () => void }

/** A file to show: `center` for an explicit reveal, `auto` to follow the shown tab with the least scrolling.
 * `picked` are the entries it selects, the file alone when unset. */
type Reveal = { path: string; align: "center" | "auto"; picked?: string[] }
type FileTreeProps = { hosted: HostedWorkbench; current: string | null; shown: boolean; order?: TreeOrder; section?: TreeSection; header?: (add: ReactNode, options: ReactNode) => ReactNode; readOnly?: boolean }

/** The worktree's files. A click opens a file in the preview tab, a double click keeps it open. `current` is the file the shown tab holds.
 * A reveal request, or a change of `current`, expands the folders above its file, then selects and scrolls to it once the tree is `shown`.
 * A `readOnly` tree offers nothing that creates, uploads, moves or deletes a file. */
export function FileTree({ hosted, current, shown, order, section, header, readOnly = false }: FileTreeProps) {
  const { worktree, client, workbench } = hosted
  const { listings, expanded, setExpanded, loadChildren, settle, refresh } = workbench
  const children = useFolders(listings)
  const openInTab = useOpenInTab()
  const reconcile = useApp(state => state.reconcileCenterTabs)
  const rowHeight = useRowHeight()
  const openComparison = useOpenComparison()
  const open = (path: string, keep = false) => openInTab.file(worktreeRefOf(worktree), path, { keep })
  const closeTabs = (from: string) => {
    const key = keyOf(worktree)
    reconcile(tab => tab.kind === "file" && worktreeKey(tab) === key && within(from, tab.path), [])
  }
  const [notesShown, setNotesShown] = useNotesFilesShown()
  const rows = useMemo(() => projectTree(children, expanded, order ?? "name", notesShown), [children, expanded, order, notesShown])
  const keys = useMemo(() => rows.map(row => row.path), [rows])
  const depths = useMemo(() => rows.map(row => row.depth), [rows])
  const decoration = useMemo(() => statusDecorations(workbench.status), [workbench.status])
  const drafted = Object.values(workbench.documents).filter(document => dirty(document) || document.saving).map(document => document.path).join("\n")
  const scroll = useRef<HTMLDivElement>(null)
  const [menu, setMenu] = useState<string | null>(null)
  const [action, setAction] = useState<ActionDialog | null>(null)
  const { virtualizer, shown: virtualItems, height } = useVirtualRows(scroll, keys, rowHeight, OVERSCAN)
  useEffect(() => virtualizer.measure(), [virtualizer, rowHeight])
  const sticky = useStickyRows({ scroll, depths, rowHeight })
  const coarse = useCoarsePointer()
  const [active, setActive] = useState<string | null>(null)
  const [selection, setSelection] = useState<Selection>(NO_SELECTION)
  const select = (path: string, how: Pick) => setSelection(previous => pick(previous, keys, path, how))
  const activeIndex = Math.max(0, rows.findIndex(row => row.path === active))
  const activeShown = virtualItems.some(item => item.index === activeIndex)
  const request = useApp(state => state.revealPath[keyOf(worktree)])
  /** The file to show once its row is listed, which no render reads, so showing one already in sight draws nothing. */
  const revealing = useRef<Reveal | null>(null)
  const reveal = useEffectEvent((next: Reveal) => {
    revealing.current = next
    const folders = ancestors(next.path)
    if (!folders.every(folder => expanded.has(folder))) setExpanded(previous => new Set([...previous, ...folders]))
    for (const folder of folders) if (!Object.hasOwn(children, folder)) void loadChildren(folder)
  })
  useEffect(() => { if (current !== null) reveal({ path: current, align: "auto" }) }, [current])
  useEffect(() => { if (request) reveal({ path: request.path, align: "center" }) }, [request?.nonce])
  const [landed, setLanded] = useState<string[] | null>(null)
  useEffect(() => { if (landed) reveal({ path: landed[0]!, align: "auto", picked: landed }) }, [landed])
  useEffect(() => {
    const target = revealing.current
    if (target === null || !shown) return
    const index = rows.findIndex(row => row.parents.includes(target.path))
    if (index >= 0) {
      const { path } = rows[index]!
      if (active !== path) setActive(path)
      if (target.picked) setSelection({ paths: new Set(rows.flatMap(row => row.parents.some(parent => target.picked!.includes(parent)) ? [row.path] : [])), anchor: path })
      else if (pick(selection, keys, path, "only") !== selection) select(path, "only")
      if (target.align === "auto") sticky.reveal(index)
      else virtualizer.scrollToIndex(index, { align: target.align })
      revealing.current = null
    } else if (["", ...ancestors(target.path)].every(folder => Object.hasOwn(children, folder) && (!folder || expanded.has(folder)))) revealing.current = null
  })
  /** Moves the keyboard to row `index`, picking it as `how` says, or leaving the selection as it is when unset. */
  const focusRow = (index: number, how?: Pick) => {
    const target = Math.max(0, Math.min(rows.length - 1, index))
    if (!rows[target]) return
    setActive(rows[target].path)
    if (how) select(rows[target].path, how)
    sticky.reveal(target)
    requestAnimationFrame(() => scroll.current?.querySelector<HTMLButtonElement>(`[data-row="${target}"]`)?.focus())
  }
  const toggle = (row: TreeRow) => {
    setExpanded(previous => {
      const next = new Set(previous)
      for (const path of row.parents) next.delete(path)
      if (!row.expanded) next.add(row.path)
      return next
    })
    if (!row.expanded) void loadChildren(row.path)
  }
  /** Scrolls the row pinned in `slot` back to that place and focuses it. */
  const revealPinned = (index: number, slot: number) => {
    sticky.pin(index, slot)
    focusRow(index)
  }
  const hasDrafts = (path: string) => drafted.split("\n").some(draft => draft && within(path, draft))
  const create = (parent: string, directory: boolean) => setAction({ title: directory ? "New folder" : "New file", description: `Enter a path relative to this ${section ? "folder" : "worktree"}.`, initial: parent, action: "Create", run: async path => {
    await client.create(path, directory)
    await settle(new Set([path]))
    if (!directory) open(path, true)
  } })
  const moves = useMoves(hosted, setLanded)
  const rename = (row: TreeRow) => setAction({ title: "Rename", description: "Enter a new path. Existing files are never overwritten.", initial: row.path, action: "Rename", run: to => moves.rename(row, to) })
  /** Deletes `targets` deepest first, so no picked entry is already gone with its folder by its turn.
   * A file's notes go with it, so a notes file picked beside its file is left to it. */
  const remove = (targets: TreeRow[]) => setAction({ title: "Delete from disk?", description: `${targets.length === 1 ? targets[0]!.path : counted(targets.length, "item", "items")} will be deleted permanently. Deleting a folder deletes everything in it.`, action: "Delete", destructive: true, run: () => settling(async () => {
    const picked = new Set(targets.map(target => target.path))
    const deleted = targets.filter(target => !isSidecar(target.path) || !picked.has(originalPath(target.path)))
    for (const { path } of deleted.toSorted((a, b) => b.depth - a.depth)) {
      await client.delete(path)
      closeTabs(path)
    }
  }, () => settle(new Set(targets.map(target => target.path)))) })
  /** The rows a command on `row` acts on: every picked row when `row` is one of them, else `row` alone. */
  const targetsOf = (row: TreeRow) => selection.paths.has(row.path) ? rows.filter(listed => selection.paths.has(listed.path)) : [row]
  const download = (path: string) => client.downloadTicket(path)
    .then(ticket => downloadUrl(ticket.url), (error: unknown) => { toast.error(errorMessage(error)) })
  const uploads = useUploads({
    client, settle, place: placeOf(worktree.root),
    reveal: path => openInTab.revealFolder(worktreeRefOf(worktree), path),
  })
  const dropping = useFileDrop({
    upload: (folder, transfer) => { void fromDrop(folder, transfer).then(set => uploads.upload(folder, set)) },
    takes: ({ worktree: source, entries }, folder, copies) => worktreeKey(source) === keyOf(worktree) && planMoves(entries, folder, copies).length > 0,
    move: ({ entries }, folder, copies) => { void moves.transfer(entries, folder, copies) },
    expand: path => { const row = rows.find(row => row.path === path); if (row && !row.expanded) toggle(row) },
  })
  const compareTarget = (path: string, kind: CompareItem["kind"]): CompareItem => ({ worktree: worktreeRefOf(worktree), path, kind })
  /** Two picked rows of one kind as Compare Selected takes them, the one picked first as the old side. */
  const comparedPair = (targets: TreeRow[]): [CompareItem, CompareItem] | null => {
    const picked = [...selection.paths]
    const [old, next] = targets.toSorted((a, b) => picked.indexOf(a.path) - picked.indexOf(b.path))
    if (targets.length !== 2 || !old || !next || old.kind !== next.kind || old.kind === "unknown") return null
    return [compareTarget(old.path, compareKind(old.kind)), compareTarget(next.path, compareKind(next.kind))]
  }
  /** The commands for `row`, or for the tree's root when null, as a right-click menu or as the dropdown of a button. */
  const menuItems = (row: TreeRow | null, kind: MenuKind, part: "create" | "options" | "all" = "all") => {
    const { Item, Separator, Label: Note, CheckboxItem: Checkbox } = menuParts(kind)
    const parent = row === null ? "" : row.kind === "directory" ? `${row.path}/` : row.path.slice(0, row.path.lastIndexOf("/") + 1)
    const folder = row === null ? "" : row.kind === "directory" ? row.path : null
    const creates = !readOnly && <>
      <Item onSelect={() => create(parent, false)}><FilePlusIcon />New file…</Item>
      <Item onSelect={() => create(parent, true)}><FolderPlusIcon />New folder…</Item>
      {folder !== null && <>
        <Separator />
        <Item onSelect={() => uploads.pick(folder, false)}><UploadIcon />Upload files…</Item>
        <Item onSelect={() => uploads.pick(folder, true)}><FolderUpIcon />Upload folder…</Item>
      </>}
    </>
    if (part === "create") return creates
    if (row === null) {
      return <>
        {part === "all" && creates && <>{creates}<Separator /></>}
        <Item onSelect={() => { void download("") }}><FileArchiveIcon />Download as .zip</Item>
        <Item onSelect={() => copy(worktree.root, "Path")}><CopyIcon />Copy full path</Item>
        <Separator />
        <CompareItems target={compareTarget("", "folder")} kind={kind} />
        <Separator />
        <Item onSelect={() => { void refresh() }}><RefreshCwIcon />Refresh</Item>
        <Item disabled={expanded.size === 0} onSelect={() => setExpanded(new Set())}><ChevronsDownUpIcon />Collapse all folders</Item>
        <Checkbox inset checked={notesShown} onCheckedChange={checked => setNotesShown(checked === true)}>{SHOW_NOTES_FILES}</Checkbox>
      </>
    }
    const targets = targetsOf(row)
    const drafts = targets.some(target => hasDrafts(target.path))
    if (targets.length > 1) {
      const files = targets.every(target => target.kind !== "directory") ? targets.map(target => target.path) : null
      const pair = comparedPair(targets)
      return <>
        <Note>{counted(targets.length, "item", "items")} selected</Note>
        {files && <AddFiles kind={kind} worktree={worktree} paths={files} />}
        <Item onSelect={() => copy(targets.map(target => target.path).join("\n"), "Paths")}><CopyIcon />Copy paths</Item>
        {pair && <Item onSelect={() => openComparison(...pair)}><GitCompareArrowsIcon />{COMPARE_LABELS.selected}</Item>}
        {!readOnly && <>
          <Separator />
          <Item variant="destructive" disabled={drafts} onSelect={() => remove(targets)}><Trash2Icon />Delete…</Item>
        </>}
        {drafts && <Note inset className={MENU_NOTE}>{UNSAVED_DELETE}</Note>}
      </>
    }
    return <>
      {creates && <>{creates}<Separator /></>}
      {row.kind !== "directory" && <AddFiles kind={kind} worktree={worktree} paths={[row.path]} />}
      <Item onSelect={() => copy(row.path, "Path")}><CopyIcon />Copy path</Item>
      {row.kind !== "unknown" && <Item onSelect={() => { void download(row.path) }}>{row.kind === "directory" ? <><FileArchiveIcon />Download as .zip</> : <><DownloadIcon />Download</>}</Item>}
      <Separator />
      {row.kind !== "unknown" && <>
        <CompareItems target={compareTarget(row.path, compareKind(row.kind))} kind={kind} revision />
        {!readOnly && <Separator />}
      </>}
      {!readOnly && <>
        <Item disabled={drafts} onSelect={() => rename(row)}><PencilIcon />Rename…</Item>
        <Item variant="destructive" disabled={drafts} onSelect={() => remove([row])}><Trash2Icon />Delete…</Item>
      </>}
      {drafts && <Note inset className={MENU_NOTE}>{UNSAVED}</Note>}
    </>
  }
  const actions = useStableHandlers<RowActions>({
    choose: (row, how) => {
      setActive(row.path)
      select(row.path, how)
      if (how !== "only") return
      if (row.kind === "directory") toggle(row)
      else open(row.path)
    },
    keep: row => { if (row.kind !== "directory") open(row.path, true) },
    focusRow,
    rowCount: () => rows.length,
    selectAll: () => setSelection(previous => ({ paths: new Set(keys), anchor: previous.anchor })),
    narrow: row => {
      if (selection.paths.size < 2) return false
      select(row.path, "only")
      return true
    },
    remove: row => {
      if (readOnly) return
      const targets = targetsOf(row)
      if (targets.some(target => hasDrafts(target.path))) toast.error(UNSAVED_DELETE)
      else remove(targets)
    },
    toggle,
    drag: (row, transfer) => startFilesDrag(transfer, { worktree: worktreeRefOf(worktree), root: worktree.root, entries: targetsOf(row).map(({ path, kind }) => ({ path, kind })) }),
    setMenu,
    menuItems,
  })
  const newEntry = !readOnly && <DropdownMenu>
    <DropdownMenuTrigger asChild><Action label="New or upload" className={section ? undefined : "size-7 pointer-coarse:size-11"}><PlusIcon className="size-4" /></Action></DropdownMenuTrigger>
    <DropdownMenuContent align="end" className="w-52">{menuItems(null, "dropdown", section ? "all" : "create")}</DropdownMenuContent>
  </DropdownMenu>
  const body = <>
    {section && workbench.error && <p role="alert" className="wb-error">{workbench.error}</p>}
    <LazyContextMenu except={OWN_MENU} content={<ContextMenuContent className="w-52">{menuItems(null, "context")}</ContextMenuContent>}>
    <div ref={scroll} {...(readOnly ? {} : dropping.handlers)} data-drop={dropping.target === "" ? "root" : undefined}
      className="min-h-0 flex-1 overflow-auto overscroll-contain data-[drop=root]:bg-primary/5 data-[drop=root]:outline-2 data-[drop=root]:-outline-offset-2 data-[drop=root]:outline-primary data-[drop=root]:outline-dashed" aria-label="File tree">
      {!children[""] && <p className="wb-empty">Loading files…</p>}
      {children[""] && rows.length === 0 && readOnly && <p className="wb-empty">No files in this folder.</p>}
      {children[""] && rows.length === 0 && !readOnly && <div className="wb-empty space-y-2">
        <p>No files in this folder. Drop files here, or:</p>
        <div className="flex flex-wrap gap-2">
          <Button size="xs" variant="outline" onClick={() => create("", false)}>New file</Button>
          <Button size="xs" variant="outline" onClick={() => uploads.pick("", false)}>Upload files</Button>
        </div>
      </div>}
      <StickyBand placement={sticky.placement} rowHeight={rowHeight}>
        {(index, slot) => {
          const row = rows[index]!
          const status = decoration.get(row.path)
          return <PinnedFolder path={row.path} label={row.label} depth={row.depth} start={TREE_START} data-folder data-drop={dropShown(dropping.target, row.path)}
            draggable={!coarse} onDragStart={event => actions.drag(row, event.dataTransfer)} onDragEnd={endDrag}
            className={cn(selection.paths.has(row.path) && "bg-primary/10", DROP_SHOWN)} trailing={status && <StatusLetter status={status} />}
            menu={<ContextMenuContent className="w-52"><MenuItems row={row} kind="context" actions={actions} /></ContextMenuContent>}
            onReveal={() => revealPinned(index, slot)} onFold={() => { toggle(row); revealPinned(index, slot) }} />
        }}
      </StickyBand>
      <div role="tree" aria-multiselectable aria-label={section ? `${section.title} files` : "Worktree files"} tabIndex={activeShown || rows.length === 0 ? undefined : 0} onFocus={event => { if (event.target === event.currentTarget) focusRow(activeIndex) }}
        className={cn(HOLD_FOR_MENU, "select-none")} style={{ height, position: "relative" }}>
        {virtualItems.map(item => {
          const row = rows[item.index]!
          return <FileRow key={row.path} row={row} index={item.index} top={item.start} height={rowHeight} status={decoration.get(row.path)}
            tabbable={item.index === activeIndex} current={row.path === current} selected={selection.paths.has(row.path)} menuOpen={menu === row.path} actions={actions}
            draggable={!coarse} drop={dropShown(dropping.target, row.path)} />
        })}
      </div>
      {Object.values(children).some(tree => tree.truncated) && <p className="wb-empty">Some folders have more than 10,000 entries. Use quick open to find a file.</p>}
    </div>
    </LazyContextMenu>
    {action && <WorkbenchDialog action={action} close={() => setAction(null)} />}
    {uploads.parts}
    {moves.parts}
  </>
  if (section) return <Section {...section} className="flex-1" actions={<>
    {newEntry}
    <Action label="Refresh" onClick={() => { void refresh() }}><RefreshCwIcon /></Action>
  </>}>{body}</Section>
  return <>{header?.(newEntry, menuItems(null, "dropdown", "options"))}{body}</>
}

/** What a row of the tree does, which the tree hands every row. */
type RowActions = {
  /** A click: picks the row as `how` says, and opens its file or folds its folder when it picks the row alone. */
  choose: (row: TreeRow, how: Pick) => void
  /** A double click: keeps the row's file open. */
  keep: (row: TreeRow) => void
  focusRow: (index: number, how?: Pick) => void
  /** How many rows the tree lists, which a row reads only when a key moves the focus, so a folder
   * opening or closing draws again only the rows it moves. */
  rowCount: () => number
  selectAll: () => void
  /** Picks the row alone when more rows are picked, answering whether it did. */
  narrow: (row: TreeRow) => boolean
  /** Asks to delete the row, or every picked row when it is one of them. */
  remove: (row: TreeRow) => void
  toggle: (row: TreeRow) => void
  /** Drags the row, or every picked row when it is one of them. */
  drag: (row: TreeRow, transfer: DataTransfer) => void
  setMenu: (path: string | null) => void
  menuItems: (row: TreeRow, kind: MenuKind) => ReactNode
}

type FileRowProps = {
  row: TreeRow
  index: number
  top: number
  height: number
  status: Status | undefined
  tabbable: boolean
  current: boolean
  selected: boolean
  menuOpen: boolean
  actions: RowActions
  draggable: boolean
  /** Whether files held over the tree would land in this folder, or in a folder above it. */
  drop: "target" | "inside" | undefined
}

/** Whether a row would draw the same: a folder listing read again makes new rows of the same files. */
const sameRow = (before: FileRowProps, after: FileRowProps) => (Object.keys(after) as (keyof FileRowProps)[])
  .every(key => key === "row" ? shared(before.row, after.row) === before.row : Object.is(before[key], after[key]))

/** A file or folder of the tree. Its menus mount only once one opens, so a tree in view costs no Radix menus. */
const FileRow = memo(function FileRow({ row, index, top, height, status, tabbable, current, selected, menuOpen, actions, draggable, drop }: FileRowProps) {
  const { choose, keep, focusRow, rowCount, selectAll, narrow, remove, toggle, drag, setMenu } = actions
  return <LazyContextMenu content={<ContextMenuContent className="w-52"><MenuItems row={row} kind="context" actions={actions} /></ContextMenuContent>}>
    <div role="none" data-tree-row data-path={row.path} data-folder={row.kind === "directory" || undefined} data-collapsed={(row.kind === "directory" && !row.expanded) || undefined} data-ignored={row.ignored || undefined} data-drop={drop}
      draggable={draggable} onDragStart={event => drag(row, event.dataTransfer)} onDragEnd={endDrag}
      className={cn(ROW, "absolute left-0 w-full", selected ? "bg-primary/10" : current && "bg-accent/50", DROP_SHOWN)} style={{ top, height }}>
      <Indent depth={row.depth} start={TREE_START} />
      <button role="treeitem" aria-level={row.depth + 1} aria-expanded={row.kind === "directory" ? row.expanded : undefined}
        tabIndex={tabbable ? 0 : -1} aria-current={current ? "true" : undefined} aria-selected={selected} aria-description={row.ignored ? IGNORED : undefined}
        className="flex h-full min-w-0 flex-1 cursor-default items-center gap-1 text-left text-[13px] focus-visible:outline-1 focus-visible:-outline-offset-1 focus-visible:outline-ring" title={row.path}
        onClick={event => choose(row, pickOf(event))}
        onDoubleClick={event => { if (pickOf(event) === "only") keep(row) }}
        onKeyDown={event => {
          const move = treeMove(event.key, index, rowCount())
          const how = pickOf(event)
          if (move !== null) { event.preventDefault(); focusRow(move, how === "toggle" ? undefined : how) }
          else if (event.key === "ArrowRight" && row.kind === "directory") { event.preventDefault(); if (row.expanded) focusRow(index + 1, "only"); else toggle(row) }
          else if (event.key === "ArrowLeft" && row.expanded) { event.preventDefault(); toggle(row) }
          else if (how === "toggle" && event.key === " ") { event.preventDefault(); choose(row, how) }
          else if (how === "toggle" && event.key.toLowerCase() === "a") { event.preventDefault(); selectAll() }
          else if (event.key === "Escape" && narrow(row)) event.preventDefault()
          else if (event.key === "Delete" || (event.metaKey && event.key === "Backspace")) { event.preventDefault(); remove(row) }
          else if (event.key === "ContextMenu" || (event.shiftKey && event.key === "F10")) { event.preventDefault(); setMenu(row.path) }
        }} data-row={index}>
        {row.kind === "directory" ? <Chevron open={row.expanded} /> : <ChevronSpace />}
        <FileTypeIcon path={row.path} folder={row.kind === "directory"} open={row.expanded} />
        <span className={cn("truncate", row.ignored && "text-muted-foreground")}>{row.label}{row.symlink && <span className="text-muted-foreground"> ↗</span>}</span>
        {row.annotated && <span role="img" aria-label={HAS_NOTES} title={HAS_NOTES} className="flex shrink-0 text-muted-foreground"><StickyNoteIcon className="size-3" /></span>}
        {status && <span className="ml-auto flex" aria-label={`Git status ${status}`}><StatusLetter status={status} /></span>}
      </button>
      <span className={cn(ON_HOVER, "has-data-[state=open]:opacity-100")}>
        <RowMenu label={`Actions for ${row.path}`} open={menuOpen} setOpen={open => setMenu(open ? row.path : null)}>
          <MenuItems row={row} kind="dropdown" actions={actions} />
        </RowMenu>
      </span>
    </div>
  </LazyContextMenu>
}, sameRow)

function MenuItems({ row, kind, actions }: { row: TreeRow; kind: MenuKind; actions: RowActions }) {
  return actions.menuItems(row, kind)
}

/** A row's actions button and its dropdown, which mounts once the button opens it
 * and stays for its closing animation. */
function RowMenu({ label, open, setOpen, children }: { label: string; open: boolean; setOpen: (open: boolean) => void; children: ReactNode }) {
  const [armed, setArmed] = useState(open)
  if (open && !armed) setArmed(true)
  const icon = <MoreHorizontalIcon />
  if (!armed) return <Action label={label} tabIndex={-1} aria-haspopup="menu" aria-expanded={false} data-state="closed"
    onPointerDown={event => { if (event.button === 0 && !event.ctrlKey) { event.preventDefault(); setOpen(true) } }}
    onKeyDown={event => { if (OPENING_KEYS.has(event.key)) { event.preventDefault(); setOpen(true) } }}>{icon}</Action>
  return <DropdownMenu open={open} onOpenChange={setOpen}>
    <DropdownMenuTrigger asChild><Action label={label} tabIndex={-1}>{icon}</Action></DropdownMenuTrigger>
    <DropdownMenuContent align="end" className="w-52" onContextMenu={noMenu} onPointerDown={stop}>{children}</DropdownMenuContent>
  </DropdownMenu>
}

/** How row `path` shows files held over the tree that would land in the folder `target`. */
function dropShown(target: string | null, path: string): FileRowProps["drop"] {
  if (!target) return undefined
  return path === target ? "target" : within(target, path) ? "inside" : undefined
}

const compareKind = (kind: TreeRow["kind"]): CompareItem["kind"] => kind === "directory" ? "folder" : "file"

/** The folders above `path`, outermost first. */
function ancestors(path: string): string[] {
  const parts = path.split("/").slice(0, -1)
  return parts.map((_, index) => parts.slice(0, index + 1).join("/"))
}
