import { useEffect } from "react"
import { Link } from "@tanstack/react-router"

import { Button } from "#web/components/ui/button"
import { SPACES_PAGE } from "#web/spaces/search"
import { askingSpace } from "@/spaces/model"
import { noNewTool, NOT_NOW, REVIEW_LIMITS } from "@/spaces/text"
import { useApp } from "@/store"

/** Tells a chat that asks before each tool that its space could be limited to the tools it used, until the user puts that
 * off. */
export function LimitsHint({ sessionId }: { sessionId: string }) {
  const space = useApp((state) => askingSpace(state, sessionId))
  const offers = useApp((state) => state.spaceOffers)
  const ask = useApp((state) => state.askSpaceOffer)
  const putOff = useApp((state) => state.putOffSpaceOffer)
  const id = space === null ? null : space.id
  useEffect(() => { if (id !== null) void ask(sessionId, id) }, [ask, sessionId, id])
  if (space === null || !offers[space.id]) return null
  return (
    <p className="mt-1.5 flex flex-wrap items-center gap-x-4 text-xs text-muted-foreground" data-testid="limits-hint">
      <span className="min-w-0 wrap-anywhere">{noNewTool(space.name)}</span>
      <Button asChild variant="link" size="xs" className="px-0 pointer-coarse:min-h-11"><Link to={SPACES_PAGE} search={{ space: space.id, tab: "activity" }}>{REVIEW_LIMITS}</Link></Button>
      <Button type="button" variant="link" size="xs" className="px-0 pointer-coarse:min-h-11" onClick={() => putOff(space.id)}>{NOT_NOW}</Button>
    </p>
  )
}
