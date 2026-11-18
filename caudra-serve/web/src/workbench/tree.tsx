import { useEffect, useMemo, useRef, useState, type ReactNode, type SyntheticEvent } from "react"
import { useVirtualizer } from "@tanstack/react-virtual"
import { cn } from "cn"
import { MoreHorizontalIcon, PlusIcon, RefreshCwIcon } from "lucide-react"
import { toast } from "sonner"

import { worktreeKey } from "@/center/model"
import type { MenuKind } from "#web/center/tab-menu"
import { worktreeFileMention } from "@/composer/draft"
import { FileTypeIcon } from "#web/components/file-icon"
import { ContextMenu, ContextMenuContent, ContextMenuItem, ContextMenuLabel, ContextMenuSeparator, ContextMenuTrigger } from "#web/components/ui/context-menu"
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuLabel, DropdownMenuSeparator, DropdownMenuTrigger } from "#web/components/ui/dropdown-menu"
import { errorMessage } from "@/lib/error-message"
import { HOLD_FOR_MENU } from "#web/lib/long-press"
import { undoToast } from "#web/lib/toast"
import { within } from "@/lib/paths"
import { usePanel } from "#web/router"
import { downloadUrl } from "#web/media/client"
import { useApp } from "@/store"
import { WorkbenchDialog, type ActionDialog } from "./dialogs"
import type { HostedWorkbench } from "./editors"
import { dirty, projectTree, statusDecorations, type TreeOrder, type TreeRow } from "@/workbench/model"
import { useAddToChat, useOpenInTab } from "./open"
import { Action, Chevron, ChevronSpace, Indent, ON_HOVER, ROW, Section, StatusLetter, TREE_START, treeMove, useRowHeight } from "./source-control/parts"
import { keyOf, worktreeRefOf } from "./use-worktree"
import { copy } from "#web/lib/clipboard"

const MENU_NOTE = "max-w-52 text-xs font-normal text-muted-foreground"

/** Keeps a press in a row's dropdown from reaching the row, whose own menu opens on a right click or a held finger. */
const stop = (event: SyntheticEvent) => event.stopPropagation()

/** A file tree drawn as a collapsible part of a panel, its actions in its header. */
export type TreeSection = { title: string; open: boolean; toggle: () => void }

/** A file to show: `center` for an explicit reveal, `auto` to follow the shown tab with the least scrolling. */
type Reveal = { path: string; align: "center" | "auto" }
type FileTreeProps = { hosted: HostedWorkbench; current: string | null; shown: boolean; order?: TreeOrder; section?: TreeSection; lead?: ReactNode }

/** The worktree's files. A click opens a file in the preview tab, a double click keeps it open. `current` is the file the shown tab holds.
 * A reveal request, or a change of `current`, expands the folders above its file, then selects and scrolls to it once the tree is `shown`.
 * In a `section`, its header holds New and Refresh in place of the toolbar, which otherwise starts with `lead`. */
