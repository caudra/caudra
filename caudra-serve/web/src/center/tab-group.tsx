import { Fragment, useContext, useEffect, useLayoutEffect, useMemo, useRef, useState, useSyncExternalStore, type KeyboardEvent, type PointerEvent, type ReactNode } from "react"
import { cn } from "cn"
import {
  AppWindowIcon,
  EllipsisIcon,
  FileIcon,
  GitCommitHorizontalIcon,
  GitCompareArrowsIcon,
  GitGraphIcon,
  GitPullRequestIcon,
  GlobeIcon,
  HouseIcon,
  KanbanIcon,
  LoaderCircleIcon,
  MessageSquareIcon,
  MessageSquarePlusIcon,
  MonitorIcon,
  PinIcon,
  PlusIcon,
  SquareTerminalIcon,
  VenetianMaskIcon,
  XIcon,
} from "lucide-react"
import { useShallow } from "zustand/react/shallow"

import { Favicon } from "#web/browser/favicon"
import { INCOGNITO } from "#web/browser/model"
import { attachmentsWaiting } from "@/sessions/send-to"
import { useCloseTabs } from "#web/center/close-tabs"
import { useCenter } from "#web/center/context"
import { PanelToggle } from "#web/center/panel-toggle"
import { placeTab } from "#web/center/place-tab"
import { HOME_LABEL, NEW_CHAT, TabActionItems, usePreview } from "#web/center/tab-menu"
import { useMachineNotes, useNewTabItems, type NewTabItem } from "#web/center/new-tab-items"
import { MachineMark } from "#web/nodes/machine-mark"
import { draggedItem, dropZone, endDrag, insertionIndex, openable, opensTab, startTabDrag, useDragged, type DropZone } from "#web/center/dnd"
import { MENTION_DROP, mentionFiles, mentionTargetAt } from "#web/center/mention-drop"
import {
  activeTab,
  browserProjectKey,
  flatTabs,
  groupOf,
  groupOrder,
  HOME_TAB,
  isWorktreeTab,
  worktreeKey,
  isPinned,
  topRightGroup,
  tabId,
  untitledTitle,
  type CenterTab,
  type GroupId,
  type TabId,
} from "@/center/model"
import { FileTypeIcon } from "#web/components/file-icon"
import { useIncognito } from "@/incognito"
import { collectRepositories, scopedRepositories, searchNoun } from "#web/integrations/change-requests/search-model"
import { requestNames } from "#web/integrations/change-requests/naming"
import { descriptorForHost } from "@/integrations/connection"
import { Button } from "#web/components/ui/button"
import {
  ContextMenu,
  ContextMenuContent,
  ContextMenuTrigger,
} from "#web/components/ui/context-menu"
import {
  Sheet,
  SheetContent,
  SheetDescription,
  SheetHeader,
  SheetTitle,
} from "#web/components/ui/sheet"
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuGroup,
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuPortal,
  DropdownMenuSeparator,
  DropdownMenuSub,
  DropdownMenuSubContent,
  DropdownMenuSubTrigger,
  DropdownMenuTrigger,
} from "#web/components/ui/dropdown-menu"
import type { TitlePart } from "#web/lib/document-title"
import { ALL_TABS, TAB_SWITCHER } from "#web/lib/menu-labels"
import { nodeOf } from "@/lib/node"
import { baseName } from "@/lib/paths"
import { COARSE_POINTER } from "#web/lib/soft-keyboard"
import { NO_PROJECTS, PLACE_SEPARATOR } from "@/projects/api"
import { sessionTitle, UNTITLED_SESSION } from "#web/chat/chat-pane"
import { ATTENTION_LABELS, sessionAttention, sessionMode } from "@/sessions/organization"
import { MODE_TONES } from "#web/sessions/session-row"
import { pickedName } from "@/spaces/place"
import { machineLabel, NO_STATUS, projectsOf, StoreContext, terminalKey, useApp, watchFields } from "@/store"
import { computerTerminalLabel, terminalLabel } from "@/terminal/api"
import { PROGRESS_FAILED, PROGRESS_PAUSED, progressLabel, type Progress } from "@/terminal/signals"
import { useHostedWorkbench } from "#web/workbench/editors"
import { FileTabTools } from "#web/workbench/file-tab-tools"
import { DropOverlay } from "#web/workbench/uploads/drop-zone"
import { compareTitle, mergePreviewNote } from "@/workbench/compare"
import { dirty, SHORT_HASH } from "@/workbench/model"
import { useCommitDetail } from "#web/workbench/source-control/commit-detail"
import { keyOf, useWorktree } from "#web/workbench/use-worktree"

