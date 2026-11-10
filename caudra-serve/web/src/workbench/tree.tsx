import { useEffect, useMemo, useRef, useState } from "react"
import { useVirtualizer } from "@tanstack/react-virtual"
import { cn } from "cn"
import { MoreHorizontalIcon, PlusIcon } from "lucide-react"
import { toast } from "sonner"

import { CHAT_TAB, worktreeKey } from "@/center/model"
import { worktreeFileMention, type Attachment } from "@/composer/draft"
import { FileTypeIcon } from "@/components/file-icon"
import { usePhoneLayout, useTouchTargets } from "@/hooks/use-mobile"
import { undoToast } from "@/lib/toast"
import { usePanel } from "@/router"
import { useApp } from "@/store"
import { WorkbenchDialog, type ActionDialog } from "./dialogs"
import type { HostedWorkbench } from "./editors"
import { dirty, projectTree, statusDecorations, type TreeRow } from "./model"
import { useOpenInTab } from "./open"
import { Action, Chevron, INDENT, ON_HOVER, ROW, StatusLetter } from "./source-control/parts"
import { keyOf, worktreeRefOf } from "./use-worktree"
import { copyText } from "@/lib/clipboard"

/** The height of a Changes row, which its 24px action buttons set. */
const ROW_HEIGHT = 24
/** Rows where `index.css` makes every button at least 44px tall. */
const TOUCH_ROW_HEIGHT = 44
const TREE_MOVES = new Map<string, number | "first" | "last">([["ArrowDown", 1], ["ArrowUp", -1], ["Home", "first"], ["End", "last"]])

/** The worktree's files. A click opens a file in the preview tab, a double click keeps it open. `current` is the file the shown tab holds.
 * A reveal request expands the folders above its file, then selects and scrolls to it once the tree is `shown`. */
