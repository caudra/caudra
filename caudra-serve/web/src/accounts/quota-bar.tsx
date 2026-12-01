import { quotaTier, type QuotaTier, type Thresholds } from "@/accounts/usage"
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
