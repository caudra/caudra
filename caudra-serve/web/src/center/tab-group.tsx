import { useContext, useEffect, useLayoutEffect, useRef, useState, type KeyboardEvent, type ReactNode } from "react"
import { cn } from "cn"
import {
  EllipsisIcon,
  GitCommitHorizontalIcon,
  GitGraphIcon,
  GlobeIcon,
  LoaderCircleIcon,
  MessageSquareIcon,
  PinIcon,
  PlusIcon,
  SquareTerminalIcon,
  XIcon,
} from "lucide-react"
import { useShallow } from "zustand/react/shallow"

import { sessionBrowserProject, useSessionBrowserProject } from "@/browser/discovery"
import { Favicon } from "@/browser/favicon"
import { attachmentsWaiting } from "@/browser/target"
import { useCloseTabs } from "@/center/close-tabs"
import { useCenter } from "@/center/context"
import { draggedTab, dropZone, endTabDrag, insertionIndex, startTabDrag, useDraggedTab, type DropZone } from "@/center/dnd"
import {
  activeTab,
  browserProjectKey,
  flatTabs,
  groupOf,
  groupOrder,
  isWorktreeTab,
  MAX_GROUPS,
  worktreeKey,
  isPinned,
  type CenterTab,
  type Edge,
  type GroupId,
  type TabId,
} from "@/center/model"
import { FileTypeIcon } from "@/components/file-icon"
import { Button } from "@/components/ui/button"
import {
  ContextMenu,
  ContextMenuContent,
  ContextMenuItem,
  ContextMenuRadioGroup,
  ContextMenuRadioItem,
  ContextMenuSeparator,
  ContextMenuSub,
  ContextMenuSubContent,
  ContextMenuSubTrigger,
  ContextMenuTrigger,
} from "@/components/ui/context-menu"
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuRadioGroup,
  DropdownMenuRadioItem,
  DropdownMenuSeparator,
  DropdownMenuSub,
  DropdownMenuSubContent,
  DropdownMenuSubTrigger,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu"
import { nodeOf, SELF_NODE, type NodeId } from "@/lib/node"
import { baseName } from "@/lib/paths"
import { randomId } from "@/lib/random-id"
import { newTerminalDirectory, newTerminalNode } from "@/lib/session-directory"
import { usePanel } from "@/router"
import { NO_STATUS, newTerminalRefusal, nodeLabel, StoreContext, terminalKey, useApp } from "@/store"
import { MODE_SETTINGS, type ModeSetting } from "@/terminal/adapt"
import type { TerminalInfo } from "@/terminal/api"
import type { Progress } from "@/terminal/osc"
import { PREDICT_SETTINGS, type PredictSetting } from "@/terminal/predict"
import { useHostedWorkbench } from "@/workbench/editors"
import { dirty, SHORT_HASH } from "@/workbench/model"
import { useCommitDetail } from "@/workbench/source-control/commit-detail"
import { keyOf, useWorktree } from "@/workbench/use-worktree"

export const EXITED = "Exited"
export const NEEDS_ATTENTION = "Rang the bell"
export const NOTIFY_ME = "Notify me when terminals ring"
export const NEW_TERMINAL_HERE = "New terminal here"
export const LOCAL_ECHO = "Local echo"
export const PREDICT_LABELS: Record<PredictSetting, string> = {
  adaptive: "On slow connections",
  always: "Always",
  never: "Never",
}
export const SCREEN_UPDATES = "Screen updates"
export const MODE_LABELS: Record<ModeSetting, string> = {
  adaptive: "On slow connections",
  raw: "Every byte",
  sync: "Latest screen",
}
export const SYNC_MARK = "sync"
export const SYNC_NOTE = "Shows the latest screen rather than every byte"
const PROGRESS_FAILED = 2
const PROGRESS_PAUSED = 4
export const NO_DIRECTORY = "Pick a project or open a session first, so the terminal knows where to start."
export const NO_BROWSER_PROJECT = "Pick a project or open a session first, so the browser knows which project it serves."
export const ADDS_PROJECT = "Adds this directory as a project first."
export const KEEP_OPEN = "Keep open"
export const UNSAVED = "Unsaved changes"
const SPLITS: { edge: Edge; label: string }[] = [
  { edge: "right", label: "Split right" },
  { edge: "bottom", label: "Split down" },
  { edge: "left", label: "Split left" },
  { edge: "top", label: "Split up" },
]
const ZONE_CLASS: Record<DropZone, string> = {
  left: "inset-y-0 left-0 w-1/2",
  right: "inset-y-0 right-0 w-1/2",
  top: "inset-x-0 top-0 h-1/2",
  bottom: "inset-x-0 bottom-0 h-1/2",
  center: "inset-0",
}
const COARSE_POINTER = "(pointer: coarse)"
const MIDDLE_BUTTON = 1
const TAB_ACTION =
  "flex min-h-9 min-w-7 items-center justify-center pointer-coarse:min-h-11 pointer-coarse:min-w-11 hover:bg-accent focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-ring [&_svg]:size-3.5"
