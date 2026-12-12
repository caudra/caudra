import { useId } from "react"
import { RotateCcwIcon, ScanSearchIcon } from "lucide-react"

import { Notice } from "#web/components/surfaces/notice"
import { Button } from "#web/components/ui/button"
import { Label } from "#web/components/ui/label"
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "#web/components/ui/select"
import { BusyIcon } from "#web/memory/busy-icon"
import type { MemoryPlacement } from "@/headless/use-memory-placement"
import { CHECKOUT, CHOOSE_CHECKOUT, NO_CHECKOUT, PLACEMENT_BUSY, PLACEMENT_STATES, PLACEMENT_UP_TO_DATE, placementProgress, placementWaiting, RELOAD, START_REVIEW, STARTING, UNKNOWN_PROJECT } from "@/memory/text"

/** Where the collection's note placement review stands, under its header: its state and counts, polled while it waits
 * or runs, and a checkout picker only when several see the collection and none is the default. Only the state is
 * announced, so a poll that moves the counts stays quiet. */
export function PlacementStrip({ placement }: { placement: MemoryPlacement }) {
  const id = useId()
  const { status, review, failure } = placement
  if (failure) {
    return (
      <Notice tone="danger" role="alert" data-testid="placement-failed" action={<Button size="sm" variant="outline" onClick={placement.reload} className="pointer-coarse:min-h-11"><RotateCcwIcon />{RELOAD}</Button>}>
        {failure}
      </Notice>
    )
  }
  if (status === null || (review === null && !placement.choosing)) return null
  const checkout = placement.checkout === null ? null : (status.projects.find((project) => project.id === placement.checkout)?.label ?? UNKNOWN_PROJECT)
  const upToDate = review?.status === "completed" && status.up_to_date
  return (
    <div className="flex flex-col gap-2 rounded-lg border bg-card px-3 py-2 text-sm" data-testid="placement-progress" data-state={review?.status}>
      {review && (
        <div className="flex flex-col gap-0.5">
          <p role="status" className="font-medium">{upToDate ? PLACEMENT_UP_TO_DATE : PLACEMENT_STATES[review.status]}</p>
          <p className="text-muted-foreground">{placementProgress(review)}</p>
          {placement.busy && placement.active && <p className="text-muted-foreground">{PLACEMENT_BUSY}</p>}
          {review.status === "queued" && checkout && <p className="text-muted-foreground">{placementWaiting(checkout)}</p>}
        </div>
      )}
      {placement.choosing && (status.projects.length === 0 ? <p className="text-muted-foreground">{NO_CHECKOUT}</p> : (
        <div className="flex flex-col gap-2">
          <p className="text-muted-foreground">{CHOOSE_CHECKOUT}</p>
          <div className="flex flex-wrap items-end gap-2">
            <div className="flex min-w-48 flex-col gap-1">
              <Label htmlFor={id}>{CHECKOUT}</Label>
              <Select value={placement.checkout ?? ""} onValueChange={placement.choose}>
                <SelectTrigger id={id} className="pointer-coarse:min-h-11" data-testid="placement-checkout">
                  <SelectValue />
                </SelectTrigger>
                <SelectContent>
                  {status.projects.map((project) => <SelectItem key={project.id} value={project.id}>{project.label}</SelectItem>)}
                </SelectContent>
              </Select>
            </div>
            <Button size="sm" disabled={placement.checkout === null || placement.starting || placement.active} onClick={() => void placement.start()} className="pointer-coarse:min-h-11" data-testid="placement-start">
              <BusyIcon busy={placement.starting} icon={ScanSearchIcon} />{placement.starting ? STARTING : START_REVIEW}
            </Button>
          </div>
        </div>
      ))}
    </div>
  )
}
