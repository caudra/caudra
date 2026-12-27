import { useEffect } from "react"
import { Link } from "@tanstack/react-router"

import { Button } from "#web/components/ui/button"
import { SPACES_PAGE } from "#web/spaces/search"
import { askingSpace } from "@/spaces/model"
import { noNewTool, NOT_NOW, REVIEW_LIMITS, spaceLabel } from "@/spaces/text"
import { useApp } from "@/store"

/** Gives the focus to the question around `element`, so a digit answers it. The question can take the focus only this once.
 * Otherwise a click on its text would focus it too, and the next digit typed would answer it by mistake. */
function focusQuestion(element: HTMLElement) {
  const question = element.closest<HTMLElement>("[data-shown]")!
  question.tabIndex = -1
  question.focus({ preventScroll: true })
  question.addEventListener("blur", () => question.removeAttribute("tabindex"), { once: true })
}

/** Tells a chat that asks before each tool that its space could be limited to the tools it used, until the user puts that
 * off. */
export function LimitsHint({ sessionId }: { sessionId: string }) {
  const view = useApp((state) => state.spaces)
  const space = useApp((state) => askingSpace(state, sessionId))
  const offers = useApp((state) => state.spaceOffers)
  const ask = useApp((state) => state.askSpaceOffer)
  const putOff = useApp((state) => state.putOffSpaceOffer)
  const id = space === null ? null : space.id
  useEffect(() => { if (id !== null) void ask(sessionId, id) }, [ask, sessionId, id])
  if (view === null || space === null || !offers[space.id]) return null
  return (
    <p className="mt-1.5 flex flex-wrap items-center gap-x-4 text-xs text-muted-foreground" data-testid="limits-hint">
      <span className="min-w-0 wrap-anywhere">{noNewTool(spaceLabel(view, space.id)!)}</span>
      <Button asChild variant="link" size="xs" className="px-0 pointer-coarse:min-h-11"><Link to={SPACES_PAGE} search={{ space: space.id, tab: "activity" }}>{REVIEW_LIMITS}</Link></Button>
      <Button type="button" variant="link" size="xs" className="px-0 pointer-coarse:min-h-11" onClick={({ currentTarget }) => { focusQuestion(currentTarget); putOff(space.id) }}>{NOT_NOW}</Button>
    </p>
  )
}