const AT_END = Infinity
const FOCUS_STEP: Record<string, (index: number, count: number) => number> = {
  ArrowLeft: (index, count) => (index - 1 + count) % count,
  ArrowRight: (index, count) => (index + 1) % count,
  Home: () => 0,
  End: (_, count) => count - 1,
}

export function terminalLabel({ cwd, command }: Pick<TerminalInfo, "cwd" | "command">): string {
  return command ?? baseName(cwd)
}

/** A program's progress report, as its tab shows it. */
function ProgressNote({ progress }: { progress: Progress }) {
  const label = progress.percent === null ? "Working" : `${progress.percent}%`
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
  const step = FOCUS_STEP[event.key]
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
}

/** What a tab shows of itself: an icon, a name, and a note on its state. */
/** What a diff tab compares: the index, the working tree, a commit, or a range of commits. */
function diffLabel({ target, revision = "", base = "" }: Extract<CenterTab, { kind: "diff" }>): string {
  switch (target) {
    case "staged": return "staged"
    case "commit": return revision.slice(0, SHORT_HASH)
    case "range": return `${base.slice(0, SHORT_HASH)}..${revision.slice(0, SHORT_HASH)}`
    default: return "diff"
  }
}

function useTabFace(tab: CenterTab): TabFace {
  const terminal = useApp((state) =>
    tab.kind === "terminal" ? state.terminals.find((listed) => listed.id === tab.id && nodeOf(listed) === tab.node) : undefined
  )
  const machine = useApp((state) => (tab.kind === "terminal" && tab.node !== SELF_NODE ? nodeLabel(state, tab.node) : null))
  const status = useApp((state) => (tab.kind === "terminal" ? state.terminalStatus[terminalKey(tab.id, tab.node)] : undefined)) ?? NO_STATUS
  const page = useApp((state) =>
    tab.kind === "browser" ? state.browserPages[browserProjectKey(tab.node, tab.project)]?.find((listed) => listed.id === tab.page) : undefined
  )
  const hosted = useHostedWorkbench(isWorktreeTab(tab) ? worktreeKey(tab) : null)
  const current = useWorktree()
  const commit = useCommitDetail(tab.kind === "commit" ? (hosted?.client ?? null) : null, tab.kind === "commit" ? tab.id : null)
  switch (tab.kind) {
    case "chat":
      return { icon: <MessageSquareIcon aria-hidden />, label: "Chat" }
    case "terminal":
      return {
        icon: <SquareTerminalIcon aria-hidden />,
        label: status.title || (terminal ? terminalLabel(terminal) : "Terminal"),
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
        data: { "data-testid": "terminal-tab", "data-exited": terminal?.exited ?? false, "data-node": tab.node },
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
        label: page?.title || "New tab",
        extra: page?.owner === "agent" && <span className="rounded border px-1 text-[0.65rem] text-muted-foreground">Agent</span>,
        data: { "data-testid": "browser-tab", "data-owner": page?.owner },
      }
    case "browser-new":
      return { icon: <GlobeIcon aria-hidden />, label: "New tab", data: { "data-testid": "browser-tab" } }
    case "file":
    case "diff": {
      const documents = hosted?.workbench.documents
      const document = tab.kind === "file" && documents && Object.hasOwn(documents, tab.path) ? documents[tab.path] : undefined
      const edited = document !== undefined && dirty(document)
      const elsewhere = hosted && current && keyOf(current) !== worktreeKey(tab) ? baseName(hosted.worktree.root) : null
      const name = tab.kind === "diff" && tab.from ? `${baseName(tab.from)} → ${baseName(tab.path)}` : baseName(tab.path)
      return {
        icon: <FileTypeIcon path={tab.path} className="size-3.5 shrink-0" />,
        label: tab.kind === "file" ? name : tab.target === "revision" ? `${name} @ ${tab.revision?.slice(0, SHORT_HASH)}` : `${name} (${diffLabel(tab)})`,
        title: tab.kind === "diff" && tab.from ? `${tab.from} → ${tab.path}` : tab.path,
        extra: (
          <>
            {elsewhere !== null && <span className="max-w-24 truncate text-xs text-muted-foreground" data-testid="tab-worktree">{elsewhere}</span>}
            {edited && <span role="img" aria-label={UNSAVED} className="size-2 shrink-0 rounded-full bg-foreground" />}
          </>
        ),
        data: { "data-testid": `${tab.kind}-tab`, "data-path": tab.path },
        busy: document?.saving,
      }
    }
    case "graph": {
      const name = hosted ? baseName(hosted.worktree.root) : "Graph"
      return { icon: <GitGraphIcon aria-hidden />, label: name, title: `Graph of ${name}`, data: { "data-testid": "graph-tab" } }
    }
    case "commit": {
      const short = tab.id.slice(0, SHORT_HASH)
      const summary = commit?.kind === "ready" ? commit.value.summary : null
      return {
        icon: <GitCommitHorizontalIcon aria-hidden />,
        label: summary === null ? short : `${short} ${summary}`,
        title: summary === null ? `Commit ${tab.id}` : `${summary}\n${tab.id}`,
        data: { "data-testid": "commit-tab" },
      }
    }
  }
}