export function FileTree({ hosted: { worktree, client, workbench }, current, shown }: { hosted: HostedWorkbench; current: string | null; shown: boolean }) {
  const { children, expanded, setExpanded, loadChildren, includeIgnored, setIncludeIgnored } = workbench
  const openInTab = useOpenInTab()
  const reconcile = useApp(state => state.reconcileCenterTabs)
  const phone = usePhoneLayout()
  const rowHeight = useTouchTargets() ? TOUCH_ROW_HEIGHT : ROW_HEIGHT
  const { sessionId, setPanel } = usePanel()
  const cwd = useApp(state => sessionId ? state.sessions[sessionId]?.cwd : undefined)
  const addAttachments = useApp(state => state.addAttachments)
  const focusTab = useApp(state => state.focusCenterTab)
  const addToChat = (attachment: Attachment) => {
    if (sessionId && addAttachments(sessionId, [attachment])) toast.success(`Added ${attachment.name} to the chat`, { action: { label: "Open chat", onClick: () => { focusTab(CHAT_TAB); if (phone) setPanel("chat") } } })
    setMenu(null)
  }
  const open = (path: string, pin = false) => openInTab.file(worktreeRefOf(worktree), path, { pin })
  const closeTabs = (from: string) => {
    const key = keyOf(worktree)
    reconcile(tab => tab.kind === "file" && worktreeKey(tab) === key && (tab.path === from || tab.path.startsWith(`${from}/`)), [])
  }
  const rows = useMemo(() => projectTree(children, expanded), [children, expanded])
  const decoration = useMemo(() => statusDecorations(workbench.status), [workbench.status])
  const scroll = useRef<HTMLDivElement>(null)
  const [menu, setMenu] = useState<TreeRow | "root" | null>(null)
  const [action, setAction] = useState<ActionDialog | null>(null)
  const virtualizer = useVirtualizer({ count: rows.length, getScrollElement: () => scroll.current, estimateSize: () => rowHeight, overscan: 8, getItemKey: index => rows[index].path })
  useEffect(() => virtualizer.measure(), [rowHeight])
  const [active, setActive] = useState<string | null>(null)
  const activeIndex = Math.max(0, rows.findIndex(row => row.path === active))
  const virtualItems = virtualizer.getVirtualItems()
  const activeShown = virtualItems.some(item => item.index === activeIndex)
  const request = useApp(state => state.revealPath[keyOf(worktree)])
  const [revealed, setRevealed] = useState(0)
  const [revealing, setRevealing] = useState<string | null>(null)
  if (request && request.nonce !== revealed) { setRevealed(request.nonce); setRevealing(request.path) }
  useEffect(() => {
    if (revealing === null) return
    const folders = ancestors(revealing)
    setExpanded(previous => new Set([...previous, ...folders]))
    for (const folder of folders) if (!Object.hasOwn(children, folder)) void loadChildren(folder)
  }, [revealing])
  useEffect(() => {
    if (revealing === null || !shown) return
    const index = rows.findIndex(row => row.path === revealing)
    if (index >= 0) {
      setActive(revealing)
      virtualizer.scrollToIndex(index, { align: "center" })
      setRevealing(null)
    } else if (["", ...ancestors(revealing)].every(folder => Object.hasOwn(children, folder) && (!folder || expanded.has(folder)))) setRevealing(null)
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
  const parent = menu === "root" || menu === null ? "" : menu.kind === "directory" ? `${menu.path}/` : menu.path.slice(0, menu.path.lastIndexOf("/") + 1)
  const mention = sessionId && cwd && menu && menu !== "root" && menu.kind !== "directory" ? worktreeFileMention(cwd, worktree.root, menu.path) : undefined
  const hasDrafts = (path: string) => Object.values(workbench.documents).some(document => (document.path === path || document.path.startsWith(`${path}/`)) && (dirty(document) || document.saving))
  const create = (directory: boolean) => {
    setAction({ title: directory ? "New folder" : "New file", description: "Enter a path relative to this worktree.", initial: parent, action: "Create", run: async path => {
      await client.create(path, directory)
      await workbench.settle(new Set([path]))
      if (!directory) open(path, true)
    } })
    setMenu(null)
  }
  return <div className="flex min-h-0 flex-1 flex-col">
    <div className="flex min-h-7 shrink-0 items-center justify-between border-b px-2">
      <label className="flex items-center gap-1.5 text-xs"><input type="checkbox" checked={includeIgnored} onChange={event => setIncludeIgnored(event.target.checked)} />Show ignored</label>
      <Action label="New file or folder" onClick={() => setMenu("root")}><PlusIcon /></Action>
    </div>
    <div ref={scroll} className="min-h-0 flex-1 overflow-auto overscroll-contain" aria-label="File tree">
      {!children[""] && <p className="wb-empty">Loading files…</p>}
      {children[""] && rows.length === 0 && <p className="wb-empty">No files in this folder.</p>}
      <div role="tree" aria-label="Worktree files" tabIndex={activeShown || rows.length === 0 ? undefined : 0} onFocus={event => { if (event.target === event.currentTarget) focusRow(activeIndex) }}
        style={{ height: virtualizer.getTotalSize(), position: "relative" }}>
        {virtualItems.map(item => {
          const row = rows[item.index]
          const status = decoration.get(row.path)
          return <div key={row.path} role="none"
            className={cn(ROW, "absolute left-0 w-full has-[[aria-current]]:bg-accent/50")} style={{ top: item.start, height: rowHeight, paddingLeft: INDENT + row.depth * INDENT }}
            onContextMenu={event => { event.preventDefault(); setMenu(row) }}>
            <button role="treeitem" aria-level={row.depth + 1} aria-expanded={row.kind === "directory" ? row.expanded : undefined}
              tabIndex={item.index === activeIndex ? 0 : -1} aria-current={row.path === current ? "true" : undefined}
              className="flex h-full min-w-0 flex-1 cursor-default items-center gap-1 text-left text-[13px] focus-visible:outline-1 focus-visible:-outline-offset-1 focus-visible:outline-ring" title={row.path}
              onClick={() => { setActive(row.path); if (row.kind === "directory") toggle(row); else open(row.path) }}
              onDoubleClick={() => { if (row.kind !== "directory") open(row.path, true) }}
              onKeyDown={event => {
                const move = TREE_MOVES.get(event.key)
                if (move !== undefined) { event.preventDefault(); focusRow(move === "first" ? 0 : move === "last" ? rows.length - 1 : item.index + move) }
                else if (event.key === "ArrowRight" && row.kind === "directory") { event.preventDefault(); if (row.expanded) focusRow(item.index + 1); else toggle(row) }
                else if (event.key === "ArrowLeft" && row.expanded) { event.preventDefault(); toggle(row) }
                else if (event.key === "ContextMenu" || (event.shiftKey && event.key === "F10")) { event.preventDefault(); setMenu(row) }
              }} data-row={item.index}>
              {row.kind === "directory" && <Chevron open={row.expanded} />}
              <FileTypeIcon path={row.path} folder={row.kind === "directory"} open={row.expanded} />
              <span className="truncate">{row.label}{row.symlink && <span className="text-muted-foreground"> ↗</span>}</span>
              {status && <span className="ml-auto flex" aria-label={`Git status ${status}`}><StatusLetter status={status} /></span>}
            </button>
            <span className={ON_HOVER}><Action label={`Actions for ${row.path}`} tabIndex={-1} onClick={() => setMenu(row)}><MoreHorizontalIcon /></Action></span>
          </div>
        })}
      </div>
      {Object.values(children).some(tree => tree.truncated) && <p className="wb-empty">Some folders have more than 10,000 entries. Use quick open to find a file.</p>}
    </div>
    {menu && <div className="shrink-0 border-t bg-muted p-2" aria-label="File actions">
      <div className="flex items-center justify-between"><span className="truncate px-2 text-xs font-medium">{menu === "root" ? "Worktree" : menu.path}</span><button className="wb-action" onClick={() => setMenu(null)}>Close</button></div>
      <div className="flex flex-wrap">
        <button className="wb-action" onClick={() => create(false)}>New file</button><button className="wb-action" onClick={() => create(true)}>New folder</button>
        {menu !== "root" && <>
          {mention !== undefined && <button className="wb-action" disabled={!mention} onClick={() => { if (mention) addToChat(mention) }}>Add to chat</button>}
          <button className="wb-action" onClick={() => { void copyText(menu.path).then(() => toast("Path copied")).catch(() => toast.error("Could not copy the path")); setMenu(null) }}>Copy path</button>
          <button className="wb-action" disabled={hasDrafts(menu.path)} onClick={() => {
            const from = menu.path
            setAction({ title: "Rename", description: "Enter a new path. Existing files are never overwritten.", initial: from, action: "Rename", run: async to => {
              await client.rename(from, to)
              closeTabs(from)
              const moved = new Set([from, to])
              await workbench.settle(moved)
              undoToast("Renamed", () => { void client.rename(to, from).then(() => workbench.settle(moved)).catch(error => toast.error(error.message)) })
            } })
            setMenu(null)
          }}>Rename</button>
          <button className="wb-action text-destructive" disabled={hasDrafts(menu.path)} onClick={() => {
            const path = menu.path
            setAction({ title: "Delete from disk?", description: `${path} will be deleted permanently. Only files and empty folders can be deleted.`, action: "Delete", destructive: true, run: async () => { await client.delete(path, includeIgnored); closeTabs(path); await workbench.settle(new Set([path])) } })
            setMenu(null)
          }}>Delete</button>
          {mention === null && <p className="px-2 text-xs text-muted-foreground">Add to chat works only for files in the session's directory.</p>}
          {hasDrafts(menu.path) && <p className="px-2 text-xs text-muted-foreground">Save or close unsaved tabs before renaming or deleting.</p>}
        </>}
      </div>
    </div>}
    {action && <WorkbenchDialog action={action} close={() => setAction(null)} />}
  </div>
}

/** The folders above `path`, outermost first. */
function ancestors(path: string): string[] {
  const parts = path.split("/").slice(0, -1)
  return parts.map((_, index) => parts.slice(0, index + 1).join("/"))
}
