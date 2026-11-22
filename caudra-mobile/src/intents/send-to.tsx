import { ActivityIndicator, Text } from "react-native"

import { sessionLabel, type ListedSession } from "@/sessions/api"
import { BottomSheet, SheetTitle } from "~/asks/controls"
import { SHARE_REFUSALS, sharedText } from "~/intents/shared-draft"
import { NEW_SESSION } from "~/sessions/new-session"
import { Button } from "~/ui/button"
import { icons } from "~/ui/icons"
import { ListRow } from "~/ui/list-row"
import { Notice } from "~/ui/notice"
import type { SharedContent } from "../../modules/intents"

export const SEND_TO = "Send to"
const CANCEL = "Cancel"
const RECENT = "Recent sessions"

/** Where shared content goes: a new session, or one already listed. */
export type ShareTarget = { kind: "new" } | { kind: "session"; session: ListedSession }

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
  const footer = busy ? <ActivityIndicator testID="share-busy" /> : <Button testID="share-cancel" tone="ghost" label={CANCEL} onPress={dismiss} />
  return (
    <BottomSheet testID="send-to" visible={shared !== null} onClose={() => { if (!busy) dismiss() }} header={<SheetTitle>{SEND_TO}</SheetTitle>} footer={footer}>
      {text !== "" && <Text testID="shared-text" numberOfLines={3} className="text-sm text-muted-foreground">{text}</Text>}
      {shared?.files.map((file) => <Text key={file.uri} numberOfLines={1} className="text-sm text-muted-foreground">{file.name}</Text>)}
      {shared?.refusal != null && <Notice testID="share-refusal" tone="warning" text={SHARE_REFUSALS[shared.refusal]} />}
      <ListRow testID="share-new-session" icon={icons.newSession} title={NEW_SESSION} chevron disabled={busy} onPress={() => pick({ kind: "new" })} />
      {sessions.length > 0 && <Text accessibilityRole="header" className="pt-2 text-sm font-medium text-muted-foreground">{RECENT}</Text>}
      {sessions.map((session) => (
        <ListRow key={session.id} testID={`share-session-${session.id}`} icon={icons.guide} title={sessionLabel(session, null)} chevron disabled={busy}
          onPress={() => pick({ kind: "session", session })} />
      ))}
    </BottomSheet>
  )
}
