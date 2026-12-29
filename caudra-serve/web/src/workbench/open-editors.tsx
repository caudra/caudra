import { useMemo, useRef, useState, type KeyboardEvent } from "react"
import { cn } from "cn"
import { ListXIcon, PanelsTopLeftIcon, SaveAllIcon, XIcon } from "lucide-react"

import { closeWaits, unsaved, useCloseTabs } from "#web/center/close-tabs"
import { activeTab, groupOrder, isPinned, worktreeKey, type CenterTab, type GroupId, type TabId } from "@/center/model"
import { useTabFace } from "#web/center/tab-group"
import { TabActionItems, usePreview } from "#web/center/tab-menu"
import { Sticky } from "#web/components/surfaces/sticky"
import { ContextMenu, ContextMenuContent, ContextMenuTrigger } from "#web/components/ui/context-menu"
import { Dialog, DialogBody, DialogContent, DialogTitle } from "#web/components/ui/dialog"
import { DropdownMenuItem } from "#web/components/ui/dropdown-menu"
import { useFocusReturn } from "#web/hooks/use-focus-return"
import { usePhoneLayout } from "#web/hooks/use-mobile"
import { usePanel } from "#web/router"
import { useApp } from "@/store"
import { hostedWorkbench, useHosted } from "./editors"
import { dirty } from "@/workbench/model"
import { Action, ON_HOVER, ROW, treeMove } from "./source-control/parts"

export const NO_OPEN_EDITORS = "No open editors."

type EditorTab = Extract<CenterTab, { kind: "file" | "diff" | "merge" }>
type Listing = { group: GroupId; ids: TabId[] }

function isEditor(tab: CenterTab | undefined): tab is EditorTab {
  return tab?.kind === "file" || tab?.kind === "diff" || tab?.kind === "merge"
}

/** The edited document behind `tab` that Save all writes: a file's, or a
 * working-tree diff's. A merge result waits for Complete Merge. */
function savable(tab: EditorTab): string | null {
  if (tab.kind === "merge" || (tab.kind === "diff" && tab.target !== "working")) return null
  const documents = hostedWorkbench(worktreeKey(tab))?.workbench.documents
  const document = documents && Object.hasOwn(documents, tab.path) ? documents[tab.path] : undefined
  return document && dirty(document) && !document.saving ? `${worktreeKey(tab)}\n${tab.path}` : null
}

function useEditors() {
  const center = useApp(state => state.center)
  const untitled = useApp(state => state.untitled)
  const shown = activeTab(center)
  const close = useCloseTabs()
  const listings = useMemo<Listing[]>(() => groupOrder(center.root).map(group => ({ group, ids: center.groups[group]?.tabs.filter(id => isEditor(center.tabs[id])) ?? [] })), [center])
  const ids = listings.flatMap(listing => listing.ids)
  const editors = ids.map(id => center.tabs[id]).filter(isEditor)
  const edited = useHosted(() => editors.filter(tab => unsaved(tab, untitled)).length)
  const canSave = useHosted(() => editors.some(tab => savable(tab) !== null))
  const saveAll = () => {
    const saved = new Set<string>()
    for (const tab of editors) {
      const key = savable(tab)
      if (key === null || saved.has(key)) continue
      saved.add(key)
      void hostedWorkbench(worktreeKey(tab))!.workbench.save(tab.path)
    }
  }
  const closable = (id: TabId) => !isPinned(center, id) && !unsaved(center.tabs[id]!, untitled) && !closeWaits(center.tabs[id]!)
  const canClose = useHosted(() => ids.some(closable))
  return { listings, ids, shown, edited, canSave, saveAll, canClose, closeSaved: () => close(ids.filter(closable)) }
}

export function EditorItems({ show }: { show: () => void }) {
  const { edited, canSave, saveAll, canClose, closeSaved } = useEditors()
  return <>
    <DropdownMenuItem onSelect={show}><PanelsTopLeftIcon />Open editors{edited > 0 && <span className="ml-auto text-xs text-muted-foreground">{edited} unsaved</span>}</DropdownMenuItem>
    <DropdownMenuItem disabled={!canSave} onSelect={saveAll}><SaveAllIcon />Save all</DropdownMenuItem>
    <DropdownMenuItem disabled={!canClose} onSelect={closeSaved}><ListXIcon />Close saved</DropdownMenuItem>
  </>
}