export const EXITED = "Exited"
const useTabDetails = watchFields("integrations", "projectTree", "nodeProjects", "changeRequestTitles", "terminals", "nodeListing", "info", "group", "space", "spaces", "terminalStatus", "browserPages", "untitled")
const useTabLayout = watchFields("center", "focusCenterTab", "keepCenterTab", "unpinCenterTab")
export const NEEDS_ATTENTION = "Rang the bell"
export const SYNC_MARK = "sync"
export const SYNC_NOTE = "Shows the latest screen rather than every byte"
export const UNSAVED = "Unsaved changes"
const NEW_TAB = "New tab"
const ALL_PROJECTS = "All projects"
const NEW_BROWSER_TAB = "New tab"
const GRAPH = "Graph"
const BOARD = "Board"
const COMPARE = "Compare"
/** How a diff tab's label names the working tree as a side. */
const WORKING = "working"
const ZONE_CLASS: Record<DropZone, string> = {
  left: "inset-y-0 left-0 w-1/2",
  right: "inset-y-0 right-0 w-1/2",
  top: "inset-x-0 top-0 h-1/2",
  bottom: "inset-x-0 bottom-0 h-1/2",
  center: "inset-0",
}
const MIDDLE_BUTTON = 1
const TAB_ACTION =
  "flex min-h-8.5 min-w-7 items-center justify-center pointer-coarse:min-h-11 pointer-coarse:min-w-11 hover:bg-accent focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-ring [&_svg]:size-3.5"
const BACK = (index: number, count: number) => (index - 1 + count) % count
const FORTH = (index: number, count: number) => (index + 1) % count
const FOCUS_STEP: Record<string, (index: number, count: number) => number> = {
  ArrowLeft: BACK,
  ArrowRight: FORTH,
  Home: () => 0,
  End: (_, count) => count - 1,
}
const VERTICAL_STEP: Record<string, (index: number, count: number) => number> = { ...FOCUS_STEP, ArrowUp: BACK, ArrowDown: FORTH }

/** A program's progress report, as its tab shows it. */
function ProgressNote({ progress }: { progress: Progress }) {
  const label = progressLabel(progress)
  return (
    <span
      className={cn(
        "text-xs tabular-nums",
        progress.state === PROGRESS_FAILED ? "text-destructive" : progress.state === PROGRESS_PAUSED ? "text-muted-foreground" : "text-primary"
      )}
      data-testid="terminal-progress"
      data-state={progress.state}
    >
      {progress.percent === null ? <LoaderCircleIcon aria-label={label} className="animate-spin motion-reduce:animate-none" /> : label}
    </span>
  )
}

function moveTabFocus(event: KeyboardEvent<HTMLElement>) {
  const step = (event.currentTarget.getAttribute("aria-orientation") === "vertical" ? VERTICAL_STEP : FOCUS_STEP)[event.key]
  const tabs = [...event.currentTarget.querySelectorAll<HTMLElement>('[role="tab"]')]
  const index = tabs.indexOf(document.activeElement as HTMLElement)
  if (step === undefined || index < 0) return
  event.preventDefault()
  tabs[step(index, tabs.length)]?.focus()
}

interface TabFace {
  icon: ReactNode
  label: string
  title?: string
  extra?: ReactNode
  data?: Record<string, string | boolean | undefined>
  /** Whether closing waits, as a file does while it saves. */
  busy?: boolean
  /** What the page's title names the tab by, when not its label. */
  heading?: string
  /** Where the tab's content lives, narrowest first, as the page's title names it. */
  place?: TitlePart[]
  unsaved?: boolean
  /** Whether a tab bar shows only its icon, naming it by its title. */
  iconOnly?: boolean
}

/** What a diff tab compares: the index, the working tree, a commit, or a range of commits. */
function diffLabel({ target, revision = "", base = "" }: Extract<CenterTab, { kind: "diff" }>): string {
  switch (target) {
    case "staged": return "staged"
    case "commit": return revision.slice(0, SHORT_HASH)
    case "range": return `${base.slice(0, SHORT_HASH)}..${revision.slice(0, SHORT_HASH)}`
    case "compare": return `${base.slice(0, SHORT_HASH) || WORKING}..${revision.slice(0, SHORT_HASH) || WORKING}`
    default: return "diff"
  }
}

function OtherWorktree({ name, tree }: { name: string; tree: string }) {
  const current = useWorktree()
  if (!current || keyOf(current) === tree) return null
  return <span className="max-w-24 truncate text-xs text-muted-foreground" data-testid="tab-worktree">{name}</span>
}

