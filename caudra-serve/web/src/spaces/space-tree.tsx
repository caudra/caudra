import { PauseIcon } from "lucide-react"

import { StatusPill } from "#web/components/surfaces/status-pill"
import { Progress } from "#web/components/ui/progress"
import type { SpaceId, SpacesView } from "@/spaces/api"
import { countsBySpace, type SpaceCounts } from "@/spaces/model"
import { PAUSED, runningText, waitingText } from "@/spaces/text"
import { useApp } from "@/store"

const WHOLE = 1
const PERCENT = 100
/** The share of a budget from which its bar warns that little is left. */
export const NEARLY_SPENT = 0.8

/** What runs and what waits in each space, following the sessions as they change. */
export function useSpaceCounts(view: SpacesView): Record<SpaceId, SpaceCounts> {
  return JSON.parse(useApp((state) => JSON.stringify(countsBySpace(view, state)))) as Record<SpaceId, SpaceCounts>
}

export function CountPills({ counts: { running, waiting } }: { counts: SpaceCounts }) {
  return (
    <>
      {running > 0 && <StatusPill size="sm" tone="busy" live label={runningText(running)} data-testid="space-running" />}
      {waiting > 0 && <StatusPill size="sm" tone="warn" label={waitingText(waiting)} data-testid="space-waiting" />}
    </>
  )
}

/** Says that a space is paused, over several lines when the name of the space that pauses it is long. */
export const PausedPill = ({ label = PAUSED }: { label?: string }) => <StatusPill size="sm" icon={PauseIcon} label={label} className="h-auto shrink border-border whitespace-normal wrap-anywhere [&>svg]:shrink-0" data-testid="space-paused" />

/** How much of its budget a space spent, as a thin bar. The words beside it say the same. */
export function SpentBar({ share }: { share: number }) {
  return (
    <Progress
      aria-hidden
      value={Math.min(share, WHOLE) * PERCENT}
      className="w-24 bg-foreground/10"
      indicatorClassName={share >= WHOLE ? "bg-destructive" : share >= NEARLY_SPENT ? "bg-amber-500" : undefined}
    />
  )
}
