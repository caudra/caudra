import { useState } from "react"

import { Notice } from "#web/components/surfaces/notice"
import { Button } from "#web/components/ui/button"
import { LimitDialog } from "#web/spaces/limit-dialog"
import { useKeptFocus } from "#web/spaces/use-kept-focus"
import type { SpacesView, SpaceView } from "@/spaces/api"
import { limitToUsed, noNewTool, REVIEW_LIMITS, spaceLabel } from "@/spaces/text"

/** Offers `tools` as the only ones of `space`, null for no offer. An offer that was read before the space limited its tools,
 * or before a hub took over, does not show. The dialog keeps the list it was opened with, and the card stays until the
 * dialog gives it back the focus. */
export function SuggestedLimits({ view, space, tools }: { view: SpacesView; space: SpaceView; tools: string[] | null }) {
  const [reviewed, setReviewed] = useState<string[] | null>(null)
  const keepFocus = useKeptFocus()
  const label = spaceLabel(view, space.id)!
  const offered = view.managed_by === null && space.limits.tools === undefined ? tools : null
  return (
    <>
      {(offered ?? reviewed) !== null && (
        <Notice tone="info" action={<Button size="sm" className="pointer-coarse:min-h-11" onFocus={keepFocus} onClick={() => setReviewed(offered)} data-testid="space-offer-review">{REVIEW_LIMITS}</Button>} data-testid="space-offer">
          <h3 className="text-sm font-medium text-foreground">{limitToUsed(label)}</h3>
          <p>{noNewTool(label)}</p>
        </Notice>
      )}
      {reviewed !== null && <LimitDialog view={view} space={space} part="tools" offer={reviewed} close={() => setReviewed(null)} />}
    </>
  )
}
