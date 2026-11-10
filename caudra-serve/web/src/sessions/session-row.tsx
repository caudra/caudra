import {
  ArchiveIcon,
  CircleAlertIcon,
  CircleIcon,
  LoaderCircleIcon,
  MessageCircleQuestionIcon,
  MoreHorizontalIcon,
  PinIcon,
  ShieldAlertIcon,
} from "lucide-react"
import { cn } from "cn"
import { lazy, Suspense, useState, type ComponentProps } from "react"
import { toast } from "sonner"

import { Button } from "@/components/ui/button"
import { SidebarMenuButton, SidebarMenuItem, useSidebar } from "@/components/ui/sidebar"
import { useTouchTargets } from "@/hooks/use-mobile"
import { useNow } from "@/hooks/use-now"
import { nodeOf } from "@/lib/node"
import { placeLabel } from "@/projects/api"
import type { ListedSession } from "@/sessions/api"
import { age, ATTENTION_LABELS, sessionAttention, type Attention } from "@/sessions/organization"
import { SessionHolder, SessionSubagents, STOPPING, subagentsLabel, useSubagents } from "@/status/session-status"
import { machineReachable, projectsOf, useApp } from "@/store"

const SessionActions = lazy(() => import("@/sessions/session-actions"))
export const PIN_DRAG_TYPE = "application/x-caudra-session"
export const ARCHIVE = "Archive"
export const SESSION_ARCHIVED = "Session archived"
export function actionFailed(error: unknown) {
  toast.error(error instanceof Error ? error.message : "Could not change the session")
}

export const TONES: Record<Attention, string> = {
  approval: "text-amber-600 dark:text-amber-400",
  input: "text-sky-600 dark:text-sky-400",
  failed: "text-destructive",
  working: "text-muted-foreground",
  unseen: "text-emerald-700 dark:text-emerald-400",
}
/** Leaves room for the row's buttons, and hides the word they cover once a
 * pointer or the keyboard shows them. */
const UNDER_ACTIONS =
  "min-w-14 text-right group-hover/menu-item:invisible group-has-[:focus-visible]/menu-item:invisible group-has-[[aria-expanded=true]]/menu-item:invisible"
const OVER_ROW =
  "absolute top-1/2 size-7 -translate-y-1/2 opacity-0 group-hover/menu-item:opacity-100 group-has-[:focus-visible]/menu-item:opacity-100"

function Glyph({ pill, pinned }: { pill: Attention | null; pinned: boolean }) {
  const tone = pill ? TONES[pill] : undefined
  switch (pill) {
    case "approval":
      return <ShieldAlertIcon aria-hidden className={tone} />
    case "input":
      return <MessageCircleQuestionIcon aria-hidden className={tone} />
    case "failed":
      return <CircleAlertIcon aria-hidden className={tone} />
    case "working":
      return <LoaderCircleIcon aria-hidden className={cn(tone, "animate-spin")} data-testid="status-spinner" />
    case "unseen":
      return <CircleIcon aria-hidden className={cn(tone, "scale-50 fill-current")} />
    case null:
      return pinned ? (
        <PinIcon aria-label="Pinned" className="scale-75 text-muted-foreground" />
      ) : (
        <span aria-hidden className="size-4 shrink-0" />
      )
  }
}

/** The button that opens a row's actions: over the row's end until a
 * pointer or the keyboard reaches the row, beside it on a touch screen. */
export function ActionsTrigger({ title, ...props }: ComponentProps<typeof Button> & { title: string }) {
  const touch = useTouchTargets()
  return (
    <Button
      variant="ghost"
      size="icon"
      aria-label={`Actions for ${title}`}
      {...props}
      className={touch ? "size-11 shrink-0" : cn(OVER_ROW, "right-1 aria-expanded:opacity-100")}
    >
      <MoreHorizontalIcon />
    </Button>
  )
}

/** Archives a listed session in one click, where a pointer or the keyboard
 * reaches its row. A touch screen archives from the row's actions. */
export function ArchiveButton({ session }: { session: ListedSession }) {
  const change = useApp((state) => state.changeSession)
  const reachable = useApp((state) => machineReachable(state, nodeOf(session), session.id))
  const touch = useTouchTargets()
  if (touch || !reachable || session.archivedAt != null) {
    return null
  }
  return (
    <Button
      variant="ghost"
      size="icon"
      title={ARCHIVE}
      aria-label={`${ARCHIVE} ${session.title || session.name}`}
      className={cn(OVER_ROW, "right-8")}
      onClick={() => void change(session, { archived: true }, SESSION_ARCHIVED).catch(actionFailed)}
      data-testid="archive-session"
    >
      <ArchiveIcon />
    </Button>
  )
}

/** The subagents of the open session; any other row only counts its own. */
export function OpenSubagents({ id }: { id: string }) {
  const active = useApp((state) => state.activeSessionId === id)
  return active ? <SessionSubagents id={id} /> : null
}

export function SessionRow({ session }: { session: ListedSession }) {
  const now = useNow()
  const open = useApp((state) => state.open)
  const active = useApp((state) => state.activeSessionId === session.id)
  const held = useApp((state) => !state.statusLive && Object.hasOwn(state.held, session.id))
  const pill = useApp((state) => sessionAttention(state, session.id))
  const stopping = useApp(
    (state) => Object.hasOwn(state.statuses, session.id) && state.statuses[session.id]!.stopping === true
  )
  const place = useApp((state) => placeLabel(session.cwd, projectsOf(state, nodeOf(session)) ?? []))
  const scope = useApp((state) =>
    state.group !== null && nodeOf(state.group) === nodeOf(session)
      ? placeLabel(state.group.root, projectsOf(state, nodeOf(session)) ?? [])
      : null
  )
  const subagents = useSubagents(session.id)
  const { isMobile, setOpenMobile } = useSidebar()
  const touch = useTouchTargets()
  const [activated, setActivated] = useState(false)
  const title = session.title || session.name
  const word = stopping
    ? STOPPING
    : pill
      ? ATTENTION_LABELS[pill]
      : session.updatedAt && age(session.updatedAt, now)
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
      className="h-auto min-w-0 flex-1 py-1.5"
    >
      <span className="flex min-w-0 flex-1 flex-col gap-0.5">
        <span className="flex min-w-0 items-center gap-2">
          <Glyph pill={pill} pinned={session.pinned === true} />
          <span
            className={cn(
              "min-w-0 flex-1 truncate",
              pill === "working" ? "opacity-70" : pill && "font-medium"
            )}
          >
            {title}
          </span>
          {word && (
            <span
              className={cn(
                "shrink-0 text-xs font-normal tabular-nums",
                pill ? TONES[pill] : "text-muted-foreground",
                !touch && UNDER_ACTIONS
              )}
              data-testid={pill ? "attention-pill" : "session-age"}
              data-attention={pill ?? undefined}
            >
              {word}
            </span>
          )}
        </span>
        <span className="flex min-w-0 items-center gap-1.5 pl-6 text-xs font-normal text-muted-foreground empty:hidden [&_svg]:size-3!">
          {place !== scope && (
            <span className="truncate" data-testid="session-place">
              {place}
            </span>
          )}
          <SessionHolder id={session.id} node={nodeOf(session)} />
          {subagents > 0 && !active && (
            <span className="shrink-0" data-testid="subagent-count">
              {subagentsLabel(subagents)}
            </span>
          )}
        </span>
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
        <ArchiveButton session={session} />
        <ActionsTrigger title={title} onClick={() => setActivated(true)} />
      </div>
      <OpenSubagents id={session.id} />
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
