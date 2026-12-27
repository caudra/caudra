import { useMemo } from "react"
import { useShallow } from "zustand/react/shallow"

import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogBody,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from "#web/components/ui/alert-dialog"
import { browserProjectKey, isWorktreeTab, type CenterTab } from "@/center/model"
import { terminalLabel } from "@/terminal/api"
import { nodeOf } from "@/lib/node"
import { baseName } from "@/lib/paths"
import { goneTabs, ownedBy, worktreeName, type Project, type Worktree } from "@/projects/api"
import { JumpLink, type Jump } from "#web/projects/jump"
import { usePanel, useLeaveSession } from "#web/router"
import { sessionAttention } from "@/sessions/organization"
import { projectsOf, useApp, type AppState } from "@/store"
import { compareTitle } from "@/workbench/compare"
import { SHORT_HASH } from "@/workbench/model"

export const REMOVE_PROJECT = "Remove"
export const REMOVAL_EFFECT = "Its sessions are archived, and its terminals and browser close. Its files stay on disk. It comes back when you work in it again or add it."
export const WORKTREE_REMOVAL_EFFECT = "Its branch stays, and its sessions move to the main checkout."
export const WORKING_REFUSES = "A working session refuses the removal until it finishes."
export const SESSIONS_TO_ARCHIVE = "Sessions to archive"
export const TERMINALS_TO_CLOSE = "Terminals"
export const PAGES_TO_CLOSE = "Browser tabs"
export const TABS_TO_CLOSE = "Tabs on this page"
export const WORKING = "Working"
export const OPEN = "Open"
const CANCEL = "Cancel"
const GRAPH = "Commit graph"
/** How many names a group shows before it counts the rest. */
const SHOWN_NAMES = 5

type SessionState = typeof WORKING | typeof OPEN
/** Sessions that refuse the removal list first, so the names shown include them. */
const STATE_ORDER: (SessionState | undefined)[] = [WORKING, OPEN, undefined]

export interface RemovalItem {
  name: string
  state?: SessionState
  jump: Jump
}

export interface RemovalGroup {
  label: string
  items: RemovalItem[]
}

/** What {@link removalPreview} reads. */
export type RemovalState = Pick<
  AppState,
  "known" | "statuses" | "sessions" | "unseenSessions" | "terminals" | "browserPages" | "browserNews" | "center" | "projectTree" | "nodeProjects"
>

/** A session that holds a turn, or waits on the user within one. */
function busy(state: RemovalState, id: string): boolean {
  const pill = sessionAttention(state, id)
  return pill === "working" || pill === "approval" || pill === "input" || pill === "provider"
}

function tabName(tab: CenterTab): string {
  switch (tab.kind) {
    case "file":
    case "diff":
    case "merge":
    case "merge-preview":
      return baseName(tab.path)
    case "commit":
      return tab.id.slice(0, SHORT_HASH)
    case "compare":
      return compareTitle(tab)
    default:
      return GRAPH
  }
}

/** What removing `project` archives and closes, each group only when it holds something. */
export function removalPreview(state: RemovalState, project: Project): RemovalGroup[] {
  const node = nodeOf(project)
  const sessions = [...project.sessions, ...(project.worktrees ?? []).flatMap((tree) => tree.sessions)]
    .filter((session) => !(Object.hasOwn(state.known, session.id) && state.known[session.id]!.archivedAt != null))
    .map((session): RemovalItem => {
      const name = Object.hasOwn(state.known, session.id) ? state.known[session.id]!.name : session.title
      const jump: Jump = { kind: "session", id: session.id }
      if (busy(state, session.id)) return { name, state: WORKING, jump }
      return Object.hasOwn(state.statuses, session.id) ? { name, state: OPEN, jump } : { name, jump }
    })
    .sort((a, b) => STATE_ORDER.indexOf(a.state) - STATE_ORDER.indexOf(b.state))
  const listed = projectsOf(state, node) ?? []
  const terminals = state.terminals
    .filter((terminal) => nodeOf(terminal) === node && terminal.computer === undefined && ownedBy(project, listed, terminal.cwd))
    .map((terminal): RemovalItem => ({ name: terminalLabel(terminal), jump: { kind: "tab", tab: { kind: "terminal", id: terminal.id, node }, cwd: terminal.cwd } }))
  const key = browserProjectKey(node, project.id)
  const pages = (state.browserPages[key] ?? state.browserNews[key]?.tabs ?? []).map(
    (page): RemovalItem => ({ name: page.title || page.url, jump: { kind: "tab", tab: { kind: "browser", node, project: project.id, page: page.id }, cwd: project.root } })
  )
  const gone = goneTabs(node, [project], [], () => undefined)
  const tabs = Object.values(state.center.tabs)
    .filter((tab) => isWorktreeTab(tab) && gone(tab))
    .map((tab): RemovalItem => ({ name: tabName(tab), jump: { kind: "tab", tab: { ...tab, node } } }))
  return [
    { label: SESSIONS_TO_ARCHIVE, items: sessions },
    { label: TERMINALS_TO_CLOSE, items: terminals },
    { label: PAGES_TO_CLOSE, items: pages },
    { label: TABS_TO_CLOSE, items: tabs },
  ].filter((group) => group.items.length > 0)
}

