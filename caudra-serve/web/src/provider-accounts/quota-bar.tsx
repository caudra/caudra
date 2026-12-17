import { quotaTier, resetText, windowUsage, type QuotaTier, type Thresholds } from "@/provider-accounts/usage"
import { cn } from "cn"

import { Progress } from "#web/components/ui/progress"

export const LIMITING_WINDOW = "Limiting"
const WHOLE = 100
const TIER_FILLS: Record<QuotaTier, string> = {
  healthy: "bg-emerald-500",
  low: "bg-amber-500",
  spent: "bg-destructive",
}

/** How much of a quota window is used, filled in the colour of its tier against the provider's thresholds. `ticks`
 * marks where the window turns Low and Spent. */
export function QuotaBar({ used, thresholds, label, ticks = false }: { used: number; thresholds: Thresholds; label: string; ticks?: boolean }) {
  const tier = quotaTier(used, thresholds)
  const bar = <Progress aria-label={label} value={used} data-tier={tier} className="h-1.5" indicatorClassName={TIER_FILLS[tier]} />
  if (!ticks) return bar
  return (
    <div className="relative">
      {bar}
      {[thresholds.prefer_below, thresholds.switch_below].map((left, index) => (
        <span
          key={index}
          aria-hidden
          data-testid="quota-tick"
          className="absolute -inset-y-0.5 w-0.5 -translate-x-1/2 rounded-full bg-foreground/60"
          style={{ left: `${WHOLE - left}%` }}
        />
      ))}
    </div>
  )
}

/** One quota window: how much is used, when it resets, and its bar. `providerAccount` names the bar for a screen reader.
 * `limiting` marks the window that puts the account at risk. */
export function QuotaWindowRow({ providerAccount, label, used, resetsAt, thresholds, ticks, limiting = false }: { providerAccount: string; label: string; used: number; resetsAt: string | null; thresholds: Thresholds; ticks?: boolean; limiting?: boolean }) {
  return (
    <div className={cn("flex flex-col gap-1", limiting && "-mx-1.5 rounded-md bg-amber-500/10 px-1.5 py-1")} data-limiting={limiting || undefined}>
      <div className="flex flex-wrap justify-between gap-x-2 text-xs">
        <span>
          {windowUsage(label, used)}
          {limiting && <span className="font-medium text-amber-700 dark:text-amber-400">{` · ${LIMITING_WINDOW}`}</span>}
        </span>
        <span className="text-muted-foreground">{resetText(resetsAt)}</span>
      </div>
      <QuotaBar label={`${providerAccount} ${label} used`} used={used} thresholds={thresholds} ticks={ticks} />
    </div>
  )
}