/** What a tab shows of itself: an icon, a name, and a note on its state. */
export function useTabFace(tab: CenterTab): TabFace {
  const requestSigil = useTabDetails(state => tab.kind === "change-request" ? requestNames(descriptorForHost(state.integrations, tab.host)?.capabilities).sigil : "")
  const requestNoun = useTabDetails(state => {
    if (tab.kind !== "pull-requests" || !state.integrations) return "Change requests"
    const repos = collectRepositories([...(state.projectTree ?? []), ...Object.values(state.nodeProjects).flat()], state.integrations)
    const noun = searchNoun(scopedRepositories(repos, tab))
    return `${noun.charAt(0).toUpperCase()}${noun.slice(1)}s`
  })
  const requestTitle = useTabDetails(state => tab.kind === "change-request" ? state.changeRequestTitles[tabId(tab)] : undefined)
  const terminal = useTabDetails((state) =>
    tab.kind === "terminal" ? state.terminals.find((listed) => listed.id === tab.id && nodeOf(listed) === tab.node) : undefined
  )
  const machine = useTabDetails((state) => (tab.kind === "terminal" || tab.kind === "chat" || tab.kind === "computer" ? machineLabel(state, tab.node) : null))
  const chatTitle = useApp((state) =>
    tab.kind === "chat" ? (state.sessions[tab.session]?.title ?? state.known[tab.session]?.title ?? null) : null
  )
  const chatCwd = useApp((state) =>
    tab.kind === "chat" ? (state.sessions[tab.session]?.cwd ?? state.known[tab.session]?.cwd ?? null) : null
  )
  const projectRoot = useTabDetails((state) =>
    tab.kind === "browser" || tab.kind === "browser-new" ? (projectsOf(state, tab.node)?.find((project) => project.id === tab.project)?.root ?? null) : null
  )
  const pill = useApp((state) => (tab.kind === "chat" ? sessionAttention(state, tab.session) : null))
  const mode = useApp((state) => (tab.kind === "chat" ? sessionMode(state, tab.session) : "build"))
  const scopeName = useTabDetails((state) => (tab.kind !== "home" ? null : state.group === null ? pickedName(state) : baseName(state.group.root)))
  const status = useTabDetails((state) => (tab.kind === "terminal" ? state.terminalStatus[terminalKey(tab.id, tab.node)] : undefined)) ?? NO_STATUS
  const page = useTabDetails((state) =>
    tab.kind === "browser" ? state.browserPages[browserProjectKey(tab.node, tab.project)]?.find((listed) => listed.id === tab.page) : undefined
  )
  const hosted = useHostedWorkbench(isWorktreeTab(tab) ? worktreeKey(tab) : null)
  const commit = useCommitDetail(tab.kind === "commit" ? (hosted?.client ?? null) : null, tab.kind === "commit" ? tab.id : null)
  const worktreeName = hosted ? baseName(hosted.worktree.root) : null
  const privateRunning = useIncognito((chats) => (tab.kind === "incognito" ? (chats[tab.id]?.running ?? false) : false))
  const drafts = useTabDetails((state) => state.untitled)
  const written = useSyncExternalStore(drafts.subscribe, () => tab.kind === "untitled" && drafts.text(tab.nonce) !== "")
  switch (tab.kind) {
    case "home":
      return {
        icon: <HouseIcon aria-hidden />,
        label: HOME_LABEL,
        title: scopeName === null ? HOME_LABEL : `${HOME_LABEL}${PLACE_SEPARATOR}${scopeName}`,
        iconOnly: true,
        data: { "data-testid": "home-tab" },
        place: [scopeName],
      }
    case "chat":
      return {
        icon:
          pill === "working" ? (
            <LoaderCircleIcon aria-hidden className={cn(MODE_TONES[mode], "animate-spin motion-reduce:animate-none")} />
          ) : (
            <MessageSquareIcon aria-hidden />
          ),
        label: sessionTitle({ title: chatTitle }),
        title: [chatTitle || UNTITLED_SESSION, machine, chatCwd].filter((line) => line !== null).join("\n"),
        extra: (
          <>
            {machine !== null && <span className="max-w-24 truncate text-xs text-muted-foreground">{machine}</span>}
            {pill !== null && pill !== "working" && (
              <span role="img" aria-label={ATTENTION_LABELS[pill]} className="size-2 shrink-0 rounded-full bg-primary" data-testid="chat-attention" />
            )}
          </>
        ),
        data: { "data-testid": "chat-tab", "data-session-id": tab.session, "data-attention": pill ?? undefined },
        place: [chatCwd && baseName(chatCwd), machine],
      }
    case "chat-new":
      return { icon: <MessageSquarePlusIcon aria-hidden />, label: NEW_CHAT, data: { "data-testid": "chat-tab" }, place: [tab.cwd && baseName(tab.cwd)] }
    case "incognito":
      return {
        icon: privateRunning ? <LoaderCircleIcon aria-hidden className="animate-spin text-incognito motion-reduce:animate-none" /> : <VenetianMaskIcon aria-hidden className="text-incognito" />,
        label: INCOGNITO,
        data: { "data-testid": "incognito-tab", "data-running": privateRunning },
      }
    case "change-request":
      return { icon: <GitPullRequestIcon aria-hidden />, label: `${requestSigil}${tab.number}${requestTitle ? ` ${requestTitle}` : ""}`, title: `${tab.host}/${tab.repo}`, place: [tab.repo] }
    case "pull-requests":
      return { icon: <GitPullRequestIcon aria-hidden />, label: requestNoun, title: tab.repo ? `${tab.host}/${tab.repo}` : tab.host ?? ALL_PROJECTS, place: [tab.repo ?? tab.host ?? ALL_PROJECTS] }
    case "app":
      return { icon: <AppWindowIcon aria-hidden />, label: tab.app, data: { "data-testid": "app-tab" } }
    case "terminal":
      return {
        icon: terminal?.computer === undefined ? <SquareTerminalIcon aria-hidden /> : <MonitorIcon aria-hidden />,
        label:
          terminal?.computer === undefined
            ? status.title || (terminal ? terminalLabel(terminal) : "Terminal")
            : computerTerminalLabel(terminal.computer, tab.id, status.title),
        place: [terminal && (terminal.computer ?? baseName(terminal.cwd)), machine],
        extra: (
          <>
            {machine !== null && <span className="max-w-24 truncate text-xs text-muted-foreground">{machine}</span>}
            {status.sync && !terminal?.exited && (
              <span title={SYNC_NOTE} className="rounded border px-1 text-[0.65rem] text-muted-foreground" data-testid="terminal-sync">
                {SYNC_MARK}
              </span>
            )}
            {status.progress !== null && !terminal?.exited && <ProgressNote progress={status.progress} />}
            {status.attention && (
              <span role="img" aria-label={NEEDS_ATTENTION} className="size-2 shrink-0 rounded-full bg-primary" data-testid="terminal-attention" />
            )}
            {terminal?.exited && <span className="text-xs text-muted-foreground">{EXITED}</span>}
          </>
        ),
        data: { "data-testid": "terminal-tab", "data-exited": terminal?.exited ?? false, "data-node": tab.node, "data-computer": terminal?.computer },
      }
    case "computer":
      return {
        icon: <MonitorIcon aria-hidden />,
        label: tab.name,
        extra: machine !== null && <span className="max-w-24 truncate text-xs text-muted-foreground">{machine}</span>,
        data: { "data-testid": "computer-tab", "data-node": tab.node },
        place: [machine],
      }
    case "browser":
      return {
        icon: page?.loading ? (
          <LoaderCircleIcon aria-hidden className="animate-spin motion-reduce:animate-none" />
        ) : page ? (
          <Favicon source={page.favicon} />
        ) : (
          <GlobeIcon aria-hidden />
        ),
        label: page?.title || NEW_BROWSER_TAB,
        extra: (
          <>
            {page?.incognito && <VenetianMaskIcon role="img" aria-label={INCOGNITO} className="size-3.5 shrink-0 text-muted-foreground" />}
            {page?.owner === "agent" && <span className="rounded border px-1 text-[0.65rem] text-muted-foreground">Agent</span>}
          </>
        ),
        data: { "data-testid": "browser-tab", "data-owner": page?.owner, "data-incognito": page?.incognito },
        place: [projectRoot && baseName(projectRoot)],
      }
    case "browser-new":
      return {
        icon: tab.incognito ? <VenetianMaskIcon role="img" aria-label={INCOGNITO} /> : <GlobeIcon aria-hidden />,
        label: NEW_BROWSER_TAB,
        data: { "data-testid": "browser-tab", "data-incognito": tab.incognito ?? false },
        place: [projectRoot && baseName(projectRoot)]
      }
    case "untitled":
      return {
        icon: <FileIcon aria-hidden />,
        label: untitledTitle(tab),
        extra: written && <span role="img" aria-label={UNSAVED} className="size-2 shrink-0 rounded-full bg-foreground" />,
        data: { "data-testid": "untitled-tab" },
        unsaved: written,
      }
    case "file":
    case "diff":
    case "merge": {
      const documents = hosted?.workbench.documents
      const document = tab.kind !== "diff" && documents && Object.hasOwn(documents, tab.path) ? documents[tab.path] : undefined
      const edited = document !== undefined && dirty(document)
      const name = tab.kind === "diff" && tab.from ? `${baseName(tab.from)} → ${baseName(tab.path)}` : baseName(tab.path)
      return {
        icon: <FileTypeIcon path={tab.path} className="size-3.5 shrink-0" />,
        label: tab.kind === "file" ? name : tab.kind === "merge" ? `${name} (merge)` : tab.target === "revision" ? `${name} @ ${tab.revision?.slice(0, SHORT_HASH)}` : `${name} (${diffLabel(tab)})`,
        title: tab.kind === "diff" && tab.from ? `${tab.from} → ${tab.path}` : tab.path,
        extra: (
          <>
            {worktreeName !== null && <OtherWorktree name={worktreeName} tree={worktreeKey(tab)} />}
            {edited && <span role="img" aria-label={UNSAVED} className="size-2 shrink-0 rounded-full bg-foreground" />}
          </>
        ),
        data: { "data-testid": `${tab.kind}-tab`, "data-path": tab.path },
        busy: document?.saving,
        place: [worktreeName],
        unsaved: edited,
      }
    }
    case "graph": {
      const name = worktreeName ?? GRAPH
      return { icon: <GitGraphIcon aria-hidden />, label: name, title: `Graph of ${name}`, data: { "data-testid": "graph-tab" }, heading: GRAPH, place: [worktreeName] }
    }
    case "board": {
      const name = worktreeName ?? BOARD
      return { icon: <KanbanIcon aria-hidden />, label: name, title: `Board of ${name}`, data: { "data-testid": "board-tab" }, heading: BOARD, place: [worktreeName] }
    }
    case "commit": {
      const short = tab.id.slice(0, SHORT_HASH)
      const summary = commit?.kind === "ready" ? commit.value.summary : null
      return {
        icon: <GitCommitHorizontalIcon aria-hidden />,
        label: summary === null ? short : `${short} ${summary}`,
        title: summary === null ? `Commit ${tab.id}` : `${summary}\n${tab.id}`,
        data: { "data-testid": "commit-tab" },
        place: [worktreeName],
      }
    }
    case "compare": {
      const title = compareTitle(tab)
      return { icon: <GitCompareArrowsIcon aria-hidden />, label: title, title: `${COMPARE} ${title}`, data: { "data-testid": "compare-tab" }, place: [worktreeName] }
    }
    case "merge-preview": {
      const name = baseName(tab.path)
      return {
        icon: <FileTypeIcon path={tab.path} className="size-3.5 shrink-0" />,
        label: `${name} (merge preview)`,
        title: `${tab.path}\n${mergePreviewNote(tab.headLabel, tab.baseLabel)}`,
        data: { "data-testid": "merge-preview-tab", "data-path": tab.path },
        place: [worktreeName],
      }
    }
  }
}

