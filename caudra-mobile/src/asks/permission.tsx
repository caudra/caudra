import { useMemo } from "react"
import { Text } from "react-native"

import { DISMISS } from "@/chat/ask-words"
import { brief } from "@/chat/budget"
import { commandOf } from "@/chat/tools/model"
import { rejects, shownOptions, UNTITLED_ASK, type Answer, type PermissionAsk } from "@/headless/asks"
import { Buttons, ErrorText, SheetButton } from "~/asks/controls"
import { CodeBlock } from "~/markdown/code-block"

const JSON_INDENT = 2

/** The call to allow: what it runs, else its whole input, and the options by
 * the agent's own names. One that stands in for a call too long to show can
 * only be rejected or dismissed. */
export function PermissionCard({ ask, answer }: { ask: PermissionAsk; answer: Answer }) {
  const { toolCall } = ask
  const command = commandOf(toolCall.rawInput)
  const input = useMemo(() => (toolCall.rawInput == null ? null : JSON.stringify(toolCall.rawInput, null, JSON_INDENT)), [toolCall.rawInput])
  const shown = command ?? input
  return (
    <>
      <Text className="text-base font-semibold text-foreground">{brief(toolCall.title || UNTITLED_ASK)}</Text>
      {shown !== null && <CodeBlock text={shown} />}
      <ErrorText text={ask.policyDenied} />
      <Buttons>
        {shownOptions(ask).map((option) => (
          <SheetButton
            key={option.optionId}
            testID={`permission-${option.kind}`}
            label={brief(option.name)}
            tone={rejects(option.kind) ? "outline" : "primary"}
            onPress={() => answer(ask.requestId, { outcome: { outcome: "selected", optionId: option.optionId } })}
          />
        ))}
        {ask.replaced && <SheetButton label={DISMISS} onPress={() => answer(ask.requestId, { outcome: { outcome: "cancelled" } })} />}
      </Buttons>
    </>
  )
}
