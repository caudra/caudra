import { useContext, useId } from "react"
import { Link } from "@tanstack/react-router"
import { cn } from "cn"

import { COPY_SKIP } from "#web/chat/selection-markdown"
import { Notice } from "#web/components/surfaces/notice"
import { Button } from "#web/components/ui/button"
import { AllowDialog } from "#web/spaces/allow-dialog"
import { useKeptFocus } from "#web/spaces/use-kept-focus"
import { ServicesContext } from "@/chat/transcript"
import { SEND_AGAIN } from "@/hub-provider-accounts/text"
import type { AllowEdit } from "@/spaces/api"
import { allowancesOf, limitToOpen, type SpaceRefusal } from "@/spaces/model"
import { allowIn, allowWords, blockedBy, namedThing, ONLY_IN_PROJECTS_HERE, ONLY_READS_HERE, openNamed, spaceLabel } from "@/spaces/text"
import { spacesOn, useApp } from "@/store"

/** Leaves half of a wide card to its text. In a narrow one a long name takes a row of its own. */
const BUTTON = "max-w-full @md:max-w-[50cqw] pointer-coarse:min-h-11"
/** Gives a link the height that `timeline.css` gives the buttons of the chat. */
const LINK = cn(BUTTON, "min-h-8")

/** What a space refused in a chat, and the buttons that lift it. `text` is the error of the call, or of the turn when that
 * `ended`. A call shows its error itself, so the card under it only names what was blocked, where the refusal says that.
 * There is no button once the space is gone, nor in a chat on a machine with spaces of its own. While a hub manages this
 * machine, the card can open the limits and allow nothing. */
export default function RefusalCard({ refusal, text, ended = false }: { refusal: SpaceRefusal; text?: string; ended?: boolean }) {
  const id = useId()
  const asking = useApp((state) => state.limitQuestion !== null)
  const keepFocus = useKeptFocus(asking)
  const { node, sessionId = "", rootSessionId = sessionId } = useContext(ServicesContext)
  const view = useApp((state) => spacesOn(state, node ?? state.sessions[rootSessionId]?.node))
  const askAboutLimit = useApp((state) => state.askAboutLimit)
  const { space } = refusal.by
  const label = view ? spaceLabel(view, space.id) : undefined
  const answers = useApp((state) => state.limitAnswers)
  const allowed = view && allowancesOf(view, refusal)
  const offers = allowed ? allowed.allowances.map((allowance) => {
    const edit: AllowEdit = { kind: "allow", id: space.id, allowance }
    const words = allowWords(view, allowed.space, allowance)
    const written = answers[JSON.stringify(edit)]
    // A later change of the space, such as the undo, may have blocked it again.
    const said = written && allowed.space.revision <= written.revision && (written.change === null ? words.unchanged : words.saved)
    return { edit, words, said, name: allowIn(label ?? space.name, allowance) }
  }) : []
  const said = offers.find((offer) => offer.said)?.said || null
  const opens = limitToOpen(refusal)
  let told = text
  if (refusal.refusal === "not_read_only") told = ONLY_READS_HERE
  else if (refusal.refusal === "outside_projects") told = ONLY_IN_PROJECTS_HERE
  else if (!ended && ("item" in refusal || "call" in refusal)) told = namedThing(refusal)
  return (
    <div tabIndex={-1} className="@container my-1 rounded-lg" onFocus={keepFocus} data-ended={ended ? "error" : undefined} data-testid="refusal-card">
      <Notice
        id={id}
        tone={said === null ? "warning" : "info"}
        action={
          label !== undefined && said === null && (offers.length > 0 ? offers.map(({ edit, words, name }) => (
            <Button key={name} size="sm" variant="outline" className={BUTTON} title={name} aria-describedby={id} onClick={() => askAboutLimit({ edit, words })} data-testid="refusal-allow">
              <span className="truncate">{name}</span>
            </Button>
          )) : opens && (
            <Button asChild size="sm" variant="outline" className={LINK}>
              <Link to="/spaces/$space/limits" params={{ space: space.id }} search={opens} title={openNamed(label)} aria-describedby={id} data-testid="refusal-open" {...{ [COPY_SKIP]: true }}>
                <span className="truncate">{openNamed(label)}</span>
              </Link>
            </Button>
          ))
        }
      >
        <p className="font-medium">{blockedBy(label ?? space.name)}</p>
        {told !== undefined && <p className="whitespace-pre-wrap">{told}</p>}
        {said !== null && <p className="text-foreground" data-testid="refusal-allowed">{ended ? `${said} ${SEND_AGAIN}` : said}</p>}
      </Notice>
    </div>
  )
}

/** Asks before the thing that a card showed is allowed or blocked. It stands apart from the card, which leaves the page when
 * the chat scrolls on or somebody else answers it. */
export function LimitQuestion() {
  const question = useApp((state) => state.limitQuestion)
  const settle = useApp((state) => state.settleLimitQuestion)
  return question && <AllowDialog edit={question.edit} words={question.words} close={settle} />
}
