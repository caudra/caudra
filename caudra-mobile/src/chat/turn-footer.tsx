import { memo, useContext, useState } from "react"
import { View } from "react-native"

import { TranscriptContext, useTranscript } from "@/chat/transcript"
import { COPY_RESPONSE, sameFacts, TURN_DETAILS, turnDetails, turnFacts, turnReply, turnSummary } from "@/chat/turn/facts"
import { PROMPT_KEY } from "@/chat/turns"
import { BottomSheet, SheetTitle } from "~/asks/controls"
import { FactList } from "~/chat/row-sheet"
import { copyText } from "~/ui/clipboard"
import { IconButton } from "~/ui/icon-button"
import { icons } from "~/ui/icons"

export const TurnFooter = memo(function TurnFooter({ messageId }: { messageId: string }) {
  const promptKey = `${PROMPT_KEY}${messageId}`
  const source = useContext(TranscriptContext)
  const facts = useTranscript((transcript) => turnFacts(transcript, promptKey), sameFacts)
  const hasReply = useTranscript((transcript) => transcript.turns.byId[transcript.turns.owner[promptKey]]?.items.some((key) => {
    const item = transcript.entities[key]
    return item?.type === "message" && item.role === "agent" && item.text !== ""
  }) ?? false)
  const [open, setOpen] = useState(false)
  if (facts === null) return null
  const summary = turnSummary(facts)
  const details = turnDetails(facts)
  const label = summary === null ? TURN_DETAILS : `${TURN_DETAILS} · ${summary}`
  const showFacts = !facts.running && (summary !== null || details.length > 0)
  if (!showFacts && !hasReply) return null
  return (
    <View testID={facts.running ? "turn-footer" : "turn-usage"} className="min-h-8 flex-row items-center justify-end gap-1">
      {showFacts && <IconButton testID="turn-facts" icon={icons.notice.info} size="sm" label={label} onPress={() => setOpen(true)} />}
      {hasReply && <IconButton testID="copy-response" icon={icons.copy} size="sm" label={COPY_RESPONSE} onPress={() => void copyText(turnReply(source.get(), promptKey))} />}
      {open && (
        <BottomSheet visible testID="turn-details" onClose={() => setOpen(false)} header={<SheetTitle>{label}</SheetTitle>}>
          <FactList facts={details} notes={[]} />
        </BottomSheet>
      )}
    </View>
  )
})