type MenuKind = "context" | "dropdown"

/** Split, move and close, for the tab menu and the pane's actions menu:
 * the keyboard's way to do what dragging does. */
function TabActionItems({ id, group, kind }: { id: TabId; group: GroupId; kind: MenuKind }) {
  const { flat } = useCenter()
  const Item = kind === "context" ? ContextMenuItem : DropdownMenuItem
  const Separator = kind === "context" ? ContextMenuSeparator : DropdownMenuSeparator
  const tab = useApp((state) => state.center.tabs[id])
  const lone = useApp((state) => state.center.groups[group]?.tabs.length === 1)
  const others = useApp(useShallow((state) => groupOrder(state.center.root)))
  const split = useApp((state) => state.splitCenterTab)
  const move = useApp((state) => state.moveCenterTab)
  const preview = usePreview(id)
  const keep = useApp((state) => state.keepCenterTab)
  const close = useCloseTabs()
  if (tab === undefined) return null
  const full = others.length >= MAX_GROUPS
  return (
    <>
      {preview && <Item onSelect={() => keep(id)}>{KEEP_OPEN}</Item>}
      {!flat &&
        SPLITS.map(({ edge, label }) => (
          <Item key={edge} disabled={lone || full} onSelect={() => split(id, group, edge)}>
            {label}
          </Item>
        ))}
      {!flat &&
        others.map(
          (other, index) =>
            other !== group && (
              <Item key={other} onSelect={() => move(id, other, AT_END)}>
                Move to pane {index + 1}
              </Item>
            )
        )}
      {tab.kind === "terminal" && <TerminalItems id={tab.id} node={tab.node} kind={kind} />}
      {tab.kind !== "chat" && (
        <>
          {!flat && <Separator />}
          <Item onSelect={() => close([id])}>Close tab</Item>
        </>
      )}
    </>
  )
}

/** Whether the browser may still be asked to show notifications. */
function mayAskToNotify(): boolean {
  return typeof Notification !== "undefined" && Notification.permission === "default"
}

/** A terminal tab's own items: a new terminal where its shell is, the
 * one-time request to notify when a hidden terminal rings or notifies,
 * when every terminal shows typing before the shell echoes it, and when it
 * shows the latest screen rather than every byte. */
