import { memo, useContext, useState } from "react"
import { Pressable, Text, View } from "react-native"

import { TranscriptContext, useTranscript } from "@/chat/transcript"
import { COPY_RESPONSE, sameFacts, TURN_DETAILS, turnDetails, turnFacts, turnReply, turnSummary } from "@/chat/turn/facts"
import { PROMPT_KEY } from "@/chat/turns"
import { BottomSheet, SheetTitle } from "~/asks/controls"
import { FactList } from "~/chat/row-sheet"
import { copyText } from "~/ui/clipboard"
import { IconButton } from "~/ui/icon-button"
import { icons } from "~/ui/icons"

const FACT_CLASSES = "text-xs text-muted-foreground"

/** Under the turn the prompt `messageId` started: once it ended, how long it
 * ran, or who answered, with the rest of what it cost behind it, and the way
 * to copy what the agent answered in it. */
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
  return (
    <View testID={facts.running ? "turn-footer" : "turn-usage"} className="min-h-8 flex-row items-center justify-end gap-1">
      {!facts.running && (details.length === 0 ? (
        summary !== null && <Text className={FACT_CLASSES}>{summary}</Text>
      ) : (
        <Pressable testID="turn-facts" accessibilityRole="button" accessibilityLabel={summary === null ? TURN_DETAILS : `${summary} · ${TURN_DETAILS}`} onPress={() => setOpen(true)} className="min-h-11 justify-center px-1">
          <Text className={`${FACT_CLASSES} underline`}>{summary ?? TURN_DETAILS}</Text>
        </Pressable>
      ))}
      {hasReply && <IconButton testID="copy-response" icon={icons.copy} size="sm" label={COPY_RESPONSE} onPress={() => void copyText(turnReply(source.get(), promptKey))} />}
      {open && (
        <BottomSheet visible testID="turn-details" onClose={() => setOpen(false)} header={<SheetTitle>{TURN_DETAILS}</SheetTitle>}>
          <FactList facts={details} notes={[]} />
        </BottomSheet>
      )}
    </View>
  )
})
