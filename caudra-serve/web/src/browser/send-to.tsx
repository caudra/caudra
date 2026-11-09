import { useMemo } from "react"
import { ChevronDownIcon, PlusIcon, SendIcon } from "lucide-react"
import type { TabId } from "@/center/model"
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuRadioGroup,
  DropdownMenuRadioItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger
} from "@/components/ui/dropdown-menu"
import type { Project } from "@/projects/api"
import { usePanel } from "@/router"
import { projectsOf, useApp } from "@/store"
import { sessionBrowserProject } from "./discovery"
import type { BrowserTab } from "./page"
import { attachmentsWaiting, projectSessions, resolveTarget, UNTITLED, type TargetSession } from "./target"

export const FOLLOW = "follow"
export const NO_TARGET = "No session"
const MAX_LISTED = 8

export interface SendTarget {
  project: Project | undefined
  sessions: TargetSession[]
  target: TargetSession | null
}

/** The sessions a browser tab can add to, and the one it adds to now. */
export function useSendTarget(tab: BrowserTab): SendTarget {
  const { sessionId } = usePanel()
  const project = useApp((state) => projectsOf(state, tab.node)?.find((listed) => listed.id === tab.project))
  const openTitle = useApp((state) => {
    if (sessionId === null) return null
    const at = sessionBrowserProject(state, sessionId)
    return at.node === tab.node && at.project === tab.project ? state.sessions[sessionId]?.title || UNTITLED : null
  })
  const sessions = useMemo(
    () => projectSessions(project, sessionId !== null && openTitle !== null ? { id: sessionId, title: openTitle } : null),
    [project, sessionId, openTitle]
  )
  return { project, sessions, target: resolveTarget({ chosen: tab.target, routed: sessionId, sessions }) }
}

/** Chooses the session Grab, Screenshot and Cite add to. */
export function SendTo({ id, tab, project, sessions, target }: { id: TabId; tab: BrowserTab } & SendTarget) {
  const drafts = useApp((state) => state.drafts)
  const setTarget = useApp((state) => state.setBrowserTarget)
  const newSession = useApp((state) => state.newSession)
  const refreshProjects = useApp((state) => state.refreshProjects)
  const chosen = sessions.some((session) => session.id === tab.target) ? tab.target! : FOLLOW
  const shown = sessions.filter((session, index) => index < MAX_LISTED || session.id === chosen)
  return (
    <DropdownMenu
      onOpenChange={(open) => {
        if (open) void refreshProjects()
      }}
    >
      <DropdownMenuTrigger className="browser-button" aria-label={`Send to ${target?.title ?? NO_TARGET}`}>
        <SendIcon />
        <span className="max-w-40 truncate">{target?.title ?? NO_TARGET}</span>
        <ChevronDownIcon />
      </DropdownMenuTrigger>
      <DropdownMenuContent align="start" className="max-w-80">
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
      </DropdownMenuContent>
    </DropdownMenu>
  )
}