function TerminalItems({ id, node, kind }: { id: number; node: NodeId; kind: MenuKind }) {
  const context = kind === "context"
  const Item = context ? ContextMenuItem : DropdownMenuItem
  const Sub = context ? ContextMenuSub : DropdownMenuSub
  const SubTrigger = context ? ContextMenuSubTrigger : DropdownMenuSubTrigger
  const SubContent = context ? ContextMenuSubContent : DropdownMenuSubContent
  const RadioGroup = context ? ContextMenuRadioGroup : DropdownMenuRadioGroup
  const RadioItem = context ? ContextMenuRadioItem : DropdownMenuRadioItem
  const predict = useApp((state) => state.terminalPredict)
  const setPredict = useApp((state) => state.setTerminalPredict)
  const mode = useApp((state) => state.terminalMode)
  const setMode = useApp((state) => state.setTerminalMode)
  const cwd = useApp((state) => state.terminalStatus[terminalKey(id, node)]?.cwd ?? state.terminals.find((listed) => listed.id === id && nodeOf(listed) === node)?.cwd)
  const refusal = useApp((state) => newTerminalRefusal(state, node))
  const openTerminal = useApp((state) => state.openTerminal)
  const [askToNotify, setAskToNotify] = useState(mayAskToNotify)
  return (
    <>
      <Item disabled={cwd === undefined || refusal !== null} onSelect={() => cwd !== undefined && void openTerminal(cwd, undefined, node)}>
        {NEW_TERMINAL_HERE}
      </Item>
      {askToNotify && (
        <Item onSelect={() => void Notification.requestPermission().finally(() => setAskToNotify(mayAskToNotify()))}>{NOTIFY_ME}</Item>
      )}
      <Sub>
        <SubTrigger>{LOCAL_ECHO}</SubTrigger>
        <SubContent>
          <RadioGroup value={predict} onValueChange={(value) => setPredict(PREDICT_SETTINGS.find((setting) => setting === value) ?? predict)}>
            {PREDICT_SETTINGS.map((setting) => (
              <RadioItem key={setting} value={setting}>
                {PREDICT_LABELS[setting]}
              </RadioItem>
            ))}
          </RadioGroup>
        </SubContent>
      </Sub>
      <Sub>
        <SubTrigger>{SCREEN_UPDATES}</SubTrigger>
        <SubContent>
          <RadioGroup value={mode} onValueChange={(value) => setMode(MODE_SETTINGS.find((setting) => setting === value) ?? mode)}>
            {MODE_SETTINGS.map((setting) => (
              <RadioItem key={setting} value={setting}>
                {MODE_LABELS[setting]}
              </RadioItem>
            ))}
          </RadioGroup>
        </SubContent>
      </Sub>
    </>
  )
}

function NewTabMenu({ group }: { group: GroupId }) {
  const directory = useApp(newTerminalDirectory)
  const terminalNode = useApp(newTerminalNode)
  const refusal = useApp((state) => newTerminalRefusal(state, terminalNode))
  const openTerminal = useApp((state) => state.openTerminal)
  const openTab = useApp((state) => state.openCenterTab)
  const addProject = useApp((state) => state.addProject)
  const online = useApp((state) => state.connection === "online")
  const store = useContext(StoreContext)!
  const { sessionId } = usePanel()
  const { node, cwd, project } = useSessionBrowserProject()
  const terminalReason = refusal ?? (directory === null ? NO_DIRECTORY : null)
  const opening = useRef(false)
  const openBrowser = async () => {
    let target = project
    if (target === null && cwd !== null && (await addProject(cwd, node))) {
      target = sessionBrowserProject(store.getState(), sessionId).project
    }
    if (target !== null) openTab({ kind: "browser-new", node, project: target, nonce: randomId() }, { group, focus: true })
  }
  return (
    <DropdownMenu>
      <DropdownMenuTrigger asChild>
        <Button className="min-h-9 min-w-9 pointer-coarse:min-h-11 pointer-coarse:min-w-11" variant="ghost" size="icon-sm" aria-label="New tab" disabled={!online}>
          <PlusIcon />
        </Button>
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
        <DropdownMenuItem
          disabled={terminalReason !== null}
          onSelect={() => {
            opening.current = true
            if (directory !== null) void openTerminal(directory, undefined, terminalNode)
          }}
          data-testid="new-terminal"
        >
          <SquareTerminalIcon />
          New terminal
        </DropdownMenuItem>
        {terminalReason && <p className="px-2 pb-1 text-xs text-muted-foreground">{terminalReason}</p>}
        <DropdownMenuItem
          disabled={project === null && cwd === null}
          onSelect={() => {
            opening.current = true
            void openBrowser()
          }}
          data-testid="new-browser-tab"
        >
          <GlobeIcon />
          New browser tab
        </DropdownMenuItem>
        {project === null && (
          <p className="px-2 pb-1 text-xs text-muted-foreground">{cwd === null ? NO_BROWSER_PROJECT : ADDS_PROJECT}</p>
        )}
      </DropdownMenuContent>
    </DropdownMenu>
  )
}

