import { lazy, Suspense, useMemo, useRef, useState, type KeyboardEvent, type ReactNode } from "react"
import { cn } from "cn"
import { ListXIcon, SaveAllIcon, XIcon } from "lucide-react"

import { closeWaits, unsaved, useCloseTabs } from "#web/center/close-tabs"
import { activeTab, groupOrder, isPinned, worktreeKey, type CenterTab, type GroupId, type TabId } from "@/center/model"
import { useTabFace } from "#web/center/tab-group"
import { TabActionItems, usePreview } from "#web/center/tab-menu"
import { ContextMenu, ContextMenuContent, ContextMenuTrigger } from "#web/components/ui/context-menu"
import { usePhoneLayout } from "#web/hooks/use-mobile"
import { usePanel } from "#web/router"
import { useApp } from "@/store"
import { hostedWorkbench, useHosted } from "./editors"
import { dirty } from "@/workbench/model"
import { SectionStack } from "./section-stack"
import { Action, ON_HOVER, ROW, Section, treeMove } from "./source-control/parts"
import { useWorktree, worktreeRefOf } from "./use-worktree"

const Outline = lazy(() => import("#web/intel/outline"))

/** The storage id of the split between Open Editors and the files under it. */
export const OPEN_EDITORS_SPLIT = "caudra-open-editors-split"
export const NO_OPEN_EDITORS = "No open editors."
const PHONE_SIZE = "35%"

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

/** The Files panel's body under Open Editors, which starts as its header,
 * or open on a phone with editor tabs to list, until the split is moved. */
export function WithOpenEditors({ children }: { children: ReactNode }) {
  const phone = usePhoneLayout()
  const worktree = useWorktree()
  const listed = useApp(state => Object.values(state.center.tabs).some(isEditor))
  return <SectionStack id={OPEN_EDITORS_SPLIT} sections={[
    { id: "open-editors", title: "Open Editors", defaultSize: PHONE_SIZE, defaultCollapsed: !phone || !listed, render: (open, toggle) => <OpenEditors open={open} toggle={toggle} /> },
    { id: "files-body", title: "Files", fixed: true, render: () => children },
    ...worktree ? [{ id: "outline", title: "Outline", defaultSize: "25%", defaultCollapsed: true, render: (open: boolean, toggle: () => void) => <><button className="wb-action flex min-h-[22px] shrink-0 items-center px-2 text-left text-xs font-semibold pointer-coarse:min-h-11" aria-expanded={open} onClick={toggle}>Outline</button>{open && <Suspense fallback={null}><Outline worktree={worktreeRefOf(worktree)} /></Suspense>}</> }] : [],
  ]} />
}

/** Every file, diff and merge tab, by pane in tab order, VS Code style. */
function OpenEditors({ open, toggle }: { open: boolean; toggle: () => void }) {
  const center = useApp(state => state.center)
  const untitled = useApp(state => state.untitled)
  const shown = activeTab(center)
  const close = useCloseTabs()
  const listings = useMemo<Listing[]>(() => groupOrder(center.root).map(group => ({ group, ids: center.groups[group]?.tabs.filter(id => isEditor(center.tabs[id])) ?? [] })), [center])
  const ids = listings.flatMap(listing => listing.ids)
  const editors = ids.map(id => center.tabs[id]).filter(isEditor)
  const edited = useHosted(() => editors.filter(tab => unsaved(tab, untitled)).length)
  const toSave = useHosted(() => new Set(editors.map(savable).filter(key => key !== null)).size)
  const list = useRef<HTMLDivElement>(null)
  const [active, setActive] = useState<TabId | null>(null)
  const activeIndex = Math.max(0, ids.indexOf(active ?? shown))
  const saveAll = () => {
    const saved = new Set<string>()
    for (const tab of editors) {
      const key = savable(tab)
      if (key === null || saved.has(key)) continue
      saved.add(key)
      void hostedWorkbench(worktreeKey(tab))!.workbench.save(tab.path)
    }
  }
  const closeSaved = () => close(ids.filter(id => !isPinned(center, id) && !unsaved(center.tabs[id]!, untitled) && !closeWaits(center.tabs[id]!)))
  const focusRow = (index: number) => {
    const target = ids[Math.max(0, Math.min(ids.length - 1, index))]
    if (target === undefined) return
    setActive(target)
    list.current?.querySelector<HTMLElement>(`[data-tab-row="${CSS.escape(target)}"]`)?.focus()
  }
  return <Section title="Open Editors" note={edited > 0 ? `${edited} unsaved` : undefined} open={open} toggle={toggle} className="flex-1" actions={<>
    <Action label="Save all" disabled={toSave === 0} onClick={saveAll}><SaveAllIcon /></Action>
    <Action label="Close saved" disabled={ids.length === 0} onClick={closeSaved}><ListXIcon /></Action>
  </>}>
    <div ref={list} role="listbox" aria-label="Open editors" className="min-h-0 flex-1 overflow-auto overscroll-contain" data-testid="open-editors">
      {ids.length === 0 && <p className="wb-empty">{NO_OPEN_EDITORS}</p>}
      {listings.map((listing, number) => listing.ids.length > 0 && <div key={listing.group} role="group" aria-label={listings.length > 1 ? `Group ${number + 1}` : undefined}>
        {listings.length > 1 && <div aria-hidden className="px-2 pt-1 text-[11px] text-muted-foreground">Group {number + 1}</div>}
        {listing.ids.map(id => {
          const index = ids.indexOf(id)
          return <EditorRow key={id} id={id} group={listing.group} shown={id === shown} tabbable={index === activeIndex}
            onKeyDown={event => {
              const move = treeMove(event.key, index, ids.length)
              if (move !== null) { event.preventDefault(); focusRow(move) }
            }} />
        })}
      </div>)}
    </div>
  </Section>
}

type RowProps = { id: TabId; group: GroupId; shown: boolean; tabbable: boolean; onKeyDown: (event: KeyboardEvent<HTMLButtonElement>) => void }

function EditorRow({ id, group, shown, tabbable, onKeyDown }: RowProps) {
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
          onClick={() => { focus(id); if (phone) setPanel("chat") }} onKeyDown={onKeyDown}>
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