function Group({ group, onJump }: { group: RemovalGroup; onJump: () => void }) {
  const more = group.items.length - SHOWN_NAMES
  return (
    <section data-testid="removal-group" className="text-sm">
      <h3 className="font-medium">
        {group.label} ({group.items.length})
      </h3>
      <ul className="text-muted-foreground">
        {group.items.slice(0, SHOWN_NAMES).map((item, index) => (
          <li key={index} className="flex min-w-0 items-baseline">
            <JumpLink jump={item.jump} onJump={onJump}>
              {item.name}
            </JumpLink>
            {item.state && <span className="ml-1 shrink-0 text-xs font-medium text-foreground">{item.state}</span>}
          </li>
        ))}
        {more > 0 && <li>and {more} more</li>}
      </ul>
    </section>
  )
}

/** Asks before removing `project`, listing what the removal archives and closes. */
export function RemoveProjectDialog({ project, close }: { project: Project; close: () => void }) {
  const read = useApp(
    useShallow((state): RemovalState => ({
      known: state.known,
      statuses: state.statuses,
      sessions: state.sessions,
      unseenSessions: state.unseenSessions,
      terminals: state.terminals,
      browserPages: state.browserPages,
      browserNews: state.browserNews,
      center: state.center,
      projectTree: state.projectTree,
      nodeProjects: state.nodeProjects,
    }))
  )
  const groups = useMemo(() => removalPreview(read, project), [read, project])
  const removeProject = useApp((state) => state.removeProject)
  const shown = usePanel().sessionId
  const leaveSession = useLeaveSession()
  const showsOne = useApp((state) => {
    if (shown === null) return false
    const cwd = Object.hasOwn(state.known, shown) ? state.known[shown]!.cwd : state.sessions[shown]?.cwd
    return typeof cwd === "string" && ownedBy(project, projectsOf(state, nodeOf(project)) ?? [], cwd)
  })
  const working = groups.some((group) => group.items.some((item) => item.state === WORKING))
  const remove = async () => {
    if ((await removeProject(project)) && showsOne) leaveSession()
  }
  return (
    <AlertDialog open onOpenChange={(open) => !open && close()}>
      <AlertDialogContent data-testid="remove-project-dialog">
        <AlertDialogHeader>
          <AlertDialogTitle>Remove {project.name}?</AlertDialogTitle>
          <AlertDialogDescription>{REMOVAL_EFFECT}</AlertDialogDescription>
        </AlertDialogHeader>
        {groups.length > 0 && (
          <AlertDialogBody className="flex flex-col gap-4">
            {groups.map((group) => (
              <Group key={group.label} group={group} onJump={close} />
            ))}
            {working && <p className="text-sm text-destructive">{WORKING_REFUSES}</p>}
          </AlertDialogBody>
        )}
        <AlertDialogFooter>
          <AlertDialogCancel>{CANCEL}</AlertDialogCancel>
          <AlertDialogAction variant="destructive" onClick={() => void remove()} data-testid="confirm-remove-project">
            {REMOVE_PROJECT}
          </AlertDialogAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  )
}

/** Asks before removing a linked `worktree`. */
export function RemoveWorktreeDialog({ worktree, close }: { worktree: Worktree; close: () => void }) {
  const removeWorktree = useApp((state) => state.removeWorktree)
  return (
    <AlertDialog open onOpenChange={(open) => !open && close()}>
      <AlertDialogContent data-testid="remove-worktree-dialog">
        <AlertDialogHeader>
          <AlertDialogTitle>Remove {worktreeName(worktree)}?</AlertDialogTitle>
          <AlertDialogDescription>{WORKTREE_REMOVAL_EFFECT}</AlertDialogDescription>
        </AlertDialogHeader>
        <AlertDialogFooter>
          <AlertDialogCancel>{CANCEL}</AlertDialogCancel>
          <AlertDialogAction variant="destructive" onClick={() => void removeWorktree(worktree)} data-testid="confirm-remove">
            {REMOVE_PROJECT}
          </AlertDialogAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  )
}
