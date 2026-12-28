import { CircleAlertIcon } from "lucide-react"
import { TONES, useAttention } from "#web/attention/context"
import { countText, NEEDS_YOU } from "#web/attention/model"

export function OverviewButton() {
  const { total, overview, groups } = useAttention()
  if (!total) return null
  const title = `${NEEDS_YOU}: ${total}. ${groups.map(group => group.label).join(", ")}`
  return (
    <button type="button" title={title} aria-label={title} data-testid="needs-you-compact" onClick={() => overview()} className={`flex min-h-7 items-center justify-center gap-2 rounded-md px-2 text-xs hover:bg-accent focus-visible:ring-2 focus-visible:ring-ring pointer-coarse:min-h-11 ${TONES[groups[0]!.priority]}`}>
      <CircleAlertIcon className="size-4" /><span className="font-medium tabular-nums">{countText(total)}</span>
    </button>
  )
}
