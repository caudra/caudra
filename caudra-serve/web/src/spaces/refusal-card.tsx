import { useContext, useId } from "react"
import { Link } from "@tanstack/react-router"
import { cn } from "cn"

import { Notice } from "#web/components/surfaces/notice"
import { Button } from "#web/components/ui/button"
import { AllowDialog, SPACE_BUTTON } from "#web/spaces/allow-dialog"
import { SPACES_PAGE } from "#web/spaces/search"
import { useKeptFocus } from "#web/spaces/use-kept-focus"
import { ServicesContext } from "@/chat/transcript"
import { SEND_AGAIN } from "@/hub-provider-accounts/text"
import type { AllowEdit } from "@/spaces/api"
import { allowanceOf, limitToOpen, spaceOf, type SpaceRefusal } from "@/spaces/model"
import { allowIn, allowWords, blockedBy, openNamed, thingText } from "@/spaces/text"
import { followsSpaces, useApp } from "@/store"

/** Gives a link the height that `timeline.css` gives the buttons of the chat, and their centered text. */
const OPEN_LINK = cn(SPACE_BUTTON, "min-h-8 text-center")

/** What a space refused in a chat, and the button that lifts it. `text` is the error of the call, or of the turn when that
 * `ended`. There is no button once the space is gone, nor in a chat on a machine with spaces of its own. While a hub
 * manages this machine, the card can open the limits and allow nothing. */
export default function RefusalCard({ refusal, text, ended = false }: { refusal: SpaceRefusal; text?: string; ended?: boolean }) {
  const id = useId()
  const keepFocus = useKeptFocus()
  const { sessionId = "", rootSessionId = sessionId } = useContext(ServicesContext)
  const view = useApp((state) => {
    const session = state.sessions[rootSessionId]
    return session && followsSpaces(state, session.node) ? state.spaces : null
  })
  const askToAllow = useApp((state) => state.askToAllow)
  const space = view ? spaceOf(view, refusal.by.space.id) : undefined
  const allowed = view && allowanceOf(view, refusal)
  const edit: AllowEdit | null = allowed && { kind: "allow", id: allowed.space.id, allowance: allowed.allowance }
  const written = useApp((state) => state.allowed[JSON.stringify(edit)])
  const words = allowed && allowWords(allowed.space, allowed.allowance)
  // A later change of the space, such as the undo, may have blocked it again.
  const said = words && written && allowed.space.revision <= written.revision ? (written.change === null ? words.unchanged : words.saved) : null
  const opens = limitToOpen(refusal)
  return (
    <div tabIndex={-1} className="my-1 rounded-lg" onFocus={keepFocus} data-testid="refusal-card">
      <Notice
        id={id}
        tone={said === null ? "warning" : "info"}
        action={
          space && said === null && (edit ? (
            <Button size="sm" variant="outline" className={SPACE_BUTTON} aria-describedby={id} onClick={() => askToAllow(edit)} data-testid="refusal-allow">{allowIn(space.name)}</Button>
          ) : opens && (
            <Button asChild size="sm" variant="outline" className={OPEN_LINK}><Link to={SPACES_PAGE} search={{ space: space.id, ...opens }} aria-describedby={id} data-testid="refusal-open">{openNamed(space.name)}</Link></Button>
          ))
        }
      >
        <p className="font-medium">{blockedBy(space?.name ?? refusal.by.space.name)}</p>
        {text !== undefined ? <p className="whitespace-pre-wrap">{text}</p> : ("item" in refusal || "call" in refusal) && <p className="font-mono">{thingText(refusal)}</p>}
        {said !== null && <p className="text-foreground" data-testid="refusal-allowed">{ended ? `${said} ${SEND_AGAIN}` : said}</p>}
      </Notice>
    </div>
  )
}

/** Asks before the thing that a card showed is allowed. It stands apart from the card, which leaves the page when the chat
 * scrolls on. */
export function AllowRefused() {
  const edit = useApp((state) => state.allowing)
  const space = useApp((state) => (edit && state.spaces ? spaceOf(state.spaces, edit.id) : undefined))
  const settle = useApp((state) => state.settleAllowing)
  return edit && space ? <AllowDialog edit={edit} words={allowWords(space, edit.allowance)} close={settle} /> : null
}
