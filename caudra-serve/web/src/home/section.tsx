import { MonitorIcon, ServerIcon } from "lucide-react"
import { cn } from "cn"
import { useState, type ReactNode } from "react"

import { Control } from "#web/browser/control"
import { EmptyState } from "#web/components/surfaces/empty-state"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { Button } from "#web/components/ui/button"
import { SELF_NODE, type NodeId } from "@/lib/node"
import { PLACE_SEPARATOR } from "@/projects/api"
import { machineLabel, useApp } from "@/store"

export const SHOW_ALL = "Show all"
export const SHOW_FEWER = "Show fewer"
const LOADING = "Loading…"

/** The machine `node` names, as `machineLabel` names it. */
export function MachineBadge({ node }: { node: NodeId }) {
  const label = useApp((state) => machineLabel(state, node))
  if (label === null) return null
  return <StatusPill tone="muted" size="sm" icon={node === SELF_NODE ? ServerIcon : MonitorIcon} label={label} data-testid="machine-badge" />
}

/** A row that opens what it names, with what it says below its name. While `unavailable`
 * names a reason, the row says it instead of opening. */
export function Row({ title, details, badge, mark, onOpen, actions, testId, indent = "", unavailable = null, ...data }: { title: string; details: (string | null)[]; badge?: ReactNode; mark?: ReactNode; onOpen: () => void; actions?: ReactNode; testId: string; indent?: string; unavailable?: string | null } & Record<`data-${string}`, string>) {
  return (
    <li className={cn("flex min-w-0 items-center gap-1 pr-1", indent)} data-testid={testId} {...data}>
      <Control type="button" unavailable={unavailable} className="grid min-w-0 flex-1 gap-0.5 rounded-md px-3 py-2 text-left hover:bg-accent focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring aria-disabled:opacity-50 aria-disabled:hover:bg-transparent" onClick={onOpen}>
        <span className="flex min-w-0 items-center gap-2">
          <span className="truncate text-sm font-medium">{title}</span>
          {mark}
        </span>
        <span className="flex min-w-0 items-center gap-2 text-xs text-muted-foreground">
          {badge}
          <span className="truncate">{details.filter((detail) => detail !== null && detail !== "").join(PLACE_SEPARATOR)}</span>
        </span>
      </Control>
      {actions}
    </li>
  )
}

/** A titled list of at most `limit` rows until asked for all, or what it says when it has none. */
export function Section({ title, testId, rows, limit, empty, more }: { title: string; testId: string; rows: ReactNode[] | null; limit: number; empty?: string; more?: { label: string; run: () => void } }) {
  const [all, setAll] = useState(false)
  if (rows?.length === 0 && empty === undefined) return null
  const longer = rows !== null && rows.length > limit
  const toggle = longer && more === undefined ? { label: all ? SHOW_FEWER : SHOW_ALL, run: () => setAll(!all) } : null
  const link = more ?? toggle
  return (
    <section className="grid min-w-0 content-start gap-2" data-testid={testId} aria-label={title}>
      <header className="flex min-h-8 items-center justify-between gap-2">
        <h2 className="text-sm font-medium text-muted-foreground">{title}</h2>
        {link !== null && (
          <Button type="button" variant="link" size="sm" className="h-auto px-0" onClick={link.run}>
            {link.label}
          </Button>
        )}
      </header>
      {rows === null ? (
        <p role="status" className="text-sm text-muted-foreground">{LOADING}</p>
      ) : rows.length === 0 ? (
        <EmptyState compact data-testid="home-empty">{empty}</EmptyState>
      ) : (
        <ul className="grid divide-y rounded-md border">{all ? rows : rows.slice(0, limit)}</ul>
      )}
    </section>
  )
}
