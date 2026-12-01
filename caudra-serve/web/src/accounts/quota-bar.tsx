import { quotaTier, resetText, windowUsage, type QuotaTier, type Thresholds } from "@/accounts/usage"
import { Progress } from "#web/components/ui/progress"

const TIER_FILLS: Record<QuotaTier, string> = {
  healthy: "bg-emerald-500",
  low: "bg-amber-500",
  spent: "bg-destructive",
}

/** How much of a quota window is used, filled in the colour of its tier against the provider's thresholds. */
export function QuotaBar({ used, thresholds, label }: { used: number; thresholds: Thresholds; label: string }) {
  const tier = quotaTier(used, thresholds)
  return <Progress aria-label={label} value={used} data-tier={tier} className="h-1.5" indicatorClassName={TIER_FILLS[tier]} />
}

/** One quota window: how much is used, when it resets, and its bar. `account` names the bar for a screen reader. */
export function QuotaWindowRow({ account, label, used, resetsAt, thresholds }: { account: string; label: string; used: number; resetsAt: string | null; thresholds: Thresholds }) {
  return (
    <div className="flex flex-col gap-1">
      <div className="flex flex-wrap justify-between gap-x-2 text-xs">
        <span>{windowUsage(label, used)}</span>
        <span className="text-muted-foreground">{resetText(resetsAt)}</span>
      </div>
      <QuotaBar label={`${account} ${label} used`} used={used} thresholds={thresholds} />
    </div>
  )
}