/** Whether `id` is its pane's preview, which the next file opened there replaces. */
function usePreview(id: TabId): boolean {
  return useApp((state) => {
    const group = groupOf(state.center, id)
    return group !== undefined && state.center.groups[group]!.preview === id
  })
}

/** How many attachments wait in the open chat's draft while `hidden`. */
function useWaiting(hidden: boolean): number {
  const { sessionId } = usePanel()
  return useApp((state) => (hidden && sessionId !== null ? (state.drafts[sessionId]?.attachments.length ?? 0) : 0))
}

function TabButton({ id, group, shown, insertBefore }: { id: TabId; group: GroupId; shown: boolean; insertBefore: boolean }) {
  const { flat } = useCenter()
  const tab = useApp((state) => state.center.tabs[id])!
  const face = useTabFace(tab)
  const waiting = useWaiting(tab.kind === "chat" && !shown)
  const focus = useApp((state) => state.focusCenterTab)
  const preview = usePreview(id)
  const keep = useApp((state) => state.keepCenterTab)
  const pinned = useApp((state) => isPinned(state.center, id))
  const unpin = useApp((state) => state.unpinCenterTab)
  const close = useCloseTabs()
  const [coarse] = useState(() => matchMedia(COARSE_POINTER).matches)
  return (
    <ContextMenu>
      <ContextMenuTrigger asChild>
        <div
          data-tab-id={id}
          className={cn(
            "flex max-w-60 shrink-0 items-center border-b-2 border-r",
            shown ? "border-b-primary bg-accent text-foreground" : "border-b-transparent text-muted-foreground",
            insertBefore && "shadow-[inset_2px_0_0_0_var(--primary)]"
          )}
        >
          <button
            type="button"
            role="tab"
            aria-selected={shown}
            tabIndex={shown ? 0 : -1}
            draggable={!flat && !coarse}
            onDragStart={(event) => startTabDrag(event.dataTransfer, id)}
            onDragEnd={endTabDrag}
            onClick={() => focus(id)}
            onDoubleClick={() => keep(id)}
            onMouseDown={(event) => {
              if (event.button === MIDDLE_BUTTON) event.preventDefault()
            }}
            onAuxClick={(event) => {
              if (event.button !== MIDDLE_BUTTON || pinned) return
              event.preventDefault()
              close([id])
            }}
            className="flex min-h-9 min-w-0 items-center gap-1.5 px-2 text-xs pointer-coarse:min-h-11 hover:bg-accent focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-ring [&_svg]:size-3.5 [&_svg]:shrink-0"
            aria-label={waiting ? `${face.label}, ${attachmentsWaiting(waiting)}` : undefined}
            title={face.title}
            data-preview={preview || undefined}
            data-pinned={pinned || undefined}
            {...face.data}
          >
            {face.icon}
            <span className={cn("truncate", preview && "italic")}>{face.label}</span>
            {face.extra}
            {waiting > 0 && (
              <span className="rounded-full bg-primary px-1.5 text-[0.65rem] text-primary-foreground tabular-nums" data-testid="chat-waiting">
                {waiting}
              </span>
            )}
          </button>
          {pinned ? (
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
            tab.kind !== "chat" && (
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
            )
          )}
        </div>
      </ContextMenuTrigger>
      <ContextMenuContent>
        <TabActionItems id={id} group={group} kind="context" />
      </ContextMenuContent>
    </ContextMenu>
  )
}

/** A pane: its tab bar, and the slot its tabs' contents move into. Without
 * a `group`, every tab of every pane in one, for a narrow screen. */
