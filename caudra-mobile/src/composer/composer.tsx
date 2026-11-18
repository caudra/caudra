import { Pressable, Text, TextInput, View } from "react-native"

import type { ChatSession, Readiness } from "@/chat/types"
import { draftRefusal, EMPTY_DRAFT, hasPrompt } from "@/composer/draft"
import { promptDefers } from "@/composer/lanes"
import { MENU_LABELS, NEXT_LABEL, SEND_DELIVERY, SEND_LABEL, SEND_TIPS, type SendAction } from "@/composer/send-keys"
import { unsentText } from "@/headless/composer"
import { controlsOf, useApp } from "@/store"
import { nativeNotifier } from "~/servers/notifier"

const PROMPT_PLACEHOLDER = "Ask Caudra"
const DEFER_PLACEHOLDER = "Add a follow-up. Next waits for this run, Guide joins it."
const STOP_LABEL = "Stop"
const MAX_INPUT_LINES_CLASS = "max-h-40"
const NO_QUEUE_LANE = "held"
/** Why the composer takes no text, by what keeps the session: the phone can neither take it over nor reopen it. */
export const LOCKED_TEXT: Partial<Record<Readiness, string>> = {
  held: "Open in another process. Close it there to continue here.",
  closed: "Closed. Reopen it in Caudra on the computer to go on.",
}

function ComposerButton({ label, hint, onPress, disabled, tone, testID }: { label: string; hint?: string; onPress: () => void; disabled: boolean; tone: "primary" | "outline"; testID: string }) {
  const primary = tone === "primary"
  return (
    <Pressable
      testID={testID}
      accessibilityRole="button"
      accessibilityLabel={label}
      accessibilityHint={hint}
      disabled={disabled}
      onPress={onPress}
      className={`min-h-11 justify-center rounded-md px-4 ${primary ? "bg-primary" : "border border-border"} ${disabled ? "opacity-50" : ""}`}
    >
      <Text className={`text-sm font-medium ${primary ? "text-primary-foreground" : "text-foreground"}`}>{label}</Text>
    </Pressable>
  )
}

/** The prompts that wait in the owner's queue, one line each. */
function Waiting({ sessionId }: { sessionId: string }) {
  const items = useApp((state) => controlsOf(state, sessionId).queue?.items)
  const waiting = items?.filter((item) => item.lane !== NO_QUEUE_LANE) ?? []
  if (waiting.length === 0) return null
  return (
    <View testID="queue" className="gap-0.5 px-1">
      {waiting.map((item) => (
        <Text key={item.id} numberOfLines={1} className="text-xs text-muted-foreground">
          {item.summary}
        </Text>
      ))}
    </View>
  )
}

/** The message box: Send while the session is idle; while a run goes on,
 * Send waits for it, Guide joins it before its next model request, and Stop
 * ends it. */
export function Composer({ session, ready }: { session: ChatSession; ready: boolean }) {
  const draft = useApp((state) => state.drafts[session.id] ?? EMPTY_DRAFT)
  const setDraft = useApp((state) => state.setDraft)
  const submitDraft = useApp((state) => state.submitDraft)
  const stop = useApp((state) => state.stop)
  const running = session.turn !== null
  const defers = useApp((state) => promptDefers(running, controlsOf(state, session.id).queue))
  const locked = LOCKED_TEXT[session.readiness] ?? null
  const sendable = ready && hasPrompt(draft)

  function send(action: SendAction) {
    const refusal = draftRefusal(draft)
    if (refusal) nativeNotifier.error(refusal)
    else if (!submitDraft(session.id, draft, SEND_DELIVERY[action])) nativeNotifier.error(unsentText(running, draft.text))
  }

  return (
    <View testID="composer" className="gap-2 border-t border-border bg-background px-3 py-2">
      <Waiting sessionId={session.id} />
      <TextInput
        placeholderTextColorClassName="accent-muted-foreground"
        testID="prompt"
        accessibilityLabel="Message"
        multiline
        editable={locked === null}
        value={draft.text}
        onChangeText={(text) => setDraft(session.id, { ...draft, text })}
        placeholder={locked ?? (defers ? DEFER_PLACEHOLDER : PROMPT_PLACEHOLDER)}
        className={`min-h-11 rounded-md border border-border px-3 py-2 text-base text-foreground ${MAX_INPUT_LINES_CLASS}`}
      />
      <View className="flex-row items-center justify-end gap-2">
        {running && locked === null && <ComposerButton testID="stop" label={STOP_LABEL} onPress={() => stop(session.id)} disabled={!ready} tone="outline" />}
        {defers && locked === null && (
          <ComposerButton testID="guide" label={MENU_LABELS.guide} hint={SEND_TIPS.guide} onPress={() => send("guide")} disabled={!sendable} tone="outline" />
        )}
        <ComposerButton
          testID="send"
          label={defers ? NEXT_LABEL : SEND_LABEL}
          hint={defers ? SEND_TIPS.next : undefined}
          onPress={() => send("next")}
          disabled={!sendable}
          tone="primary"
        />
      </View>
    </View>
  )
}
