import { MoreHorizontalIcon, PinIcon } from "lucide-react"
import { lazy, Suspense, useState } from "react"
import { toast } from "sonner"

import { Badge } from "@/components/ui/badge"
import { Button } from "@/components/ui/button"
import { SidebarMenuButton, SidebarMenuItem, useSidebar } from "@/components/ui/sidebar"
import { baseName } from "@/lib/paths"
import type { ListedSession } from "@/sessions/api"
import { attention, ATTENTION_LABELS } from "@/sessions/organization"
import { SessionStatus, SessionSubagents } from "@/status/session-status"
import { useApp } from "@/store"

const SessionActions = lazy(() => import("@/sessions/session-actions"))
export const PIN_DRAG_TYPE = "application/x-caudra-session"
export function actionFailed(error: unknown) {
  toast.error(error instanceof Error ? error.message : "Could not change the session")
}

export function SessionRow({
  session,
  showProject,
}: {
  session: ListedSession
  showProject: boolean
}) {
  const open = useApp((state) => state.open)
  const active = useApp((state) => state.activeSessionId === session.id)
  const held = useApp((state) => !state.statusLive && Object.hasOwn(state.held, session.id))
  const status = useApp((state) =>
    Object.hasOwn(state.statuses, session.id) ? state.statuses[session.id] : undefined
  )
  const live = useApp((state) =>
    Object.hasOwn(state.sessions, session.id) ? state.sessions[session.id] : undefined
  )
  const unseen = useApp((state) => state.unseenSessions[session.id] === true)
  const { isMobile, setOpenMobile } = useSidebar()
  const [activated, setActivated] = useState(false)
  const pill = attention(status, live, unseen)
  const title = session.title || session.name
  const content = (
    <SidebarMenuButton
      size="lg"
      isActive={active}
      onClick={() => {
        open(session)
        if (isMobile) setOpenMobile(false)
      }}
      title={title}
      data-testid="session-row"
      data-session-id={session.id}
      data-held={held}
      className="h-auto min-h-11 min-w-0 flex-1 py-1.5"
    >
      <span className="flex min-w-0 flex-1 flex-col gap-0.5">
        <span className="flex min-w-0 items-center gap-1">
          {session.pinned && <PinIcon aria-label="Pinned" className="size-3 shrink-0" />}
          <span className="truncate">{title}</span>
        </span>
        {showProject && (
          <span className="truncate font-mono text-xs text-muted-foreground">
            {baseName(session.cwd)}
          </span>
        )}
        {pill ? (
          <span className="flex flex-wrap gap-1">
            <Badge
              variant={pill === "failed" ? "destructive" : "secondary"}
              className="text-[10px]"
              data-testid="attention-pill"
              data-attention={pill}
            >
              {ATTENTION_LABELS[pill]}
            </Badge>
            {(held || status?.holder === "terminal") && (
              <span className="text-xs text-muted-foreground">in terminal</span>
            )}
          </span>
        ) : (
          <SessionStatus id={session.id} />
        )}
      </span>
    </SidebarMenuButton>
  )
  const plain = (
    <SidebarMenuItem
      onContextMenu={(event) => {
        event.preventDefault()
        setActivated(true)
      }}
    >
      <div className="flex min-w-0 items-center">
        {content}
        <Button
          variant="ghost"
          size="icon"
          className="size-11 shrink-0 sm:size-8"
          aria-label={`Actions for ${title}`}
          onClick={() => setActivated(true)}
        >
          <MoreHorizontalIcon />
        </Button>
      </div>
      <SessionSubagents id={session.id} />
    </SidebarMenuItem>
  )
  return activated || session.pinned ? (
    <Suspense fallback={plain}>
      <SessionActions session={session} initiallyOpen={activated}>
        {content}
      </SessionActions>
    </Suspense>
  ) : (
    plain
  )
}
