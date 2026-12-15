import { CopyIcon } from "lucide-react"
import { memo, useContext } from "react"

import { TranscriptContext, useTranscript } from "@/chat/transcript"
import { CountDetails } from "#web/chat/count-details"
import { COPY_SKIP } from "#web/chat/selection-markdown"
import { COPY_RESPONSE, sameFacts, TURN_DETAILS, turnDetails, turnFacts, turnReply, turnSummary, type TurnFacts } from "@/chat/turn/facts"
import { Button } from "#web/components/ui/button"
import { copy } from "#web/lib/clipboard"
import "#web/chat/turn/turn.css"

const TURN_USAGE = "turn-usage"

function Facts({ facts }: { facts: TurnFacts }) {
  const summary = turnSummary(facts)
  const details = turnDetails(facts)
  return (
    <span className="turn-facts">
      {details.length === 0 ? summary : (
        <CountDetails title={TURN_DETAILS} facts={details} testId="turn-facts" label={summary === null ? TURN_DETAILS : `${summary} · ${TURN_DETAILS}`}>
          {summary ?? TURN_DETAILS}
        </CountDetails>
      )}
    </span>
  )
}

export const TurnFooter = memo(function TurnFooter({ messageId }: { messageId: string }) {
  const promptKey = `user:${messageId}`
  const source = useContext(TranscriptContext)
  const facts = useTranscript((transcript) => turnFacts(transcript, promptKey), sameFacts)
  const hasReply = useTranscript((transcript) => transcript.turns.byId[transcript.turns.owner[promptKey]]?.items.some((key) => {
    const item = transcript.entities[key]
    return item?.type === "message" && item.role === "agent" && item.text !== ""
  }) ?? false)
  if (facts === null) return null
  return (
    <footer className="turn-footer" data-testid={facts.running ? undefined : TURN_USAGE} data-running={facts.running} {...{ [COPY_SKIP]: true }}>
      {!facts.running && <Facts facts={facts} />}
      {hasReply && <Button type="button" variant="ghost" size="icon-xs" className="turn-copy pointer-coarse:size-11" aria-label={COPY_RESPONSE} title={COPY_RESPONSE} onClick={() => void copy(turnReply(source.get(), promptKey), "Response", true)}><CopyIcon /></Button>}
    </footer>
  )
})