/** A submenu that opens a tab in one of `places`, each named with its machine,
 * and greyed out with the reason its machine refuses. */
function OpenInMenu({ item }: { item: NewTabItem }) {
  const places = item.places ?? []
  const { names, refusals } = useMachineNotes([...new Set(places.map((place) => place.node))])
  return (
    <DropdownMenuSub>
      <DropdownMenuSubTrigger data-testid={item.id} disabled={item.disabled}>
        {item.icon}
        {item.label}
      </DropdownMenuSubTrigger>
      <DropdownMenuPortal>
        <DropdownMenuSubContent className="max-h-(--radix-dropdown-menu-content-available-height) max-w-80 overflow-y-auto">
          {places.length === 0 ? (
            <DropdownMenuItem disabled>{item.empty ?? NO_PROJECTS}</DropdownMenuItem>
          ) : (
            places.map((place) => {
              const refusal = item.refuses ? refusals[place.node] : null
              const note = refusal ?? names[place.node]
              return (
                <DropdownMenuItem key={place.key} disabled={refusal != null} onSelect={place.open} data-testid="open-in">
                  <span className="min-w-0 flex-1 truncate">{place.label}</span>
                  {names[place.node] && <MachineMark node={place.node} />}
                  {note && <span className="max-w-1/2 truncate text-xs text-muted-foreground">{note}</span>}
                </DropdownMenuItem>
              )
            })
          )}
        </DropdownMenuSubContent>
      </DropdownMenuPortal>
    </DropdownMenuSub>
  )
}

