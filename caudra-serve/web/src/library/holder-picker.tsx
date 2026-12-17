import { useId } from "react"

import { StatusPill } from "#web/components/surfaces/status-pill"
import { Checkbox } from "#web/components/ui/checkbox"
import { Label } from "#web/components/ui/label"
import { MachineMark } from "#web/nodes/machine-mark"
import { holderRows } from "@/headless/use-library-bulk"
import { NO_MANAGED_NODES, NOT_MANAGED_NODE, THIS_HUB } from "@/library/text"
import { SELF_NODE } from "@/lib/node"
import { hubName, listedNodes, OFFLINE, ONLINE, useApp } from "@/store"

/** Boxes for this hub, when `withHub`, and each paired node, choosing whom a library entry goes to. A node this hub
 * does not manage cannot be chosen. */
export function HolderPicker({ chosen, onChange, withHub, testId }: { chosen: ReadonlySet<string>; onChange: (chosen: ReadonlySet<string>) => void; withHub: boolean; testId: string }) {
  const id = useId()
  const rows = holderRows(useApp(hubName), useApp(listedNodes), withHub)
  const toggle = (holder: string, on: boolean) => {
    const next = new Set(chosen)
    if (on) next.add(holder)
    else next.delete(holder)
    onChange(next)
  }
  if (rows.length === 0) return <p className="text-sm text-muted-foreground">{NO_MANAGED_NODES}</p>
  return (
    <ul className="flex flex-col divide-y" data-testid={testId}>
      {rows.map((row) => (
        <li key={row.id} className="flex items-start gap-3 py-2" data-testid="holder-picker-row" data-holder={row.id}>
          <Checkbox id={`${id}-${row.id}`} checked={chosen.has(row.id)} disabled={!row.managed} onCheckedChange={(checked) => toggle(row.id, checked === true)} className="mt-0.5 pointer-coarse:mt-0" />
          <div className="flex min-w-0 flex-1 flex-col gap-1">
            <div className="flex flex-wrap items-center gap-2">
              <Label htmlFor={`${id}-${row.id}`} className="font-medium break-words"><MachineMark node={row.id} />{row.id === SELF_NODE ? THIS_HUB : row.label}</Label>
              {row.id !== SELF_NODE && <StatusPill size="sm" tone={row.online ? "ok" : "muted"} label={row.online ? ONLINE : OFFLINE} />}
            </div>
            {!row.managed && <p className="text-xs text-muted-foreground">{NOT_MANAGED_NODE}</p>}
          </div>
        </li>
      ))}
    </ul>
  )
}
