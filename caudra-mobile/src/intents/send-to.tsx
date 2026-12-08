import { useState } from "react"
import { ActivityIndicator, Text, TextInput } from "react-native"
import { useShallow } from "zustand/react/shallow"

import { candidatePlace, GROUP_LABELS, SEARCH_SESSIONS, TARGET_GROUPS, type Candidate, type Linked } from "@/sessions/send-to"
import type { Source } from "@/sessions/source"
import { useCandidates, usePickerRows } from "@/sessions/use-candidates"
import type { Visits } from "@/sessions/visits"
import { useApp } from "@/store"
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
/** Every share is one source, since another app's share names no source of its own: the session the
 * last share went to leads the next. */
export const SHARE_SOURCE: Source = { kind: "other", key: "share" }
const NO_VISITS: Visits = {}
const NOT_LINKED: readonly Linked[] = []

/** Where shared content goes: a new session, or one the server knows. */
export type ShareTarget = { kind: "new" } | { kind: "session"; session: Candidate }

function CandidateRow({ candidate, busy, pick }: { candidate: Candidate; busy: boolean; pick: (target: ShareTarget) => void }) {
  const { project, machine } = useApp(useShallow((state) => candidatePlace(state, candidate)))
  const meta = [...candidate.reasons, project, machine].filter((part) => part !== null).join(" · ")
  return <ListRow testID={`share-session-${candidate.id}`} icon={icons.guide} title={candidate.title} meta={meta} chevron disabled={busy}
    onPress={() => pick({ kind: "session", session: candidate })} />
}

/** The sessions a share can go to, by group as the web's picker lists them, and what a search finds beyond them. */
function ShareChoices({ busy, pick }: { busy: boolean; pick: (target: ShareTarget) => void }) {
  const [query, setQuery] = useState("")
  const candidates = useCandidates(SHARE_SOURCE, { routed: null, visits: NO_VISITS, linked: NOT_LINKED })
  const { rows, status } = usePickerRows(query, candidates)
  return <>
    <ListRow testID="share-new-session" icon={icons.newSession} title={NEW_SESSION} chevron disabled={busy} onPress={() => pick({ kind: "new" })} />
    <TextInput testID="share-search" accessibilityLabel={SEARCH_SESSIONS} placeholder={SEARCH_SESSIONS} value={query} onChangeText={setQuery}
      autoCapitalize="none" autoCorrect={false} returnKeyType="search" placeholderTextColorClassName="accent-muted-foreground"
      className="min-h-11 rounded-md border border-border px-3 py-2 text-base text-foreground" />
    {TARGET_GROUPS.map((group) => {
      const grouped = rows.filter((row) => row.group === group)
      if (grouped.length === 0) return null
      return [
        <Text key={group} accessibilityRole="header" className="pt-2 text-sm font-medium text-muted-foreground">{GROUP_LABELS[group]}</Text>,
        ...grouped.map((candidate) => <CandidateRow key={candidate.id} candidate={candidate} busy={busy} pick={pick} />),
      ]
    })}
    {status && <Text testID="share-search-status" accessibilityLiveRegion="polite" className="text-sm text-muted-foreground">{status}</Text>}
  </>
}

/** Asks where shared content goes, showing what it carries and what was left out. */
export function SendToSheet({
  shared,
  busy,
  pick,
  dismiss,
}: {
  shared: SharedContent | null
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
      {shared !== null && <ShareChoices key={shared.id} busy={busy} pick={pick} />}
    </BottomSheet>
  )
}