export function OpenEditors({ dismiss }: { dismiss: () => void }) {
  const { listings, ids, shown, edited, canSave, saveAll, canClose, closeSaved } = useEditors()
  const returnFocus = useFocusReturn(true)
  const list = useRef<HTMLDivElement>(null)
  const [active, setActive] = useState<TabId | null>(null)
  const activeIndex = Math.max(0, ids.indexOf(active ?? shown))
  const focusRow = (index: number) => {
    const target = ids[Math.max(0, Math.min(ids.length - 1, index))]
    if (target === undefined) return
    setActive(target)
    list.current?.querySelector<HTMLElement>(`[data-tab-row="${CSS.escape(target)}"]`)?.focus()
  }
  return <Dialog open onOpenChange={open => { if (!open) dismiss() }}>
    <DialogContent aria-describedby={undefined} foldable={false} className="gap-2 sm:max-w-lg" onCloseAutoFocus={returnFocus}
      onOpenAutoFocus={event => { if (ids.length) { event.preventDefault(); focusRow(activeIndex) } }}>
      <div className="flex items-center gap-1 pr-8">
        <DialogTitle className="mr-auto">Open editors{edited > 0 && <span className="ml-2 text-xs font-normal text-muted-foreground">{edited} unsaved</span>}</DialogTitle>
        <Action label="Save all" disabled={!canSave} onClick={saveAll}><SaveAllIcon /></Action>
        <Action label="Close saved" disabled={!canClose} onClick={closeSaved}><ListXIcon /></Action>
      </div>
      <DialogBody ref={list} role="listbox" aria-label="Open editors" className="overscroll-contain" data-testid="open-editors">
        {ids.length === 0 && <p className="wb-empty">{NO_OPEN_EDITORS}</p>}
        {listings.map((listing, number) => listing.ids.length > 0 && <div key={listing.group} role="group" aria-label={listings.length > 1 ? `Group ${number + 1}` : undefined}>
          {listings.length > 1 && <Sticky aria-hidden className="-mx-4 px-6 pt-1 text-[11px] text-muted-foreground">Group {number + 1}</Sticky>}
          {listing.ids.map(id => {
            const index = ids.indexOf(id)
            return <EditorRow key={id} id={id} group={listing.group} dismiss={dismiss} shown={id === shown} tabbable={index === activeIndex}
              onKeyDown={event => {
                const move = treeMove(event.key, index, ids.length)
                if (move !== null) { event.preventDefault(); focusRow(move) }
              }} />
          })}
        </div>)}
      </DialogBody>
    </DialogContent>
  </Dialog>
}

type RowProps = { id: TabId; group: GroupId; dismiss: () => void; shown: boolean; tabbable: boolean; onKeyDown: (event: KeyboardEvent<HTMLButtonElement>) => void }

function EditorRow({ id, group, dismiss, shown, tabbable, onKeyDown }: RowProps) {
  const tab = useApp(state => state.center.tabs[id])!
  const face = useTabFace(tab)
  const preview = usePreview(id)
  const pinned = useApp(state => isPinned(state.center, id))
  const focus = useApp(state => state.focusCenterTab)
  const close = useCloseTabs()
  const phone = usePhoneLayout()
  const { setPanel } = usePanel()
  return <ContextMenu>
    <ContextMenuTrigger asChild>
      <div className={cn(ROW, "h-6 pointer-coarse:h-11", shown && "bg-accent/50")}>
        <button role="option" aria-selected={shown} tabIndex={tabbable ? 0 : -1} data-tab-row={id} title={face.title}
          className="flex h-full min-w-0 flex-1 cursor-default items-center gap-1.5 pl-2 text-left text-[13px] focus-visible:outline-1 focus-visible:-outline-offset-1 focus-visible:outline-ring [&_svg]:size-3.5 [&_svg]:shrink-0"
          onClick={() => { dismiss(); focus(id); if (phone) setPanel("chat") }} onKeyDown={onKeyDown}>
          {face.icon}
          <span className={cn("truncate", preview && "italic")}>{face.label}</span>
          {face.extra}
        </button>
        {!pinned && <span className={ON_HOVER}><Action label={`Close ${face.label}`} tabIndex={-1} disabled={face.busy} onClick={() => close([id])}><XIcon /></Action></span>}
      </div>
    </ContextMenuTrigger>
    <ContextMenuContent>
      <TabActionItems id={id} group={group} kind="context" />
    </ContextMenuContent>
  </ContextMenu>
}
