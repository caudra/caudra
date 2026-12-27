import { useState, type ReactNode } from "react"
import { cn } from "cn"
import { BlocksIcon, ChevronDownIcon, GaugeIcon, InboxIcon, KeyRoundIcon } from "lucide-react"

import { TONES, useAttention, visitGroup } from "#web/attention/context"
import { NEEDS_YOU } from "#web/attention/model"
import { SidebarMenu, SidebarMenuButton, SidebarMenuItem } from "#web/components/ui/sidebar"
import { WORKING } from "#web/sessions/session-list"
import { SessionRow } from "#web/sessions/session-row"
import { SHELF_CLOSED, SHELF_KEY, SHELF_OPEN } from "#web/sessions/shelves"
import { placeText } from "#web/spaces/switch"
import { useOrganized } from "@/sessions/use-organized"
import { useApp } from "@/store"

/** How many rows a section shows until the user asks for the rest. */
const FEW = 3
const ICONS = { quota: GaugeIcon, login: KeyRoundIcon, review: InboxIcon, app: BlocksIcon }
const SHOW_ALL = "Show all"
const SHOW_FEWER = "Show fewer"
const COUNT = "rounded-full bg-secondary px-1.5 text-xs font-medium tabular-nums text-secondary-foreground"

type Group = ReturnType<typeof useAttention>["groups"][number]

/** What waits for the user besides sessions: a quota, a sign-in, a review or an app. */
function OtherRow({ group }: { group: Group }) {
  const view = useAttention()
  const first = group.items[0]!
  const Icon = first.kind === "session" ? InboxIcon : ICONS[first.kind]
  const space = useApp((state) => {
    const app = first.kind === "app" ? state.spaceItems?.items.find(({ kind, item }) => kind === "app" && item === first.name) : undefined
    return app === undefined ? null : placeText(state.spaces, app.home)
  })
  return (
    <SidebarMenuItem>
      <SidebarMenuButton size="sm" className="text-sm font-normal pointer-coarse:h-11" title={group.label} onClick={() => visitGroup(view, group)} data-testid={`needs-you-group-${group.id}`}>
        <Icon aria-hidden className={TONES[group.priority]} />
        <span className="min-w-0 flex-1 truncate">{group.label}</span>
        {space !== null && <span className="max-w-1/2 shrink-0 truncate text-xs text-muted-foreground">{space}</span>}
      </SidebarMenuButton>
    </SidebarMenuItem>
  )
}

function Section({ name, label, count, tone, open: openAll, more, children }: { name: string; label: string; count: number; tone?: string; open?: () => void; more?: { label: string; run: () => void }; children: ReactNode }) {
  const key = `${SHELF_KEY}${name}`
  const [open, setOpen] = useState(() => localStorage.getItem(key) !== SHELF_CLOSED)
  const fold = () => {
    localStorage.setItem(key, open ? SHELF_CLOSED : SHELF_OPEN)
    setOpen(!open)
  }
  return (
    <section aria-label={label} className="px-2 pb-1" data-testid={name}>
      <h3 className="flex items-center text-xs font-medium">
        <button type="button" className="flex min-h-7 min-w-0 flex-1 items-center gap-1 rounded-md px-2 text-left pointer-coarse:min-h-11" aria-expanded={open} onClick={fold} data-testid={`${name}-toggle`}>
          <ChevronDownIcon aria-hidden className={cn("size-3.5 text-muted-foreground", !open && "-rotate-90")} />
          {label}
          <span className={cn(COUNT, tone)} data-testid={`${name}-count`}>{count}</span>
        </button>
        {openAll && <button type="button" className="min-h-7 rounded-md px-2 text-muted-foreground hover:text-foreground pointer-coarse:min-h-11" onClick={openAll} data-testid={`${name}-open`}>{SHOW_ALL}</button>}
      </h3>
      {open && (
        <SidebarMenu className="gap-0">
          {children}
          {more && (
            <SidebarMenuItem>
              <SidebarMenuButton size="sm" className="pl-8 text-muted-foreground pointer-coarse:h-11" onClick={more.run} data-testid={`${name}-more`}>{more.label}</SidebarMenuButton>
            </SidebarMenuItem>
          )}
        </SidebarMenu>
      )}
    </section>
  )
}

/** What needs the user in every space, whichever is picked. Its button opens the overview of all of it. */
export function NeedsYou() {
  const { needs } = useOrganized()
  const { groups, overview } = useAttention()
  const others = groups.filter((group) => group.items[0]?.kind !== "session")
  const count = needs.length + others.reduce((sum, group) => sum + group.items.length, 0)
  if (count === 0) return null
  const sessions = needs.slice(0, FEW)
  const rest = others.slice(0, FEW - sessions.length)
  return (
    <Section name="needs-you" label={NEEDS_YOU} count={count} {...(sessions.length + rest.length < needs.length + others.length && { open: () => overview() })}>
      {sessions.map((session) => <SessionRow key={session.id} session={session} compact />)}
      {rest.map((group) => <OtherRow key={group.id} group={group} />)}
    </Section>
  )
}

/** The sessions that work in every space, whichever is picked. */
export function WorkingEverywhere() {
  const { working } = useOrganized()
  const [all, setAll] = useState(false)
  if (working.length === 0) return null
  const shown = all ? working : working.slice(0, FEW)
  return (
    <Section name="working" label={WORKING} count={working.length} {...(working.length > FEW && { more: { label: all ? SHOW_FEWER : `${SHOW_ALL} ${working.length}`, run: () => setAll(!all) } })}>
      {shown.map((session) => <SessionRow key={session.id} session={session} compact />)}
    </Section>
  )
}

