import { useState, type ReactNode } from "react"
import { cn } from "cn"
import { BlocksIcon, ChevronDownIcon, GaugeIcon, InboxIcon, KeyRoundIcon } from "lucide-react"

import { TONES, useAttention, visitGroup } from "#web/attention/context"
import { NEEDS_YOU, type Group } from "#web/attention/model"
import { SidebarMenu, SidebarMenuButton, SidebarMenuItem } from "#web/components/ui/sidebar"
import { useSections } from "#web/sessions/session-list"
import { SessionRow } from "#web/sessions/session-row"
import { useShelf } from "#web/sessions/shelves"
import { appPlace } from "#web/spaces/switch"
import { PLACE_SEPARATOR } from "@/projects/api"
import type { ListedSession } from "@/sessions/api"
import type { Section } from "@/sessions/organization"
import { useApp } from "@/store"

/** How many rows a section shows until the user asks for the rest. */
const FEW = 3
const ICONS = { session: InboxIcon, quota: GaugeIcon, login: KeyRoundIcon, review: InboxIcon, app: BlocksIcon }
export const WORKING = "Working"
export const SHOW_ALL = "Show all"
export const SHOW_FEWER = "Show fewer"
const COUNT = "rounded-full bg-secondary px-1.5 text-xs font-medium tabular-nums text-secondary-foreground"

const totalOf = (groups: Group[]) => groups.reduce((sum, { total }) => sum + total, 0)

/** At most `limit` of `rows`, and the open session wherever it stands among them. */
function useShown(rows: ListedSession[], limit: number): ListedSession[] {
  const openId = useApp((state) => state.activeSessionId)
  return rows.filter((row, index) => index < limit || row.id === openId)
}

/** What waits for the user besides sessions: a quota, a sign-in, a review or an app. Only an app is in a space. */
function OtherRow({ group }: { group: Group }) {
  const view = useAttention()
  const Icon = ICONS[group.items[0]!.kind]
  const spaces = useApp((state) => [...new Set(group.items.map((issue) => issue.kind === "app" && appPlace(state, issue.name)))].filter(Boolean).join(", "))
  return (
    <SidebarMenuItem>
      <SidebarMenuButton size="sm" className="text-sm font-normal pointer-coarse:h-11" title={[group.label, spaces].filter(Boolean).join(PLACE_SEPARATOR)} onClick={() => visitGroup(view, group)} data-testid={`needs-you-group-${group.id}`}>
        <Icon aria-hidden className={TONES[group.priority]} />
        <span className="min-w-0 flex-1 truncate">{group.label}</span>
        {spaces && <span className="max-w-1/2 shrink-0 truncate text-xs text-muted-foreground">{spaces}</span>}
      </SidebarMenuButton>
    </SidebarMenuItem>
  )
}

function Rows({ testId, section, label, count, open, toggle, showAll, children }: { testId: string; section: Section; label: string; count: number; open: boolean; toggle: () => void; showAll?: () => void; children: ReactNode }) {
  return (
    <section aria-label={label} className="px-2 pb-1" data-testid={testId} data-section={section}>
      <h3 className="flex items-center text-xs font-medium">
        <button type="button" className="flex min-h-7 min-w-0 flex-1 items-center gap-1 rounded-md px-2 text-left pointer-coarse:min-h-11" aria-expanded={open} onClick={toggle} data-testid={`${testId}-toggle`}>
          <ChevronDownIcon aria-hidden className={cn("size-3.5 text-muted-foreground", !open && "-rotate-90")} />
          {label}
          <span className={COUNT} data-testid={`${testId}-count`}>{count}</span>
        </button>
        {showAll && <button type="button" className="min-h-7 rounded-md px-2 text-muted-foreground hover:text-foreground pointer-coarse:min-h-11" onClick={showAll} data-testid={`${testId}-open`}>{SHOW_ALL}</button>}
      </h3>
      <SidebarMenu className="gap-0 empty:hidden">{children}</SidebarMenu>
    </section>
  )
}

/** What needs the user in every space, whichever is picked. Its button opens the overview of all of it while some is out
 * of sight here. The row of the open session stays in sight, also while the section is folded. */
export function NeedsYou() {
  const { needs } = useSections()
  const { groups, total, overview, visit } = useAttention()
  const [open, toggle] = useShelf("needs-you")
  const sessions = useShown(needs, open ? FEW : 0)
  const others = groups.filter(({ items }) => items[0]!.kind !== "session")
  const rest = open ? others.slice(0, Math.max(0, FEW - needs.length)) : []
  // The total also counts sessions that no list holds, such as one on another machine.
  const count = Math.max(total, needs.length + totalOf(others))
  if (count === 0) return null
  const showAll = sessions.length + totalOf(rest) < count ? () => overview() : undefined
  const visitOf = ({ id }: ListedSession) => {
    const issue = groups.flatMap(({ items }) => items).find((item) => item.kind === "session" && item.id === id)
    return issue && (() => visit(issue))
  }
  return (
    <Rows testId="needs-you" section="needs" label={NEEDS_YOU} count={count} open={open} toggle={toggle} showAll={showAll}>
      {sessions.map((session) => <SessionRow key={session.id} session={session} compact visit={visitOf(session)} />)}
      {rest.map((group) => <OtherRow key={group.id} group={group} />)}
    </Rows>
  )
}

/** The sessions that work in every space, whichever is picked. The row of the open session stays in sight here too. */
export function WorkingEverywhere() {
  const { working } = useSections()
  const [open, toggle] = useShelf("working")
  const [all, setAll] = useState(false)
  const shown = useShown(working, open ? (all ? working.length : FEW) : 0)
  if (working.length === 0) return null
  return (
    <Rows testId="working" section="working" label={WORKING} count={working.length} open={open} toggle={toggle}>
      {shown.map((session) => <SessionRow key={session.id} session={session} compact />)}
      {open && working.length > FEW && (
        <SidebarMenuItem>
          <SidebarMenuButton size="sm" className="pl-8 text-muted-foreground pointer-coarse:h-11" onClick={() => setAll(!all)} data-testid="working-more">{all ? SHOW_FEWER : `${SHOW_ALL} ${working.length}`}</SidebarMenuButton>
        </SidebarMenuItem>
      )}
    </Rows>
  )
}
