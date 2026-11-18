import { ActivityIndicator, Modal, Pressable, ScrollView, Text, View } from "react-native"

import { sessionLabel, type ListedSession } from "@/sessions/api"
import { SHARE_REFUSALS, sharedText } from "~/intents/shared-draft"
import { NEW_SESSION } from "~/sessions/new-session"
import type { SharedContent } from "../../modules/intents"

export const SEND_TO = "Send to"
const CANCEL = "Cancel"
const RECENT = "Recent sessions"

/** Where shared content goes: a new session, or one already listed. */
export type ShareTarget = { kind: "new" } | { kind: "session"; session: ListedSession }

function Target({ id, label, onPress, disabled }: { id: string; label: string; onPress: () => void; disabled: boolean }) {
  return (
    <Pressable testID={id} accessibilityRole="button" disabled={disabled} onPress={onPress} className="min-h-11 justify-center rounded-md border border-border px-3 py-2 active:bg-accent">
      <Text numberOfLines={1} className="text-foreground">
        {label}
      </Text>
    </Pressable>
  )
}

/** Asks where shared content goes, showing what it carries and what was left out. */
export function SendToSheet({
  shared,
  sessions,
  busy,
  pick,
  dismiss,
}: {
  shared: SharedContent | null
  sessions: ListedSession[]
  busy: boolean
  pick: (target: ShareTarget) => void
  dismiss: () => void
}) {
  const text = shared === null ? "" : sharedText(shared)
  return (
    <Modal visible={shared !== null} transparent animationType="slide" onRequestClose={() => { if (!busy) dismiss() }}>
      <View className="flex-1 justify-end bg-background/80">
        <View testID="send-to" className="max-h-[80%] gap-3 rounded-t-xl border border-border bg-background p-4">
          <Text className="text-xl font-semibold text-foreground">{SEND_TO}</Text>
          {text !== "" && (
            <Text testID="shared-text" numberOfLines={3} className="text-sm text-muted-foreground">
              {text}
            </Text>
          )}
          {shared?.files.map((file) => (
            <Text key={file.uri} numberOfLines={1} className="text-sm text-muted-foreground">
              {file.name}
            </Text>
          ))}
          {shared?.refusal != null && (
            <Text testID="share-refusal" className="text-sm text-destructive">
              {SHARE_REFUSALS[shared.refusal]}
            </Text>
          )}
          <ScrollView contentContainerClassName="gap-2" keyboardShouldPersistTaps="handled">
            <Target id="share-new-session" label={NEW_SESSION} disabled={busy} onPress={() => pick({ kind: "new" })} />
            {sessions.length > 0 && <Text className="pt-2 text-sm font-medium text-muted-foreground">{RECENT}</Text>}
            {sessions.map((session) => (
              <Target key={session.id} id={`share-session-${session.id}`} label={sessionLabel(session, null)} disabled={busy} onPress={() => pick({ kind: "session", session })} />
            ))}
          </ScrollView>
          {busy ? (
            <ActivityIndicator testID="share-busy" />
          ) : (
            <Pressable testID="share-cancel" accessibilityRole="button" onPress={dismiss} className="min-h-11 justify-center">
              <Text className="text-center text-muted-foreground">{CANCEL}</Text>
            </Pressable>
          )}
        </View>
      </View>
    </Modal>
  )
}
