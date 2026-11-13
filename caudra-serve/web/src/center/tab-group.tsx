import { useContext, useEffect, useLayoutEffect, useRef, useState, type KeyboardEvent, type ReactNode } from "react"
import { cn } from "cn"
import {
  EllipsisIcon,
  GitCommitHorizontalIcon,
  GitGraphIcon,
  GitPullRequestIcon,
  GlobeIcon,
  LoaderCircleIcon,
  MessageSquareIcon,
  MessageSquarePlusIcon,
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
import { PanelToggle } from "@/center/panel-toggle"
import { NEW_CHAT, newChatTab, TabActionItems, usePreview } from "@/center/tab-menu"
import { draggedItem, dropZone, endDrag, insertionIndex, startTabDrag, useDragged, type DropZone } from "@/center/dnd"
import {
  activeTab,
  browserProjectKey,
  flatTabs,
  groupOrder,
  isWorktreeTab,
  worktreeKey,
  isPinned,
  topRightGroup,
  tabId,
  type CenterTab,
  type GroupId,
  type TabId,
} from "@/center/model"
import { FileTypeIcon } from "@/components/file-icon"
import { collectRepositories, scopedRepositories, searchNoun } from "@/integrations/change-requests/search-model"
import { requestNames } from "@/integrations/change-requests/naming"
import { descriptorForHost } from "@/integrations/connection"
import { Button } from "@/components/ui/button"
import {
  ContextMenu,
  ContextMenuContent,
  ContextMenuTrigger,
} from "@/components/ui/context-menu"
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuPortal,
  DropdownMenuSub,
  DropdownMenuSubContent,
  DropdownMenuSubTrigger,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu"
import type { TitlePart } from "@/lib/document-title"
import { nodeOf, SELF_NODE, type NodeId } from "@/lib/node"
import { baseName } from "@/lib/paths"
import { randomId } from "@/lib/random-id"
import { newTerminalDirectory, newTerminalNode } from "@/lib/session-directory"
import { COARSE_POINTER } from "@/lib/soft-keyboard"
import { usePanel } from "@/router"
import { checkouts, NO_PROJECTS } from "@/projects/api"
import { sessionTitle } from "@/chat/chat-pane"
import { ATTENTION_LABELS, sessionAttention } from "@/sessions/organization"
import { everyProject, NO_STATUS, newTerminalRefusal, nodeLabel, projectsOf, StoreContext, terminalKey, useApp } from "@/store"
import { terminalLabel } from "@/terminal/api"
import type { Progress } from "@/terminal/osc"
import { useHostedWorkbench } from "@/workbench/editors"
import { FileTabTools } from "@/workbench/file-tab-tools"
import { dirty, SHORT_HASH } from "@/workbench/model"
import { useCommitDetail } from "@/workbench/source-control/commit-detail"
import { keyOf, useWorktree } from "@/workbench/use-worktree"

export const EXITED = "Exited"
export const NEEDS_ATTENTION = "Rang the bell"
export const SYNC_MARK = "sync"
export const SYNC_NOTE = "Shows the latest screen rather than every byte"
const PROGRESS_FAILED = 2
const PROGRESS_PAUSED = 4
export const NEW_TERMINAL_IN = "New terminal in…"
export const NEW_BROWSER_TAB_IN = "New browser tab in…"
export const ADDS_PROJECT = "Adds this directory as a project first."
export const UNSAVED = "Unsaved changes"
const ALL_PROJECTS = "All projects"
const NEW_BROWSER_TAB = "New tab"
const GRAPH = "Graph"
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
const FOCUS_STEP: Record<string, (index: number, count: number) => number> = {
  ArrowLeft: (index, count) => (index - 1 + count) % count,
  ArrowRight: (index, count) => (index + 1) % count,
  Home: () => 0,
  End: (_, count) => count - 1,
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
  /** What the page's title names the tab by, when not its label. */
  heading?: string
  /** Where the tab's content lives, narrowest first, as the page's title names it. */
  place?: TitlePart[]
  unsaved?: boolean
}

/** What a diff tab compares: the index, the working tree, a commit, or a range of commits. */
function diffLabel({ target, revision = "", base = "" }: Extract<CenterTab, { kind: "diff" }>): string {
  switch (target) {
    case "staged": return "staged"
    case "commit": return revision.slice(0, SHORT_HASH)
    case "range": return `${base.slice(0, SHORT_HASH)}..${revision.slice(0, SHORT_HASH)}`
    default: return "diff"
  }
}

/** What a tab shows of itself: an icon, a name, and a note on its state. */
export function useTabFace(tab: CenterTab): TabFace {
  const requestSigil = useApp(state => tab.kind === "change-request" ? requestNames(descriptorForHost(state.integrations, tab.host)?.capabilities).sigil : "")
  const requestNoun = useApp(state => {
    if (tab.kind !== "pull-requests" || !state.integrations) return "Change requests"
    const repos = collectRepositories([...(state.projectTree ?? []), ...Object.values(state.nodeProjects).flat()], state.integrations)
    const noun = searchNoun(scopedRepositories(repos, tab))
    return `${noun.charAt(0).toUpperCase()}${noun.slice(1)}s`
  })
  const requestTitle = useApp(state => tab.kind === "change-request" ? state.changeRequestTitles[tabId(tab)] : undefined)
  const terminal = useApp((state) =>
    tab.kind === "terminal" ? state.terminals.find((listed) => listed.id === tab.id && nodeOf(listed) === tab.node) : undefined
  )
  const machine = useApp((state) => ((tab.kind === "terminal" || tab.kind === "chat") && tab.node !== SELF_NODE ? nodeLabel(state, tab.node) : null))
  const chatTitle = useApp((state) =>
    tab.kind === "chat" ? (state.sessions[tab.session]?.title ?? state.listed?.find((row) => row.id === tab.session)?.title ?? null) : null
  )
  const chatCwd = useApp((state) =>
    tab.kind === "chat" ? (state.sessions[tab.session]?.cwd ?? state.listed?.find((row) => row.id === tab.session)?.cwd ?? null) : null
  )
  const projectRoot = useApp((state) =>
    tab.kind === "browser" || tab.kind === "browser-new" ? (projectsOf(state, tab.node)?.find((project) => project.id === tab.project)?.root ?? null) : null
  )
  const pill = useApp((state) => (tab.kind === "chat" ? sessionAttention(state, tab.session) : null))
  const status = useApp((state) => (tab.kind === "terminal" ? state.terminalStatus[terminalKey(tab.id, tab.node)] : undefined)) ?? NO_STATUS
  const page = useApp((state) =>
    tab.kind === "browser" ? state.browserPages[browserProjectKey(tab.node, tab.project)]?.find((listed) => listed.id === tab.page) : undefined
  )
  const hosted = useHostedWorkbench(isWorktreeTab(tab) ? worktreeKey(tab) : null)
  const current = useWorktree()
  const commit = useCommitDetail(tab.kind === "commit" ? (hosted?.client ?? null) : null, tab.kind === "commit" ? tab.id : null)
  const worktreeName = hosted ? baseName(hosted.worktree.root) : null
  switch (tab.kind) {
    case "chat":
      return {
        icon: pill === "working" ? <LoaderCircleIcon aria-hidden className="animate-spin motion-reduce:animate-none" /> : <MessageSquareIcon aria-hidden />,
        label: sessionTitle({ title: chatTitle }),
        title: chatTitle ?? undefined,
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
    case "change-request":
      return { icon: <GitPullRequestIcon aria-hidden />, label: `${requestSigil}${tab.number}${requestTitle ? ` ${requestTitle}` : ""}`, title: `${tab.host}/${tab.repo}`, place: [tab.repo] }
    case "pull-requests":
      return { icon: <GitPullRequestIcon aria-hidden />, label: requestNoun, title: tab.repo ? `${tab.host}/${tab.repo}` : tab.host ?? ALL_PROJECTS, place: [tab.repo ?? tab.host ?? ALL_PROJECTS] }
    case "terminal":
      return {
        icon: <SquareTerminalIcon aria-hidden />,
        label: status.title || (terminal ? terminalLabel(terminal) : "Terminal"),
        place: [terminal && baseName(terminal.cwd), machine],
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
        label: page?.title || NEW_BROWSER_TAB,
        extra: page?.owner === "agent" && <span className="rounded border px-1 text-[0.65rem] text-muted-foreground">Agent</span>,
        data: { "data-testid": "browser-tab", "data-owner": page?.owner },
        place: [projectRoot && baseName(projectRoot)],
      }
    case "browser-new":
      return { icon: <GlobeIcon aria-hidden />, label: NEW_BROWSER_TAB, data: { "data-testid": "browser-tab" }, place: [projectRoot && baseName(projectRoot)] }
    case "file":
    case "diff":
    case "merge": {
      const documents = hosted?.workbench.documents
      const document = tab.kind !== "diff" && documents && Object.hasOwn(documents, tab.path) ? documents[tab.path] : undefined
      const edited = document !== undefined && dirty(document)
      const elsewhere = hosted && current && keyOf(current) !== worktreeKey(tab) ? baseName(hosted.worktree.root) : null
      const name = tab.kind === "diff" && tab.from ? `${baseName(tab.from)} → ${baseName(tab.path)}` : baseName(tab.path)
      return {
        icon: <FileTypeIcon path={tab.path} className="size-3.5 shrink-0" />,
        label: tab.kind === "file" ? name : tab.kind === "merge" ? `${name} (merge)` : tab.target === "revision" ? `${name} @ ${tab.revision?.slice(0, SHORT_HASH)}` : `${name} (${diffLabel(tab)})`,
        title: tab.kind === "diff" && tab.from ? `${tab.from} → ${tab.path}` : tab.path,
        extra: (
          <>
            {elsewhere !== null && <span className="max-w-24 truncate text-xs text-muted-foreground" data-testid="tab-worktree">{elsewhere}</span>}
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
  }
}

interface OpenPlace {
  key: string
  label: string
  node: NodeId
  open: () => void
}

/** The names of the linked machines among `nodes`, and what refuses a terminal on each. */
function useMachineNotes(nodes: NodeId[]) {
  const names = useApp(useShallow((state) => Object.fromEntries(nodes.map((node) => [node, node === SELF_NODE ? null : nodeLabel(state, node)]))))
  const refusals = useApp(useShallow((state) => Object.fromEntries(nodes.map((node) => [node, newTerminalRefusal(state, node)]))))
  return { names, refusals }
}

/** A submenu that opens a tab in one of `places`, each named with its machine,
 * and greyed out with the reason its machine refuses. */
function OpenInMenu({ label, icon, testId, places, refuses }: { label: string; icon: ReactNode; testId: string; places: OpenPlace[]; refuses: boolean }) {
  const { names, refusals } = useMachineNotes([...new Set(places.map((place) => place.node))])
  return (
    <DropdownMenuSub>
      <DropdownMenuSubTrigger data-testid={testId}>
        {icon}
        {label}
      </DropdownMenuSubTrigger>
      <DropdownMenuPortal>
        <DropdownMenuSubContent className="max-h-(--radix-dropdown-menu-content-available-height) max-w-80 overflow-y-auto">
          {places.length === 0 ? (
            <DropdownMenuItem disabled>{NO_PROJECTS}</DropdownMenuItem>
          ) : (
            places.map((place) => {
              const refusal = refuses ? refusals[place.node] : null
              const note = refusal ?? names[place.node]
              return (
                <DropdownMenuItem key={place.key} disabled={refusal != null} onSelect={place.open} data-testid="open-in">
                  <span className="min-w-0 flex-1 truncate">{place.label}</span>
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

/** Every machine's worktrees and projects outside git, to open a terminal in. */
function NewTerminalIn({ opened }: { opened: () => void }) {
  const projects = useApp(useShallow(everyProject))
  const openTerminal = useApp((state) => state.openTerminal)
  const places = checkouts(projects).map(({ label, group }) => ({
    key: `${group.instance ?? ""}${group.sessions}`,
    label,
    node: nodeOf(group),
    open: () => {
      opened()
      void openTerminal(group.root, undefined, nodeOf(group))
    },
  }))
  return <OpenInMenu label={NEW_TERMINAL_IN} icon={<SquareTerminalIcon />} testId="new-terminal" places={places} refuses />
}

/** Every machine's projects, to open a page of a project's browser in. */
function NewBrowserTabIn({ group, opened }: { group: GroupId; opened: () => void }) {
  const projects = useApp(useShallow(everyProject))
  const openTab = useApp((state) => state.openCenterTab)
  const places = projects.map((project) => ({
    key: `${nodeOf(project)}/${project.instance ?? ""}/${project.id}`,
    label: project.name,
    node: nodeOf(project),
    open: () => {
      opened()
      openTab({ kind: "browser-new", node: nodeOf(project), project: project.id, nonce: randomId() }, { group, focus: true })
    },
  }))
  return <OpenInMenu label={NEW_BROWSER_TAB_IN} icon={<GlobeIcon />} testId="new-browser-tab" places={places} refuses={false} />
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
  const opening = useRef(false)
  const opened = () => {
    opening.current = true
  }
  const openChat = () => {
    opened()
    openTab(newChatTab(store.getState()), { group, focus: true })
  }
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
        <DropdownMenuItem onSelect={openChat} data-testid="new-chat">
          <MessageSquarePlusIcon />
          {NEW_CHAT}
        </DropdownMenuItem>
        {directory === null ? (
          <NewTerminalIn opened={opened} />
        ) : (
          <DropdownMenuItem
            disabled={refusal !== null}
            onSelect={() => {
              opened()
              void openTerminal(directory, undefined, terminalNode)
            }}
            data-testid="new-terminal"
          >
            <SquareTerminalIcon />
            New terminal
          </DropdownMenuItem>
        )}
        {refusal && directory !== null && <p className="px-2 pb-1 text-xs text-muted-foreground">{refusal}</p>}
        {project === null && cwd === null ? (
          <NewBrowserTabIn group={group} opened={opened} />
        ) : (
          <DropdownMenuItem
            onSelect={() => {
              opened()
              void openBrowser()
            }}
            data-testid="new-browser-tab"
          >
            <GlobeIcon />
            New browser tab
          </DropdownMenuItem>
        )}
        {project === null && cwd !== null && <p className="px-2 pb-1 text-xs text-muted-foreground">{ADDS_PROJECT}</p>}
      </DropdownMenuContent>
    </DropdownMenu>
  )
}

/** How many attachments wait in the draft of `sessionId`, when given. */
function useWaiting(sessionId: string | null): number {
  return useApp((state) => (sessionId !== null ? (state.drafts[sessionId]?.attachments.length ?? 0) : 0))
}

function TabButton({ id, group, shown, insertBefore }: { id: TabId; group: GroupId; shown: boolean; insertBefore: boolean }) {
  const { flat } = useCenter()
  const tab = useApp((state) => state.center.tabs[id])!
  const face = useTabFace(tab)
  const waiting = useWaiting(tab.kind === "chat" && !shown ? tab.session : null)
  const last = useApp((state) => tab.kind === "chat-new" && Object.keys(state.center.tabs).length === 1)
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
            onDragEnd={endDrag}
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
            className="flex min-h-8.5 min-w-0 items-center gap-1.5 px-2 text-xs pointer-coarse:min-h-11 hover:bg-accent focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-ring [&_svg]:size-3.5 [&_svg]:shrink-0"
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
            !last && (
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
  const pinnedCount = useApp((state) => state.center.groups[group ?? groupOrder(state.center.root)[0]!]?.pinned ?? 0)
  const shown = useApp((state) => (group === null ? activeTab(state.center) : state.center.groups[group]?.active))
  const ownGroup = useApp((state) => group ?? state.center.activeGroup)
  const panes = useApp(useShallow((state) => groupOrder(state.center.root)))
  const focused = useApp((state) => group !== null && state.center.activeGroup === group && Object.keys(state.center.groups).length > 1)
  const cornered = useApp((state) => group !== null && topRightGroup(state.center.root) === group)
  const focusGroup = useApp((state) => state.focusCenterGroup)
  const moveTab = useApp((state) => state.moveCenterTab)
  const splitTab = useApp((state) => state.splitCenterTab)
  const openSession = useApp((state) => state.open)
  const dragging = useDragged()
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
          if (draggedItem(event.dataTransfer) === null) return
          event.preventDefault()
          event.dataTransfer.dropEffect = "move"
          setInsertAt(dropIndex(event.clientX))
        }}
        onDragLeave={(event) => {
          if (!event.currentTarget.contains(event.relatedTarget as Node | null)) setInsertAt(null)
        }}
        onDrop={(event) => {
          const item = draggedItem(event.dataTransfer)
          if (item === null || group === null) return
          event.preventDefault()
          const index = dropIndex(event.clientX)
          if ("tab" in item) moveTab(item.tab, group, index)
          else openSession(item.session, { group, index })
          endDrag()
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
        {shown !== undefined && <FileTabTools id={shown} />}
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
        {cornered && <PanelToggle />}
      </div>
      <div className="relative flex min-h-0 min-w-0 flex-1 flex-col">
        <div ref={slot} className="flex min-h-0 min-w-0 flex-1 flex-col" />
        {dragging !== null && group !== null && (
          <div
            className="absolute inset-0 z-20"
            data-testid="pane-drop-target"
            onDragOver={(event) => {
              if (draggedItem(event.dataTransfer) === null) return
              event.preventDefault()
              event.dataTransfer.dropEffect = "move"
              setZone(dropZone(event.currentTarget.getBoundingClientRect(), event.clientX, event.clientY))
            }}
            onDragLeave={() => setZone(null)}
            onDrop={(event) => {
              const item = draggedItem(event.dataTransfer)
              if (item === null) return
              event.preventDefault()
              const target = dropZone(event.currentTarget.getBoundingClientRect(), event.clientX, event.clientY)
              if ("session" in item) openSession(item.session, target === "center" ? { group } : { split: target, beside: group })
              else if (target !== "center") splitTab(item.tab, group, target)
              else if (!tabs.includes(item.tab)) moveTab(item.tab, group, tabs.length)
              endDrag()
            }}
          >
            {zone !== null && <div className={cn("pointer-events-none absolute rounded-sm border-2 border-primary/60 bg-primary/15", ZONE_CLASS[zone])} />}
          </div>
        )}
      </div>
    </section>
  )
}
