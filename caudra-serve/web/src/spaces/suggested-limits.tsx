import { useState } from "react"

import { Notice } from "#web/components/surfaces/notice"
import { Button } from "#web/components/ui/button"
import { LimitDialog } from "#web/spaces/limit-dialog"
import type { SpacesView, SpaceView } from "@/spaces/api"
import { limitToUsed, noNewTool, REVIEW_LIMITS } from "@/spaces/text"

/** Offers `tools` as the only ones of `space`, null for no offer. The dialog keeps the list it was opened with. */
export function SuggestedLimits({ view, space, tools }: { view: SpacesView; space: SpaceView; tools: string[] | null }) {
  const [reviewed, setReviewed] = useState<string[] | null>(null)
  return (
    <>
      {tools !== null && (
        <Notice tone="info" action={<Button size="sm" className="pointer-coarse:min-h-11" onClick={() => setReviewed(tools)} data-testid="space-offer-review">{REVIEW_LIMITS}</Button>} data-testid="space-offer">
          <h3 className="text-sm font-medium text-foreground">{limitToUsed(space.name)}</h3>
          <p>{noNewTool(space.name)}</p>
        </Notice>
      )}
      {reviewed !== null && <LimitDialog view={view} space={space} part="tools" offer={reviewed} close={() => setReviewed(null)} />}
    </>
  )
}