/** The New tab menu: a plus button in a tab bar, or a labelled one that `wide` stretches across a list. */
function NewTabMenu({ group, wide = false, opened }: { group: GroupId; wide?: boolean; opened?: () => void }) {
  const opening = useRef(false)
  const [shown, setShown] = useState(false)
  const sections = useNewTabItems(group, () => {
    opening.current = true
    opened?.()
  }, shown)
  // While the menu shrinks away, an item sliding off the pointer would focus the menu and take the new tab's keys.
  const keepNewTabFocus = (event: PointerEvent) => {
    if (opening.current) event.preventDefault()
  }
  return (
    <DropdownMenu onOpenChange={setShown}>
      <DropdownMenuTrigger asChild>
        {wide ? (
          <Button className="min-h-11 justify-start" variant="outline">
            <PlusIcon />
            {NEW_TAB}
          </Button>
        ) : (
          <Button className="min-h-9 min-w-9 pointer-coarse:min-h-11 pointer-coarse:min-w-11" variant="ghost" size="icon-sm" aria-label={NEW_TAB}>
            <PlusIcon />
          </Button>
        )}
      </DropdownMenuTrigger>
      <DropdownMenuContent
        align="end"
        className="max-w-72"
        onCloseAutoFocus={(event) => {
          // The new tab takes the keyboard, which the trigger must not take back once the menu has closed.
          if (opening.current) event.preventDefault()
          opening.current = false
        }}
      >
        {sections.map((section, index) => (
          <Fragment key={section.id}>
            {index > 0 && <DropdownMenuSeparator />}
            <DropdownMenuGroup>
              {section.label && <DropdownMenuLabel>{section.label}</DropdownMenuLabel>}
              {section.items.map((item) => (
                <Fragment key={item.id}>
                  {item.places ? (
                    <OpenInMenu item={item} />
                  ) : (
                    <DropdownMenuItem disabled={item.disabled} onSelect={item.run} onPointerMove={keepNewTabFocus} onPointerLeave={keepNewTabFocus} data-testid={item.id}>
                      {item.icon}
                      {item.label}
                    </DropdownMenuItem>
                  )}
                  {item.note && <p className="px-2 pb-1 text-xs text-muted-foreground">{item.note}</p>}
                </Fragment>
              ))}
            </DropdownMenuGroup>
          </Fragment>
        ))}
      </DropdownMenuContent>
    </DropdownMenu>
  )
}

/** How many attachments wait in the draft of `sessionId`, when given. */
function useWaiting(sessionId: string | null): number {
  return useApp((state) => (sessionId !== null ? (state.drafts[sessionId]?.attachments.length ?? 0) : 0))
}

type TabLayout = "strip" | "fill" | "row"

/** A tab with its close or unpin button. `strip` sits among others in a tab
 * bar, `fill` takes a phone's bar alone, and `row` is a line of the phone's
 * list of every tab. Choosing it runs `chosen`. */
