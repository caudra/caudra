import { ChevronRightIcon } from "lucide-react"
import { cn } from "cn"
import { useState, type ReactNode } from "react"

import { Control } from "#web/browser/control"
import { EmptyState } from "#web/components/surfaces/empty-state"
import { Badge } from "#web/components/ui/badge"
import { Button } from "#web/components/ui/button"
import { MachineMark } from "#web/nodes/machine-mark"
import { SpaceLine } from "#web/spaces/space-line"
import type { NodeId } from "@/lib/node"
import { PLACE_SEPARATOR } from "@/projects/api"
import { machineLabel, useApp } from "@/store"

export const SHOW_ALL = "Show all"
export const SHOW_FEWER = "Show fewer"
const LOADING = "Loading…"
const SECTION_KEY = "caudra-home-section-"
const SECTION_OPEN = "open"

/** The machine `node` names, as `machineLabel` names it. */
export function MachineBadge({ node }: { node: NodeId }) {
  const label = useApp((state) => machineLabel(state, node))
  if (label === null) return null
  return (
    <Badge variant="secondary" className="gap-1" data-testid="machine-badge">
      <MachineMark node={node} />
      <span>{label}</span>
    </Badge>
  )
}

/** A row that opens what it names, with the space it is in and what it says below its name. While `unavailable`
 * names a reason, the row says it instead of opening. */
export function Row({ title, space = null, details, icon, badge, mark, onOpen, actions, testId, indent = "", unavailable = null, ...data }: { title: string; space?: string | null; details: (string | null)[]; icon?: ReactNode; badge?: ReactNode; mark?: ReactNode; onOpen: () => void; actions?: ReactNode; testId: string; indent?: string; unavailable?: string | null } & Record<`data-${string}`, string>) {
  return (
    <li className={cn("flex min-w-0 items-center gap-1 pr-1", indent)} data-testid={testId} {...data}>
      <Control type="button" unavailable={unavailable} className="grid min-w-0 flex-1 gap-0.5 rounded-md px-3 py-2 text-left hover:bg-accent focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring aria-disabled:opacity-50 aria-disabled:hover:bg-transparent" onClick={onOpen}>
        <span className="flex min-w-0 items-center gap-2">
          {icon}
          <span className="truncate text-sm font-medium">{title}</span>
          {mark}
        </span>
        <span className="flex min-w-0 items-center gap-2 text-xs text-muted-foreground">
          {badge}
          <SpaceLine space={space} rest={details.filter((detail) => detail !== null && detail !== "").join(PLACE_SEPARATOR)} />
        </span>
      </Control>
      {actions}
    </li>
  )
}

type More = { label: string; run: () => void }

/** At most `limit` of `rows` until asked for all, `more` below them, or what it says when it has none. */
export function Rows({ rows, limit, empty, more }: { rows: ReactNode[] | null; limit: number; empty?: string | undefined; more?: More | undefined }) {
  const [all, setAll] = useState(false)
  const longer = rows !== null && rows.length > limit
  const link = more ?? (longer ? { label: all ? SHOW_FEWER : SHOW_ALL, run: () => setAll(!all) } : null)
  if (rows === null) return <p role="status" className="text-sm text-muted-foreground">{LOADING}</p>
  if (rows.length === 0) return <EmptyState compact data-testid="home-empty">{empty}</EmptyState>
  return (
    <div className="grid min-w-0 gap-1">
      <ul className="grid divide-y rounded-md border">{all ? rows : rows.slice(0, limit)}</ul>
      {link !== null && <MoreLink more={link} />}
    </div>
  )
}

function MoreLink({ more }: { more: More }) {
  return (
    <Button type="button" variant="link" size="sm" className="h-auto justify-self-start px-0" onClick={more.run}>
      {more.label}
    </Button>
  )
}

export function Panel({ title, testId, aside, children }: { title: string; testId: string; aside?: ReactNode; children: ReactNode }) {
  return (
    <section className="grid min-w-0 content-start gap-2" data-testid={testId} aria-label={title}>
      <div className="flex min-h-8 min-w-0 items-center gap-2">
        <h2 className="min-w-0 truncate text-sm font-medium text-muted-foreground">{title}</h2>
        {aside}
      </div>
      {children}
    </section>
  )
}

/** A titled list of at most `limit` rows until asked for all, or what it says when it has none.
 * Without `empty`, a section with no rows does not show. */
export function Section({ title, testId, rows, limit, empty, more }: { title: string; testId: string; rows: ReactNode[] | null; limit: number; empty?: string; more?: More }) {
  if (rows?.length === 0 && empty === undefined) return null
  return (
    <Panel title={title} testId={testId}>
      <Rows rows={rows} limit={limit} empty={empty} more={more} />
    </Panel>
  )
}

/** Whether section `id` is open, as this browser last left it, closed at first. */
export function useSectionOpen(id: string): [boolean, (open: boolean) => void] {
  const key = `${SECTION_KEY}${id}`
  const [open, setOpen] = useState(() => localStorage.getItem(key) === SECTION_OPEN)
  return [open, (next: boolean) => {
    setOpen(next)
    if (next) localStorage.setItem(key, SECTION_OPEN)
    else localStorage.removeItem(key)
  }]
}

/** A section folded to its title and `summary` until opened, which draws `children` only while open. */
export function Disclosure({ title, summary, testId, open, setOpen, children }: { title: string; summary: string | null; testId: string; open: boolean; setOpen: (open: boolean) => void; children: ReactNode }) {
  return (
    <details className="group grid min-w-0 gap-2" data-testid={testId} aria-label={title} open={open} onToggle={(event) => { if (event.currentTarget.open !== open) setOpen(event.currentTarget.open) }}>
      <summary className="flex min-h-8 min-w-0 cursor-pointer list-none items-center gap-1.5 rounded-md text-sm outline-none focus-visible:ring-2 focus-visible:ring-ring pointer-coarse:min-h-11 [&::-webkit-details-marker]:hidden">
        <ChevronRightIcon aria-hidden className="size-4 shrink-0 text-muted-foreground transition-transform group-open:rotate-90" />
        <h2 className="shrink-0 font-medium text-muted-foreground">{title}</h2>
        {summary && <span className="min-w-0 truncate text-xs text-muted-foreground" data-testid="home-summary">{summary}</span>}
      </summary>
      {open && <div className="mt-2 min-w-0">{children}</div>}
    </details>
  )
}