export function TabGroupView({ group }: { group: GroupId | null }) {
  const { host } = useCenter()
  const tabs = useApp(useShallow((state) => (group === null ? flatTabs(state.center) : (state.center.groups[group]?.tabs ?? []))))
  const pinnedCount = useApp((state) => (group === null ? 0 : (state.center.groups[group]?.pinned ?? 0)))
  const shown = useApp((state) => (group === null ? activeTab(state.center) : state.center.groups[group]?.active))
  const ownGroup = useApp((state) => group ?? state.center.activeGroup)
  const panes = useApp(useShallow((state) => groupOrder(state.center.root)))
  const focused = useApp((state) => group !== null && state.center.activeGroup === group && Object.keys(state.center.groups).length > 1)
  const focusGroup = useApp((state) => state.focusCenterGroup)
  const moveTab = useApp((state) => state.moveCenterTab)
  const splitTab = useApp((state) => state.splitCenterTab)
  const dragging = useDraggedTab()
  const section = useRef<HTMLElement>(null)
  const slot = useRef<HTMLDivElement>(null)
  const pinnedList = useRef<HTMLDivElement>(null)
  const list = useRef<HTMLDivElement>(null)
  const [insertAt, setInsertAt] = useState<number | null>(null)
  const [zone, setZone] = useState<DropZone | null>(null)

  useLayoutEffect(() => {
    const element = slot.current
    if (element === null) return
    for (const id of tabs) {
      const content = host(id)
      if (content.parentElement !== element) element.appendChild(content)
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
    }
  }, [dragging])

  const boxes = (container: HTMLElement | null) => [...(container?.querySelectorAll<HTMLElement>("[data-tab-id]") ?? [])].map((element) => element.getBoundingClientRect())
  const dropIndex = (x: number) => {
    const pinnedBox = pinnedList.current?.getBoundingClientRect()
    return pinnedBox !== undefined && x < pinnedBox.right ? insertionIndex(boxes(pinnedList.current), x) : pinnedCount + insertionIndex(boxes(list.current), x)
  }
  const tabButton = (id: TabId, position: number) => (
    <TabButton key={id} id={id} group={ownGroup} shown={id === shown} insertBefore={insertAt === position} />
  )
  const index = panes.indexOf(ownGroup)
  return (
    <section
      ref={section}
      aria-label={group !== null && panes.length > 1 ? `Pane ${index + 1}` : "Tabs"}
      className="flex h-full min-h-0 min-w-0 flex-1 flex-col"
      data-testid="center-pane"
    >
      <div
        className={cn("flex shrink-0 items-center border-b", focused && "shadow-[inset_0_2px_0_0_var(--primary)]")}
        onDragOver={(event) => {
          if (draggedTab(event.dataTransfer) === null) return
          event.preventDefault()
          event.dataTransfer.dropEffect = "move"
          setInsertAt(dropIndex(event.clientX))
        }}
        onDragLeave={(event) => {
          if (!event.currentTarget.contains(event.relatedTarget as Node | null)) setInsertAt(null)
        }}
        onDrop={(event) => {
          const id = draggedTab(event.dataTransfer)
          if (id === null || group === null) return
          event.preventDefault()
          moveTab(id, group, dropIndex(event.clientX))
          endTabDrag()
        }}
      >
        <div role="tablist" aria-label="Open tabs" onKeyDown={moveTabFocus} className="flex min-w-0 flex-1" data-testid="main-tabs">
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
        </div>
        <NewTabMenu group={ownGroup} />
        {shown !== undefined && (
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
      </div>
      <div className="relative flex min-h-0 min-w-0 flex-1 flex-col">
        <div ref={slot} className="flex min-h-0 min-w-0 flex-1 flex-col" />
        {dragging !== null && group !== null && (
          <div
            className="absolute inset-0 z-20"
            data-testid="pane-drop-target"
            onDragOver={(event) => {
              if (draggedTab(event.dataTransfer) === null) return
              event.preventDefault()
              event.dataTransfer.dropEffect = "move"
              setZone(dropZone(event.currentTarget.getBoundingClientRect(), event.clientX, event.clientY))
            }}
            onDragLeave={() => setZone(null)}
            onDrop={(event) => {
              const id = draggedTab(event.dataTransfer)
              if (id === null) return
              event.preventDefault()
              const target = dropZone(event.currentTarget.getBoundingClientRect(), event.clientX, event.clientY)
              if (target !== "center") splitTab(id, group, target)
              else if (!tabs.includes(id)) moveTab(id, group, tabs.length)
              endTabDrag()
            }}
          >
            {zone !== null && <div className={cn("pointer-events-none absolute rounded-sm border-2 border-primary/60 bg-primary/15", ZONE_CLASS[zone])} />}
          </div>
        )}
      </div>
    </section>
  )
}