function TabButton({ id, group, shown, distinguish, insertBefore = false, layout = "strip", chosen }: { id: TabId; group: GroupId; shown: boolean; distinguish?: boolean; insertBefore?: boolean; layout?: TabLayout; chosen?: () => void }) {
  const { flat } = useCenter()
  const tab = useTabLayout((state) => state.center.tabs[id])!
  const face = useTabFace(tab)
  const waiting = useWaiting(tab.kind === "chat" && !shown ? tab.session : null)
  const fixed = id === HOME_TAB
  const iconOnly = face.iconOnly && layout === "strip"
  const focus = useTabLayout((state) => state.focusCenterTab)
  const preview = usePreview(id)
  const keep = useTabLayout((state) => state.keepCenterTab)
  const pinned = useTabLayout((state) => isPinned(state.center, id))
  const unpin = useTabLayout((state) => state.unpinCenterTab)
  const close = useCloseTabs()
  const [coarse] = useState(() => matchMedia(COARSE_POINTER).matches)
  const dragging = useDragged() !== null
  return (
    <ContextMenu>
      <ContextMenuTrigger asChild disabled={dragging} onContextMenu={dragging ? (event) => event.preventDefault() : undefined}>
        <div
          data-tab-id={id}
          className={cn(
            "flex items-center",
            layout === "strip" && "max-w-60 shrink-0",
            layout === "fill" && "min-w-0 flex-1",
            layout === "row" ? "border-b" : "border-b-2 border-r",
            layout === "row" ? shown && "bg-accent text-foreground" : shown ? "border-b-primary bg-accent text-foreground" : "border-b-transparent text-muted-foreground",
            tab.kind === "incognito" && (shown ? "bg-incognito/15" : "bg-incognito/8"),
            tab.kind === "incognito" && shown && layout !== "row" && "border-b-incognito",
            insertBefore && "shadow-[inset_2px_0_0_0_var(--primary)]"
          )}
        >
          <button
            type="button"
            role="tab"
            aria-selected={shown}
            tabIndex={shown ? 0 : -1}
            draggable={!flat && !coarse && !fixed}
            onDragStart={(event) => startTabDrag(event.dataTransfer, id)}
            onDragEnd={endDrag}
            onClick={() => {
              focus(id)
              chosen?.()
            }}
            onDoubleClick={() => keep(id)}
            onMouseDown={(event) => {
              if (event.button === MIDDLE_BUTTON) event.preventDefault()
            }}
            onAuxClick={(event) => {
              if (event.button !== MIDDLE_BUTTON || pinned || fixed) return
              event.preventDefault()
              close([id])
            }}
            className={cn(
              "flex min-h-8.5 min-w-0 items-center gap-1.5 px-2 text-xs pointer-coarse:min-h-11 hover:bg-accent focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-ring [&_svg]:size-3.5 [&_svg]:shrink-0",
              layout !== "strip" && "flex-1",
              layout === "row" && "px-4 text-sm"
            )}
            aria-label={iconOnly ? face.title : waiting ? `${face.label}, ${attachmentsWaiting(waiting)}` : undefined}
            title={face.title}
            data-preview={preview || undefined}
            data-pinned={pinned || undefined}
            {...face.data}
          >
            {face.icon}
            {!iconOnly && <span className={cn("truncate", preview && "italic")}>{face.label}</span>}
            {distinguish && face.place?.[0] && <span className="max-w-1/3 shrink-0 truncate text-muted-foreground">{face.place[0]}</span>}
            {face.extra}
            {waiting > 0 && (
              <span className="rounded-full bg-primary px-1.5 text-[0.65rem] text-primary-foreground tabular-nums" data-testid="chat-waiting">
                {waiting}
              </span>
            )}
          </button>
          {fixed ? null : pinned ? (
            <button
              type="button"
              aria-label={`Unpin ${face.label}`}
              title={`Unpin ${face.label}`}
              onClick={() => unpin(id)}
              data-testid="unpin-tab"
              className={TAB_ACTION}
            >
              <PinIcon />
            </button>
          ) : (
            <button
              type="button"
              aria-label={`Close ${face.label}`}
              title={`Close ${face.label}`}
              disabled={face.busy}
              onClick={() => close([id])}
              data-testid={tab.kind === "terminal" ? "close-terminal" : "close-tab"}
              className={TAB_ACTION}
            >
              <XIcon />
            </button>
          )}
        </div>
      </ContextMenuTrigger>
      <ContextMenuContent>
        <TabActionItems id={id} group={group} kind="context" />
      </ContextMenuContent>
    </ContextMenu>
  )
}

/** A phone's list of every tab, which opens from the count of tabs in its tab bar, with New tab above the list. */
function TabSwitcher({ tabs, pinnedCount, shown, group, duplicates }: { tabs: TabId[]; pinnedCount: number; shown: TabId | undefined; group: GroupId; duplicates: Set<TabId> }) {
  const [open, setOpen] = useState(false)
  const chose = useRef(false)
  const choose = () => {
    chose.current = true
    setOpen(false)
  }
  return (
    <>
      <Button
        variant="ghost"
        size="icon-sm"
        className="min-h-11 min-w-11"
        aria-label={`${ALL_TABS}, ${tabs.length}`}
        aria-haspopup="dialog"
        data-testid={TAB_SWITCHER}
        onClick={() => setOpen(true)}
      >
        <span aria-hidden className="flex size-5 items-center justify-center rounded-sm border-2 border-current text-[0.65rem] font-semibold tabular-nums">
          {tabs.length}
        </span>
      </Button>
      <Sheet open={open} onOpenChange={setOpen}>
        <SheetContent
          side="bottom"
          className="max-h-[calc(0.8*var(--viewport-height,100dvh))] gap-0 pb-[env(safe-area-inset-bottom)]"
          onCloseAutoFocus={(event) => {
            if (chose.current) event.preventDefault()
            chose.current = false
          }}
        >
          <SheetHeader>
            <SheetTitle>{ALL_TABS}</SheetTitle>
            <SheetDescription className="sr-only">Choose a tab to show, or open a new one.</SheetDescription>
          </SheetHeader>
          <div className="flex shrink-0 flex-col px-4 pb-3">
            <NewTabMenu group={group} wide opened={choose} />
          </div>
          <div role="tablist" aria-label={ALL_TABS} aria-orientation="vertical" onKeyDown={moveTabFocus} className="min-h-0 flex-1 overflow-y-auto border-t">
            {tabs.map((id, position) => (
              <div key={id} className={cn(position === pinnedCount - 1 && pinnedCount < tabs.length && "border-b-2")}>
                <TabButton id={id} group={group} shown={id === shown} distinguish={duplicates.has(id)} layout="row" chosen={choose} />
              </div>
            ))}
          </div>
        </SheetContent>
      </Sheet>
    </>
  )
}

