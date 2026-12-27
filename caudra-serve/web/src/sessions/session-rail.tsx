import { cn } from "cn"
import { MessageSquareIcon } from "lucide-react"
import { useRef } from "react"
import { useShallow } from "zustand/react/shallow"

import { HoverCard, HoverCardContent, HoverCardTrigger } from "#web/components/ui/hover-card"
import { useHeldCard, useHoverCard } from "#web/hooks/use-hover-cards"
import { SidebarMenu, SidebarMenuButton, SidebarMenuItem } from "#web/components/ui/sidebar"
import type { ListedSession } from "@/sessions/api"
import type { AgentMode } from "@/events/stream"
import { attentionLabel, railRows, sessionAttention, sessionMode, shownOrder, type Attention } from "@/sessions/organization"
import { RailCard } from "#web/sessions/rail-card"
import { Glyph, middleClickOpens, useRevealedWhileActive, useSessionLabel } from "#web/sessions/session-row"
import { useOrganized } from "@/sessions/use-organized"
import { usePageShown } from "#web/spaces/space-pages"
import { placeText } from "#web/spaces/switch"
import { sessionSpace } from "@/spaces/scope"
import { shellsLabel, subagentsLabel, useShells, useSubagents } from "#web/status/session-status"
import { useApp } from "@/store"

const RAIL_LABEL = "Sessions"
const TIP_SEPARATOR = " · "
const PART_SEPARATOR = ", "
/** The most subagents a marker counts before it says only that there are more. */
export const MAX_BADGE = 9
/** How long a pointer rests on a marker before its card opens. */
export const CARD_DELAY_MS = 300
const GROUP = "gap-1 not-first:border-t not-first:pt-1"
/** Rings a mark in the marker's own background, so it cuts out of the icon. */
const CUTOUT = "ring-2 ring-sidebar group-hover/menu-button:ring-sidebar-accent group-data-active/menu-button:ring-sidebar-accent"

/** What the marker of `title` says: its space, its status and what it runs, after its title. */
export function markerLabel(title: string, pill: Attention | null, subagents = 0, shells: number | null = null, mode: AgentMode = "build", space: string | null = null): string {
  const parts = [
    pill && attentionLabel(pill, mode),
    subagents > 0 && subagentsLabel(subagents),
    shells !== null && shells > 0 && shellsLabel(shells),
  ].filter(Boolean)
  return [title, space, parts.join(PART_SEPARATOR)].filter(Boolean).join(TIP_SEPARATOR)
}

/** How the badge counts `subagents`. */
export function badgeCount(subagents: number): string {
  return subagents > MAX_BADGE ? `${MAX_BADGE}+` : String(subagents)
}

function Marker({ session, pill }: { session: ListedSession; pill: Attention | null }) {
  const open = useApp((state) => state.open)
  const active = useApp((state) => state.activeSessionId === session.id)
  const covered = usePageShown()
  const subagents = useSubagents(session.id)
  const shells = useShells(session.id)
  const mode = useApp((state) => sessionMode(state, session.id))
  const space = useApp((state) => placeText(state.spaces, sessionSpace(state, session)))
  const label = markerLabel(useSessionLabel(session), pill, subagents, shells, mode, space)
  const [card, setCard] = useHoverCard(session.id)
  const marker = useRef<HTMLButtonElement>(null)
  const { hold, openChange, dismiss } = useHeldCard(marker, card, setCard)
  useRevealedWhileActive(marker, active)
  return (
    <SidebarMenuItem>
      <HoverCard open={card} onOpenChange={openChange} openDelay={CARD_DELAY_MS} closeDelay={0}>
        <HoverCardTrigger asChild {...hold}>
          <SidebarMenuButton
            ref={marker}
            isActive={active && !covered}
            aria-label={label}
            className="justify-center"
            {...middleClickOpens(open, session)}
            onClick={() => {
              dismiss()
              open(session)
            }}
            data-testid="rail-session"
            data-session-id={session.id}
            data-attention={pill ?? undefined}
            data-subagents={subagents || undefined}
            data-shells={shells || undefined}
          >
            <span className="relative flex overflow-visible!">
              {pill === null && !session.pinned ? (
                <MessageSquareIcon aria-hidden className="text-muted-foreground" />
              ) : (
                <Glyph pill={pill} pinned={session.pinned === true} mode={mode} />
              )}
              {shells !== null && shells > 0 && (
                <span
                  aria-hidden
                  className={cn("absolute -top-1 -right-1 size-1.5 rounded-full bg-muted-foreground", CUTOUT)}
                  data-testid="rail-shells"
                />
              )}
              {subagents > 0 && (
                <span
                  aria-hidden
                  className={cn("absolute -right-2 -bottom-1.5 flex h-3 min-w-3 items-center justify-center rounded-full bg-foreground px-0.5 text-[8px] leading-none font-semibold text-background tabular-nums", CUTOUT)}
                  data-testid="rail-subagents"
                >
                  {badgeCount(subagents)}
                </span>
              )}
            </span>
          </SidebarMenuButton>
        </HoverCardTrigger>
        <HoverCardContent side="right" align="start" sideOffset={0} className="w-72 data-closed:animate-none">
          <RailCard session={session} pill={pill} onReveal={dismiss} />
        </HoverCardContent>
      </HoverCard>
    </SidebarMenuItem>
  )
}

/** The collapsed sidebar's sessions in the list's sections, one status mark
 * each: what needs the user, what works, the pins, and what finished unseen.
 * The open session gets a mark of its own when none of them holds it. */
export function SessionRail() {
  const organized = useOrganized()
  const activeId = useApp((state) => state.activeSessionId)
  const groups = railRows(organized)
  const openRow = groups.some((group) => group.rows.some((row) => row.id === activeId))
    ? null
    : organized.recent.find((row) => row.id === activeId)
  const pills = useApp(
    useShallow((state) =>
      Object.fromEntries(shownOrder(organized).map((row) => [row.id, sessionAttention(state, row.id)]))
    )
  )
  const pill = (id: string) => pills[id] ?? null
  return (
    <nav
      aria-label={RAIL_LABEL}
      className="no-scrollbar absolute inset-0 flex flex-col gap-1 overflow-y-auto px-2 py-1"
      data-testid="session-rail"
    >
      {groups.map((group) => (
        <SidebarMenu key={group.section} data-section={group.section} className={GROUP}>
          {group.rows.map((row) => (
            <Marker key={row.id} session={row} pill={pill(row.id)} />
          ))}
        </SidebarMenu>
      ))}
      {openRow && (
        <SidebarMenu data-section="open" className={GROUP}>
          <Marker session={openRow} pill={pill(openRow.id)} />
        </SidebarMenu>
      )}
    </nav>
  )
}