export function FileTree({ hosted: { worktree, client, workbench }, current, shown, order = "name", section, lead }: FileTreeProps) {
  const { children, expanded, setExpanded, loadChildren, includeIgnored, setIncludeIgnored } = workbench
  const openInTab = useOpenInTab()
  const reconcile = useApp(state => state.reconcileCenterTabs)
  const rowHeight = useRowHeight()
  const { sessionId } = usePanel()
  const cwd = useApp(state => sessionId ? state.sessions[sessionId]?.cwd : undefined)
  const addToChat = useAddToChat()
  const open = (path: string, keep = false) => openInTab.file(worktreeRefOf(worktree), path, { keep })
  const closeTabs = (from: string) => {
    const key = keyOf(worktree)
    reconcile(tab => tab.kind === "file" && worktreeKey(tab) === key && within(from, tab.path), [])
  }
  const rows = useMemo(() => projectTree(children, expanded, order), [children, expanded, order])
  const decoration = useMemo(() => statusDecorations(workbench.status), [workbench.status])
  const scroll = useRef<HTMLDivElement>(null)
  const [menu, setMenu] = useState<string | null>(null)
  const [action, setAction] = useState<ActionDialog | null>(null)
  const virtualizer = useVirtualizer({ count: rows.length, getScrollElement: () => scroll.current, estimateSize: () => rowHeight, overscan: 8, getItemKey: index => rows[index].path })
  useEffect(() => virtualizer.measure(), [rowHeight])
  const [active, setActive] = useState<string | null>(null)
  const activeIndex = Math.max(0, rows.findIndex(row => row.path === active))
  const virtualItems = virtualizer.getVirtualItems()
  const activeShown = virtualItems.some(item => item.index === activeIndex)
  const request = useApp(state => state.revealPath[keyOf(worktree)])
  const [revealed, setRevealed] = useState(0)
  const [followed, setFollowed] = useState<string | null>(null)
  const [revealing, setRevealing] = useState<Reveal | null>(null)
  if (current !== followed) { setFollowed(current); if (current !== null) setRevealing({ path: current, align: "auto" }) }
  if (request && request.nonce !== revealed) { setRevealed(request.nonce); setRevealing({ path: request.path, align: "center" }) }
  useEffect(() => {
    if (revealing === null) return
    const folders = ancestors(revealing.path)
    setExpanded(previous => new Set([...previous, ...folders]))
    for (const folder of folders) if (!Object.hasOwn(children, folder)) void loadChildren(folder)
  }, [revealing])
  useEffect(() => {
    if (revealing === null || !shown) return
    const index = rows.findIndex(row => row.path === revealing.path)
    if (index >= 0) {
      setActive(revealing.path)
      virtualizer.scrollToIndex(index, { align: revealing.align })
      setRevealing(null)
    } else if (["", ...ancestors(revealing.path)].every(folder => Object.hasOwn(children, folder) && (!folder || expanded.has(folder)))) setRevealing(null)
  })
  const focusRow = (index: number) => {
    const target = Math.max(0, Math.min(rows.length - 1, index))
    if (!rows[target]) return
    setActive(rows[target].path)
    virtualizer.scrollToIndex(target)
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
  const hasDrafts = (path: string) => Object.values(workbench.documents).some(document => within(path, document.path) && (dirty(document) || document.saving))
  const create = (parent: string, directory: boolean) => setAction({ title: directory ? "New folder" : "New file", description: `Enter a path relative to this ${section ? "folder" : "worktree"}.`, initial: parent, action: "Create", run: async path => {
    await client.create(path, directory)
    await workbench.settle(new Set([path]))
    if (!directory) open(path, true)
  } })
  const rename = (from: string) => setAction({ title: "Rename", description: "Enter a new path. Existing files are never overwritten.", initial: from, action: "Rename", run: async to => {
    await client.rename(from, to)
    closeTabs(from)
    const moved = new Set([from, to])
    await workbench.settle(moved)
    undoToast("Renamed", () => { void client.rename(to, from).then(() => workbench.settle(moved)).catch(error => toast.error(error.message)) })
  } })
  const remove = (path: string) => setAction({ title: "Delete from disk?", description: `${path} will be deleted permanently. Only files and empty folders can be deleted.`, action: "Delete", destructive: true, run: async () => {
    await client.delete(path, includeIgnored)
    closeTabs(path)
    await workbench.settle(new Set([path]))
  } })
  const download = (path: string) => client.downloadTicket(path, includeIgnored)
    .then(ticket => downloadUrl(ticket.url), (error: unknown) => { toast.error(errorMessage(error)) })
  /** The commands for `row`, or for the tree's root when null, as a right-click menu or as the dropdown of a button. */
  const menuItems = (row: TreeRow | null, kind: MenuKind) => {
    const context = kind === "context"
    const Item = context ? ContextMenuItem : DropdownMenuItem
    const Separator = context ? ContextMenuSeparator : DropdownMenuSeparator
    const Note = context ? ContextMenuLabel : DropdownMenuLabel
    const parent = row === null ? "" : row.kind === "directory" ? `${row.path}/` : row.path.slice(0, row.path.lastIndexOf("/") + 1)
    const creates = <>
      <Item onSelect={() => create(parent, false)}>New file…</Item>
      <Item onSelect={() => create(parent, true)}>New folder…</Item>
    </>
    if (row === null) return creates
    const mention = sessionId && cwd && row.kind !== "directory" ? worktreeFileMention(cwd, worktree.root, row.path) : undefined
    const drafts = hasDrafts(row.path)
    return <>
      {creates}
      <Separator />
      {mention !== undefined && <Item disabled={!mention} onSelect={() => { if (mention) addToChat(mention) }}>Add to chat</Item>}
      <Item onSelect={() => copy(row.path, "Path")}>Copy path</Item>
      {row.kind !== "unknown" && <Item onSelect={() => { void download(row.path) }}>{row.kind === "directory" ? "Download as .zip" : "Download"}</Item>}
      <Separator />
      <Item disabled={drafts} onSelect={() => rename(row.path)}>Rename…</Item>
      <Item variant="destructive" disabled={drafts} onSelect={() => remove(row.path)}>Delete…</Item>
      {mention === null && <Note className={MENU_NOTE}>Add to chat works only for files in the session's directory.</Note>}
      {drafts && <Note className={MENU_NOTE}>Save or close unsaved tabs before renaming or deleting.</Note>}
    </>
  }
  const newEntry = <DropdownMenu>
    <DropdownMenuTrigger asChild><Action label="New file or folder"><PlusIcon /></Action></DropdownMenuTrigger>
    <DropdownMenuContent align="end" className="w-52">{menuItems(null, "dropdown")}</DropdownMenuContent>
  </DropdownMenu>
  const body = <>
    {section && workbench.error && <p role="alert" className="wb-error">{workbench.error}</p>}
    <div ref={scroll} className="min-h-0 flex-1 overflow-auto overscroll-contain" aria-label="File tree">
      {!children[""] && <p className="wb-empty">Loading files…</p>}
      {children[""] && rows.length === 0 && <p className="wb-empty">No files in this folder.</p>}
      <div role="tree" aria-label={section ? `${section.title} files` : "Worktree files"} tabIndex={activeShown || rows.length === 0 ? undefined : 0} onFocus={event => { if (event.target === event.currentTarget) focusRow(activeIndex) }}
        className={HOLD_FOR_MENU} style={{ height: virtualizer.getTotalSize(), position: "relative" }}>
        {virtualItems.map(item => {
          const row = rows[item.index]
          const status = decoration.get(row.path)
          return <ContextMenu key={row.path}><ContextMenuTrigger asChild><div role="none"
            className={cn(ROW, "absolute left-0 w-full has-[[aria-current]]:bg-accent/50")} style={{ top: item.start, height: rowHeight }}>
            <Indent depth={row.depth} start={TREE_START} />
            <button role="treeitem" aria-level={row.depth + 1} aria-expanded={row.kind === "directory" ? row.expanded : undefined}
              tabIndex={item.index === activeIndex ? 0 : -1} aria-current={row.path === current ? "true" : undefined}
              className="flex h-full min-w-0 flex-1 cursor-default items-center gap-1 text-left text-[13px] focus-visible:outline-1 focus-visible:-outline-offset-1 focus-visible:outline-ring" title={row.path}
              onClick={() => { setActive(row.path); if (row.kind === "directory") toggle(row); else open(row.path) }}
              onDoubleClick={() => { if (row.kind !== "directory") open(row.path, true) }}
              onKeyDown={event => {
                const move = treeMove(event.key, item.index, rows.length)
                if (move !== null) { event.preventDefault(); focusRow(move) }
                else if (event.key === "ArrowRight" && row.kind === "directory") { event.preventDefault(); if (row.expanded) focusRow(item.index + 1); else toggle(row) }
                else if (event.key === "ArrowLeft" && row.expanded) { event.preventDefault(); toggle(row) }
                else if (event.key === "ContextMenu" || (event.shiftKey && event.key === "F10")) { event.preventDefault(); setMenu(row.path) }
              }} data-row={item.index}>
              {row.kind === "directory" ? <Chevron open={row.expanded} /> : <ChevronSpace />}
              <FileTypeIcon path={row.path} folder={row.kind === "directory"} open={row.expanded} />
              <span className="truncate">{row.label}{row.symlink && <span className="text-muted-foreground"> ↗</span>}</span>
              {status && <span className="ml-auto flex" aria-label={`Git status ${status}`}><StatusLetter status={status} /></span>}
            </button>
            <span className={cn(ON_HOVER, "has-data-[state=open]:opacity-100")}>
              <DropdownMenu open={menu === row.path} onOpenChange={open => setMenu(open ? row.path : null)}>
                <DropdownMenuTrigger asChild><Action label={`Actions for ${row.path}`} tabIndex={-1}><MoreHorizontalIcon /></Action></DropdownMenuTrigger>
                <DropdownMenuContent align="end" className="w-52" onContextMenu={stop} onPointerDown={stop}>{menuItems(row, "dropdown")}</DropdownMenuContent>
              </DropdownMenu>
            </span>
          </div></ContextMenuTrigger>
            <ContextMenuContent className="w-52">{menuItems(row, "context")}</ContextMenuContent>
          </ContextMenu>
        })}
      </div>
      {Object.values(children).some(tree => tree.truncated) && <p className="wb-empty">Some folders have more than 10,000 entries. Use quick open to find a file.</p>}
    </div>
    {action && <WorkbenchDialog action={action} close={() => setAction(null)} />}
  </>
  if (section) return <Section {...section} className="flex-1" actions={<>
    {newEntry}
    <Action label="Refresh" onClick={() => { void workbench.refresh() }}><RefreshCwIcon /></Action>
  </>}>{body}</Section>
  return <div className="flex min-h-0 flex-1 flex-col">
    <div className="flex min-h-8 shrink-0 flex-wrap items-center gap-2 border-y px-2">
      {lead}
      <label className="ml-auto flex items-center gap-1.5 text-xs"><input type="checkbox" checked={includeIgnored} onChange={event => setIncludeIgnored(event.target.checked)} />Show ignored</label>
      {newEntry}
    </div>
    {body}
  </div>
}

/** The folders above `path`, outermost first. */
function ancestors(path: string): string[] {
  const parts = path.split("/").slice(0, -1)
  return parts.map((_, index) => parts.slice(0, index + 1).join("/"))
}