/** A pane: its tab bar, and the slot its tabs' contents move into. Without
 * a `group`, every tab of every pane in one, for a narrow screen. */
export function TabGroupView({ group }: { group: GroupId | null }) {
  const { host, edges, flat } = useCenter()
  const tabs = useApp(useShallow((state) => (group === null ? flatTabs(state.center) : (state.center.groups[group]?.tabs ?? []))))
  const titles = useApp(useShallow((state) => tabs.map((id) => {
    const tab = state.center.tabs[id]
    if (tab?.kind !== "chat") return null
    return sessionTitle({ title: state.sessions[tab.session]?.title ?? state.known[tab.session]?.title ?? null })
  })))
  const duplicates = useMemo(() => {
    const first = new Map<string, TabId>()
    const repeated = new Set<TabId>()
    titles.forEach((title, index) => {
      if (title === null) return
      const id = tabs[index]!
      const match = first.get(title)
      if (match === undefined) first.set(title, id)
      else repeated.add(match).add(id)
    })
    return repeated
  }, [titles, tabs])
  const pinnedCount = useApp((state) => state.center.groups[group ?? groupOrder(state.center.root)[0]!]?.pinned ?? 0)
  const shown = useApp((state) => (group === null ? activeTab(state.center) : state.center.groups[group]?.active))
  const ownGroup = useApp((state) => group ?? state.center.activeGroup)
  const homeGroup = useApp((state) => (flat ? groupOf(state.center, HOME_TAB) : undefined))
  const panes = useApp(useShallow((state) => groupOrder(state.center.root)))
  const focused = useApp((state) => group !== null && state.center.activeGroup === group && Object.keys(state.center.groups).length > 1)
  const cornered = useApp((state) => group !== null && topRightGroup(state.center.root) === group)
  const focusGroup = useApp((state) => state.focusCenterGroup)
  const moveTab = useApp((state) => state.moveCenterTab)
  const splitTab = useApp((state) => state.splitCenterTab)
  const openSession = useApp((state) => state.open)
  const dropFiles = useApp((state) => state.dropFiles)
  const store = useContext(StoreContext)!
  const dragging = useDragged()
  const section = useRef<HTMLElement>(null)
  const slot = useRef<HTMLDivElement>(null)
  const pinnedList = useRef<HTMLDivElement>(null)
  const list = useRef<HTMLDivElement>(null)
  const [insertAt, setInsertAt] = useState<number | null>(null)
  const [zone, setZone] = useState<DropZone | null>(null)
  const [mentionBox, setMentionBox] = useState<DOMRect | null>(null)

  useLayoutEffect(() => {
    const element = slot.current
    if (element === null) return
    for (const id of tabs) {
      const content = host(id)
      if (content.parentElement !== element) placeTab(element, content)
      content.hidden = id !== shown
    }
  }, [tabs, shown, host])

  useEffect(() => {
    const element = section.current
    if (element === null || group === null) return
    const activate = () => focusGroup(group)
    element.addEventListener("pointerdown", activate)
    element.addEventListener("focusin", activate)
    return () => {
      element.removeEventListener("pointerdown", activate)
      element.removeEventListener("focusin", activate)
    }
  }, [group, focusGroup])

  useEffect(() => {
    if (dragging === null) {
      setInsertAt(null)
      setZone(null)
      setMentionBox(null)
    }
  }, [dragging])

  const boxes = (container: HTMLElement | null) => [...(container?.querySelectorAll<HTMLElement>("[data-tab-id]") ?? [])].map((element) => element.getBoundingClientRect())
  const dropIndex = (x: number) => {
    const pinnedBox = pinnedList.current?.getBoundingClientRect()
    return pinnedBox !== undefined && x < pinnedBox.right ? insertionIndex(boxes(pinnedList.current), x) : pinnedCount + insertionIndex(boxes(list.current), x)
  }
  const tabButton = (id: TabId, position: number) => (
    <TabButton key={id} id={id} group={ownGroup} shown={id === shown} distinguish={duplicates.has(id)} insertBefore={insertAt === position} />
  )
  const index = panes.indexOf(ownGroup)
  return (
    <section
      ref={section}
      aria-label={group !== null && panes.length > 1 ? `Pane ${index + 1}` : "Open tabs"}
      className="flex h-full min-h-0 min-w-0 flex-1 flex-col"
      data-testid="center-pane"
    >
      <div
        className={cn("tab-bar flex shrink-0 items-center border-b", focused && "shadow-[inset_0_2px_0_0_var(--primary)]")}
        onDragOver={(event) => {
          const item = draggedItem(event.dataTransfer)
          if (item === null || !opensTab(item)) return
          event.preventDefault()
          event.dataTransfer.dropEffect = "files" in item ? "copy" : "move"
          setInsertAt(dropIndex(event.clientX))
        }}
        onDragLeave={(event) => {
          if (!event.currentTarget.contains(event.relatedTarget as Node | null)) setInsertAt(null)
        }}
        onDrop={(event) => {
          const item = draggedItem(event.dataTransfer)
          if (item === null || group === null || !opensTab(item)) return
          event.preventDefault()
          const index = dropIndex(event.clientX)
          if ("tab" in item) moveTab(item.tab, group, index)
          else if ("files" in item) dropFiles(item.files.worktree, openable(item.files), { group, index })
          else openSession(item.session, { group, index })
          endDrag()
        }}
      >
        {edges && <edges.Start />}
        <div role="tablist" aria-label="Open tabs" onKeyDown={moveTabFocus} className="flex min-w-1/3 flex-1" data-testid="main-tabs">
          {flat ? (
            <>
              {shown !== HOME_TAB && homeGroup !== undefined && <TabButton id={HOME_TAB} group={homeGroup} shown={false} />}
              {shown !== undefined && <TabButton id={shown} group={ownGroup} shown distinguish={duplicates.has(shown)} layout="fill" />}
            </>
          ) : (
            <>
              {pinnedCount > 0 && (
                <div
                  ref={pinnedList}
                  className={cn("flex max-w-1/2 shrink-0 overflow-x-auto", pinnedCount < tabs.length && "border-r-2")}
                  data-testid="pinned-tabs"
                >
                  {tabs.slice(0, pinnedCount).map(tabButton)}
                </div>
              )}
              <div ref={list} className={cn("flex min-w-0 flex-1 overflow-x-auto", insertAt === tabs.length && "shadow-[inset_-2px_0_0_0_var(--primary)]")}>
                {tabs.slice(pinnedCount).map((id, position) => tabButton(id, pinnedCount + position))}
              </div>
            </>
          )}
        </div>
        {flat && <TabSwitcher tabs={tabs} pinnedCount={pinnedCount} shown={shown} group={ownGroup} duplicates={duplicates} />}
        {shown !== undefined && <div className="no-scrollbar flex min-w-0 overflow-x-auto"><FileTabTools id={shown} /></div>}
        {!flat && <NewTabMenu group={ownGroup} />}
        {!flat && shown !== undefined && (
          <DropdownMenu>
            <DropdownMenuTrigger asChild>
              <Button className="min-h-9 min-w-9 pointer-coarse:min-h-11 pointer-coarse:min-w-11" variant="ghost" size="icon-sm" aria-label="Tab actions">
                <EllipsisIcon />
              </Button>
            </DropdownMenuTrigger>
            <DropdownMenuContent align="end">
              <TabActionItems id={shown} group={ownGroup} kind="dropdown" />
            </DropdownMenuContent>
          </DropdownMenu>
        )}
        {cornered && <PanelToggle />}
        {edges && <edges.End />}
      </div>
      <div className="relative flex min-h-0 min-w-0 flex-1 flex-col">
        <div ref={slot} className="flex min-h-0 min-w-0 flex-1 flex-col" />
        {dragging !== null && group !== null && (
          <div
            className="absolute inset-0 z-20"
            data-testid="pane-drop-target"
            onDragOver={(event) => {
              const item = draggedItem(event.dataTransfer)
              if (item === null) return
              const mention = "files" in item ? mentionTargetAt(event.clientX, event.clientY) : null
              setMentionBox(mention?.box ?? null)
              if (mention === null && !opensTab(item)) return setZone(null)
              event.preventDefault()
              event.dataTransfer.dropEffect = "files" in item ? "copy" : "move"
              setZone(mention !== null ? null : dropZone(event.currentTarget.getBoundingClientRect(), event.clientX, event.clientY))
            }}
            onDragLeave={() => {
              setZone(null)
              setMentionBox(null)
            }}
            onDrop={(event) => {
              const item = draggedItem(event.dataTransfer)
              if (item === null) return
              event.preventDefault()
              const target = dropZone(event.currentTarget.getBoundingClientRect(), event.clientX, event.clientY)
              const placement = target === "center" ? { group } : { split: target, beside: group }
              const mention = "files" in item ? mentionTargetAt(event.clientX, event.clientY) : null
              if ("session" in item) openSession(item.session, placement)
              else if ("files" in item) {
                if (mention !== null) mentionFiles(store.getState(), mention.sessionId, item.files)
                else dropFiles(item.files.worktree, openable(item.files), placement)
              }
              else if (target !== "center") splitTab(item.tab, group, target)
              else if (!tabs.includes(item.tab)) moveTab(item.tab, group, tabs.length)
              endDrag()
            }}
          >
            {mentionBox !== null && <DropOverlay box={mentionBox} title={MENTION_DROP} />}
            {zone !== null && <div className={cn("pointer-events-none absolute rounded-sm border-2 border-primary/60 bg-primary/15", ZONE_CLASS[zone])} />}
          </div>
        )}
      </div>
    </section>
  )
}
