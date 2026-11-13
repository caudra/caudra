import { useShallow } from "zustand/react/shallow"

import { SidebarMenu, SidebarMenuButton, SidebarMenuItem } from "@/components/ui/sidebar"
import type { ListedSession } from "@/sessions/api"
import { ATTENTION_LABELS, railRows, sessionAttention, shownOrder, type Attention } from "@/sessions/organization"
import { Glyph, middleClickOpens } from "@/sessions/session-row"
import { useOrganized } from "@/sessions/use-organized"
import { useApp } from "@/store"

const RAIL_LABEL = "Sessions"
const TIP_SEPARATOR = " · "

/** What the marker of `title` says, its status after its title. */
export function markerLabel(title: string, pill: Attention | null): string {
  return pill ? `${title}${TIP_SEPARATOR}${ATTENTION_LABELS[pill]}` : title
}

function Marker({ session, pill }: { session: ListedSession; pill: Attention | null }) {
  const open = useApp((state) => state.open)
  const active = useApp((state) => state.activeSessionId === session.id)
  const label = markerLabel(session.title || session.name, pill)
  return (
    <SidebarMenuItem>
      <SidebarMenuButton
        isActive={active}
        tooltip={label}
        aria-label={label}
        className="justify-center"
        {...middleClickOpens(open, session)}
        onClick={() => open(session)}
        data-testid="rail-session"
        data-session-id={session.id}
        data-attention={pill ?? undefined}
      >
        <Glyph pill={pill} pinned={session.pinned === true} />
      </SidebarMenuButton>
    </SidebarMenuItem>
  )
}

/** The collapsed sidebar's sessions in the list's sections, one status mark
 * each: what needs the user, the pins, and what works or finished unseen. */
export function SessionRail() {
  const organized = useOrganized()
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
      {railRows(organized, pill).map((group) => (
        <SidebarMenu key={group.section} data-section={group.section} className="gap-1 not-first:border-t not-first:pt-1">
          {group.rows.map((row) => (
            <Marker key={row.id} session={row} pill={pill(row.id)} />
          ))}
        </SidebarMenu>
      ))}
    </nav>
  )
}
