import { PlusIcon, SendIcon } from "lucide-react"
import type { TabId } from "@/center/model"
import {
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuPortal,
  DropdownMenuRadioGroup,
  DropdownMenuRadioItem,
  DropdownMenuSeparator,
  DropdownMenuSub,
  DropdownMenuSubContent,
  DropdownMenuSubTrigger
} from "#web/components/ui/dropdown-menu"
import { inProject, type Project } from "@/projects/api"
import { usePanel } from "#web/router"
import { useKept } from "@/lib/use-kept"
import { projectsOf, useApp, type AppState } from "@/store"
import { sessionBrowserProject } from "./discovery"
import type { BrowserTab } from "./page"
import { attachmentsWaiting, projectSessions, resolveTarget, UNTITLED, type TargetSession } from "./target"

export const FOLLOW = "follow"
export const NO_TARGET = "No session"
export const MAX_LISTED = 8

/** What a browser tab shows of its project, and where a new session there starts. */
export type TargetProject = Pick<Project, "root" | "name" | "instance">

export interface SendTarget {
  project: TargetProject | undefined
  sessions: TargetSession[]
  target: TargetSession | null
}

function sendTargetIn(state: AppState, tab: BrowserTab, sessionId: string | null): Omit<SendTarget, "target"> {
  const project = projectsOf(state, tab.node)?.find((listed) => listed.id === tab.project)
  const at = sessionId === null ? null : sessionBrowserProject(state, sessionId)
  // A repository nested in the tab's project gets a row of its own once the listing catches up with a session started there.
  const works = at !== null && at.node === tab.node && (at.project === tab.project || (at.cwd !== null && project !== undefined && inProject(project, at.cwd)))
  const open = sessionId !== null && works ? { id: sessionId, title: state.sessions[sessionId]?.title || UNTITLED } : null
  return {
    project: project && { root: project.root, name: project.name, instance: project.instance },
    sessions: projectSessions(project, open),
  }
}

/** The sessions a browser tab can add to, and the one it adds to now. Only
 * their titles and order count, so a listing that moves no more than a
 * session's time keeps them as they were. */
export function useSendTarget(tab: BrowserTab): SendTarget {
  const { sessionId } = usePanel()
  const { project, sessions } = useApp(useKept((state) => sendTargetIn(state, tab, sessionId)))
  return { project, sessions, target: resolveTarget({ chosen: tab.target, routed: sessionId, sessions }) }
}

/** The browser menu's submenu that chooses the session Grab, Screenshot and Cite add to. */
export function SendToMenu({ id, tab, project, sessions, target }: { id: TabId; tab: BrowserTab } & SendTarget) {
  const drafts = useApp((state) => state.drafts)
  const setTarget = useApp((state) => state.setBrowserTarget)
  const newSession = useApp((state) => state.newSession)
  const chosen = sessions.some((session) => session.id === tab.target) ? tab.target! : FOLLOW
  const shown = sessions.filter((session, index) => index < MAX_LISTED || session.id === chosen)
  return (
    <DropdownMenuSub>
      <DropdownMenuSubTrigger aria-label={`Send to ${target?.title ?? NO_TARGET}`}>
        <SendIcon />
        Send to
        <span className="max-w-40 truncate text-muted-foreground">{target?.title ?? NO_TARGET}</span>
      </DropdownMenuSubTrigger>
      <DropdownMenuPortal>
        <DropdownMenuSubContent className="max-w-80">
          <DropdownMenuLabel>Send Grab, Screenshot and Cite to</DropdownMenuLabel>
          <DropdownMenuRadioGroup value={chosen} onValueChange={(value) => setTarget(id, value === FOLLOW ? null : value)}>
            <DropdownMenuRadioItem value={FOLLOW}>
              Open chat
              {chosen === FOLLOW && <span className="text-muted-foreground">(following)</span>}
            </DropdownMenuRadioItem>
            {shown.map((session) => {
              const count = drafts[session.id]?.attachments.length ?? 0
              return (
                <DropdownMenuRadioItem key={session.id} value={session.id} data-session-id={session.id} aria-label={count ? `${session.title}, ${attachmentsWaiting(count)}` : undefined}>
                  <span className="truncate">{session.title}</span>
                  {count > 0 && <span className="ml-auto rounded-full bg-muted px-1.5 text-xs tabular-nums">{count}</span>}
                </DropdownMenuRadioItem>
              )
            })}
          </DropdownMenuRadioGroup>
          <DropdownMenuSeparator />
          <DropdownMenuItem
            disabled={project === undefined}
            onSelect={() => {
              if (project === undefined) return
              setTarget(id, null)
              void newSession(project.root, undefined, tab.node, project.instance)
            }}
          >
            <PlusIcon />
            New session in {project?.name ?? tab.project}
          </DropdownMenuItem>
        </DropdownMenuSubContent>
      </DropdownMenuPortal>
    </DropdownMenuSub>
  )
}
