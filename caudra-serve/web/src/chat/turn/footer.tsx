import { InfoIcon } from "lucide-react"
import { memo, type ReactNode } from "react"

import { TurnChanges, useTurnChanges } from "#web/changes/turn-changes"
import { useTranscript } from "@/chat/transcript"
import { CountDetails } from "#web/chat/count-details"
import { COPY_SKIP } from "#web/chat/selection-markdown"
import { sameFacts, TURN_DETAILS, turnDetails, turnFacts, turnSummary, type TurnFacts } from "@/chat/turn/facts"
import "#web/chat/turn/turn.css"

const TURN_USAGE = "turn-usage"

function Facts({ facts, children }: { facts: TurnFacts; children: ReactNode }) {
  const summary = turnSummary(facts)
  const details = turnDetails(facts)
  if (summary === null && details.length === 0 && !children) return null
  const label = summary === null ? TURN_DETAILS : `${TURN_DETAILS} · ${summary}`
  return (
    <CountDetails className="turn-action flex size-6 items-center justify-center rounded-md hover:bg-accent pointer-coarse:size-11" title={label} facts={details} testId="turn-facts" label={label} additional={children}>
      <InfoIcon aria-hidden className="size-3.5" />
    </CountDetails>
  )
}

export const TurnFooter = memo(function TurnFooter({ sessionId, messageId }: { sessionId?: string; messageId: string }) {
  const promptKey = `user:${messageId}`
  const { ref, changes } = useTurnChanges(sessionId, messageId)
  const facts = useTranscript((transcript) => turnFacts(transcript, promptKey), sameFacts)
  if (facts === null) return null
  return (
    <footer ref={ref} className="turn-footer" data-testid={facts.running ? undefined : TURN_USAGE} data-running={facts.running} {...{ [COPY_SKIP]: true }}>
      {!facts.running && (
        <Facts facts={facts}>
          {sessionId !== undefined && changes && <TurnChanges sessionId={sessionId} turn={changes} />}
        </Facts>
      )}
    </footer>
  )
})
