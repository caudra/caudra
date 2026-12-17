import type { AvailableCommand } from "@agentclientprotocol/sdk"
import type { LucideIcon } from "lucide-react-native"
import { memo, useContext, useMemo, useRef, useState, type Ref } from "react"
import { Image, Pressable, ScrollView, Text, TextInput, View, type TextInputInstance } from "react-native"

import { PDF_FEATURE } from "@/acp/composer"
import { composerCommands, openSidePrompt, sidePrompt } from "@/btw/commands"
import { BTW_STILL_ANSWERING, btwRunning, EMPTY_THREAD } from "@/btw/reducer"
import { ASK } from "@/btw/words"
import { noteCount, REVIEW_PASSAGES } from "@/chat/review"
import type { ChatSession } from "@/chat/types"
import { draftRefusal, EMPTY_DRAFT, hasPrompt, type Attachment, type Draft } from "@/composer/draft"
import { inspectLabel, tokensLabel } from "@/composer/inspect"
import { EDIT_CANCEL, EDIT_GONE, EDIT_SAVE, EDIT_SEND, EDITING_QUEUED, editedEntry, promptDefers } from "@/composer/lanes"
import { chipRanges, editChipLabel, expandedText, linesLabel, type ChipRange, type TextRange } from "@/composer/pastes"
import { MENU_LABELS, NEXT_LABEL, SEND_DELIVERY, SEND_LABEL, SEND_TIPS, type SendAction } from "@/composer/send-keys"
import { completeDraft, type Suggestion } from "@/composer/suggestions"
import { featureNotice } from "@/connection/compatibility"
import { lockedText, unsentText } from "@/headless/composer"
import { useAttachmentTokens } from "@/headless/use-attachment-tokens"
import { useSuggestions } from "@/headless/use-suggestions"
import { errorMessage } from "@/lib/error-message"
import type { ListedSession } from "@/sessions/api"
import { controlsOf, sendRefusal, sendsLater, sessionFeatures, StoreContext, useApp } from "@/store"
import { InterruptedBanner } from "~/chat/interrupted-banner"
import { OpenSheet } from "~/chat/sheets"
import { AttachmentSheet, attachmentIcon } from "~/composer/attachment-sheet"
import { ClosedNote, HeldNote } from "~/composer/held-note"
import { HeldPrompts } from "~/composer/held-prompts"
import { holdsChip, previewLine, textChange } from "~/composer/paste-edits"
import { PasteEditor, type PasteTarget } from "~/composer/paste-editor"
import { PromptQueue } from "~/composer/queue"
import { PICK_SOURCES, pickAttachment, type PickSource } from "~/composer/pick-attachment"
import { ComposerToolbar } from "~/composer/toolbar"
import { nativeNotifier } from "~/servers/notifier"
import { ActionMenu } from "~/ui/action-menu"
import { Icon } from "~/ui/icon"
import { IconButton } from "~/ui/icon-button"
import { icons } from "~/ui/icons"

const PROMPT_PLACEHOLDER = "Ask Caudra"
const DEFER_PLACEHOLDER = "Guide this run or queue the next"
const STOP_LABEL = "Stop"
const MAX_INPUT_LINES_CLASS = "max-h-40"
const NO_COMMANDS: AvailableCommand[] = []
const NO_SESSIONS: ListedSession[] = []
const ATTACH = "Attach"
const CHIP_BODY = "min-h-11 shrink flex-row items-center gap-2 rounded-l-md pl-3"
const SOURCE_ICONS: Record<PickSource, LucideIcon> = { Camera: icons.camera, Photos: icons.photos, File: icons.file }

function PendingReview({ sessionId }: { sessionId: string }) {
  const open = useContext(OpenSheet)
  const count = useApp((state) => state.reviewNotes[sessionId]?.length ?? 0)
  if (!count) return null
  const label = noteCount(count, true)
  return <View className="flex-row">
    <IconButton testID="pending-review" icon={icons.note} label={`${REVIEW_PASSAGES}, ${label}`} chipLabel={label} onPress={() => open({ kind: "review", sessionId })} />
  </View>
}

const ChipLabel = memo(function ChipLabel({ sessionId, attachment }: { sessionId: string; attachment: Attachment }) {
  const tokens = useAttachmentTokens(sessionId, attachment)
  return <>
    {attachment.kind === "image" ? (
      <Image testID="attachment-preview" accessible={false} resizeMethod="resize" source={{ uri: `data:${attachment.mimeType};base64,${attachment.data}` }} className="size-9 rounded-md" />
    ) : <Icon icon={attachmentIcon(attachment)} size="sm" className="text-muted-foreground" />}
    <Text numberOfLines={1} ellipsizeMode="middle" className="shrink text-sm text-foreground">{attachment.name}</Text>
    {tokens !== null && <Text testID="attachment-tokens" className="shrink-0 text-xs text-muted-foreground">{tokensLabel(tokens)}</Text>}
  </>
})

export function ComposerButton({ label, icon, hint, onPress, disabled, tone, testID, iconOnly }: { label: string; icon: LucideIcon; hint?: string; onPress: () => void; disabled: boolean; tone: "primary" | "outline"; testID: string; iconOnly?: boolean }) {
  const primary = tone === "primary"
  const foreground = primary ? "text-primary-foreground" : "text-foreground"
  return (
    <Pressable
      testID={testID}
      accessibilityRole="button"
      accessibilityLabel={label}
      accessibilityHint={hint}
      accessibilityState={{ disabled }}
      disabled={disabled}
      onPress={onPress}
      className={`min-h-11 flex-row items-center justify-center gap-1.5 rounded-full ${iconOnly ? "w-11" : "max-w-full px-3"} ${primary ? "bg-primary" : "border border-border"} ${disabled ? "opacity-40" : "active:opacity-70"}`}
    >
      <Icon icon={icon} size={iconOnly ? undefined : "sm"} className={foreground} />
      {!iconOnly && <Text className={`shrink text-sm font-medium ${foreground}`}>{label}</Text>}
    </Pressable>
  )
}

/** The message box: Send while the session is idle; while a run goes on,
 * Send waits for it, Guide joins it before its next model request, and Stop
 * ends it. */
export function Composer({ session, ready, ref }: { session: ChatSession; ready: boolean; ref?: Ref<TextInputInstance> }) {
  const store = useContext(StoreContext)!
  const [cursor, setCursor] = useState<number | null>(null)
  const [selection, setSelection] = useState<{ start: number; end: number }>()
  const [reading, setReading] = useState(false)
  const [saving, setSaving] = useState(false)
  const [editing, setEditing] = useState<PasteTarget | null>(null)
  const [choosing, setChoosing] = useState(false)
  const [inspecting, setInspecting] = useState<string | null>(null)
  const selected = useRef<TextRange>(undefined)
  const lost = useRef("")
  const draft = useApp((state) => state.drafts[session.id] ?? EMPTY_DRAFT)
  /** The rendered draft a tap already sent or opened as a side question. A second tap before the
   * screen catches up finds it here and does nothing, rather than sending the prompt again, or the
   * attachments a side question left behind. */
  const actedOn = useRef<typeof draft | null>(null)
  const inspected = draft.attachments.find((item) => item.id === inspecting)
  const editedPaste = editing?.sessionId === session.id && holdsChip(draft, editing.chip) ? draft.pastes?.find((paste) => paste.id === editing.chip.id) : undefined
  const setDraft = useApp((state) => state.setDraft)
  const submitDraft = useApp((state) => state.submitDraft)
  const stop = useApp((state) => state.stop)
  const running = session.turn !== null
  const defers = useApp((state) => promptDefers(running, controlsOf(state, session.id).queue))
  const queueEdit = useApp((state) => controlsOf(state, session.id).queueEdit)
  const editGone = useApp((state) => {
    const { queue, queueEdit } = controlsOf(state, session.id)
    return queueEdit !== null && !(queue && editedEntry(queue.items, queueEdit))
  })
  const locked = lockedText(session.readiness)
  const later = useApp((state) => sendsLater(state, session.id))
  const features = useApp((state) => sessionFeatures(state, session.id))
  const aside = useMemo(() => sidePrompt(features, expandedText(draft).text), [features, draft])
  const sendable = (ready || (!aside && later)) && !reading && hasPrompt(draft)
  const steering = defers && !aside && locked === null && !queueEdit
  const listedCommands = useApp((state) => state.commands[session.id] ?? NO_COMMANDS)
  const commands = useMemo(() => composerCommands(features, listedCommands), [features, listedCommands])
  const listed = useApp((state) => state.listed ?? NO_SESSIONS)
  const pdfNotice = useApp((state) => featureNotice(sessionFeatures(state, session.id), PDF_FEATURE, "PDF attachments"))
  const { trigger, suggestions, filesError } = useSuggestions(session, draft.text, locked ? null : cursor, commands, listed)

  function openAside(prompt: NonNullable<typeof aside>) {
    const state = store.getState()
    if ((prompt.catchUp || prompt.text) && btwRunning(state.btwThreads[session.id] ?? EMPTY_THREAD)) {
      state.setBtwOpen(session.id)
      return nativeNotifier.error(BTW_STILL_ANSWERING)
    }
    actedOn.current = draft
    setDraft(session.id, { ...draft, text: "", pastes: [] })
    setCursor(null)
    setSelection(undefined)
    openSidePrompt(state, session.id, prompt)
  }

  function choose(item: Suggestion) {
    if (!trigger) return
    const next = completeDraft(draft, trigger, item, session.cwd)
    if (!next.draft) return nativeNotifier.error(next.error)
    const prompt = trigger.kind === "command" ? sidePrompt(features, expandedText(next.draft).text) : null
    if (prompt && ready && !queueEdit) return openAside(prompt)
    setDraft(session.id, next.draft)
    setCursor(null)
    setSelection({ start: next.cursor, end: next.cursor })
  }

  function remove(id: string) {
    const current = store.getState().drafts[session.id] ?? EMPTY_DRAFT
    setDraft(session.id, { ...current, attachments: current.attachments.filter((item) => item.id !== id) })
  }

  async function attach(source: PickSource) {
    setReading(true)
    try {
      const attachment = await pickAttachment(source, pdfNotice)
      if (!attachment) return
      const current = store.getState().drafts[session.id] ?? EMPTY_DRAFT
      const next = { ...current, attachments: [...current.attachments, attachment] }
      const refusal = draftRefusal(next)
      if (refusal) nativeNotifier.error(refusal)
      else setDraft(session.id, next)
    } catch (error) {
      nativeNotifier.error(error instanceof Error ? error.message : "Could not read the file.")
    } finally {
      setReading(false)
    }
  }

  async function save() {
    actedOn.current = draft
    setSaving(true)
    try {
      if (!await store.getState().saveQueueEdit(session.id)) actedOn.current = null
    } catch (error) {
      actedOn.current = null
      nativeNotifier.error(errorMessage(error))
    } finally {
      setSaving(false)
    }
  }

  function send(action: SendAction) {
    if (!sendable || saving || actedOn.current === draft) return
    if (queueEdit && !editGone) return ready && void save()
    if (!queueEdit && aside) return ready && openAside(aside)
    const refusal = sendRefusal(store.getState(), session.id, draft)
    if (refusal) return nativeNotifier.error(refusal)
    if (submitDraft(session.id, draft, SEND_DELIVERY[action])) {
      actedOn.current = draft
      if (queueEdit) store.getState().cancelQueueEdit(session.id)
    } else nativeNotifier.error(store.getState().outboxError ?? unsentText(running, draft.text))
  }

  return (
    <View testID="composer" className="gap-1 bg-background px-2 py-1">
      {session.readiness === "held" && session.blockedBy !== null && <HeldNote session={session} holder={session.blockedBy} />}
      {session.readiness === "closed" && session.closedFor !== null && <ClosedNote sessionId={session.id} worktree={session.closedFor} />}
      {session.interrupted !== null && <InterruptedBanner interrupted={session.interrupted} />}
      <HeldPrompts sessionId={session.id} />
      <PromptQueue sessionId={session.id} busy={saving || reading} />
      <PendingReview sessionId={session.id} />
      {queueEdit && <Text accessibilityLiveRegion="polite" className="text-xs text-muted-foreground">{editGone ? EDIT_GONE : EDITING_QUEUED}</Text>}
      {trigger && !saving && (
        <SuggestionList items={suggestions()} choose={choose} empty={filesError ?? (trigger.kind === "command" ? "No matching commands." : "No matching files or sessions.")} />
      )}
      <View testID="composer-editor" className="gap-1 rounded-3xl border border-border bg-background p-1">
        {draft.attachments.length > 0 && (
          <ScrollView horizontal keyboardShouldPersistTaps="handled" className="grow-0">
            {draft.attachments.map((item) => (
              <View key={item.id} testID="attachment-chip" className="mr-2 max-w-64 flex-row items-center rounded-xl bg-muted">
                {item.kind === "image" ? <View className={CHIP_BODY}><ChipLabel sessionId={session.id} attachment={item} /></View> : (
                  <Pressable accessibilityRole="button" accessibilityLabel={inspectLabel(item)} onPress={() => setInspecting(item.id)} className={`${CHIP_BODY} active:bg-accent`}>
                    <ChipLabel sessionId={session.id} attachment={item} />
                  </Pressable>
                )}
                <IconButton icon={icons.close} size="sm" label={`Remove ${item.name}`} disabled={locked !== null || saving} onPress={() => remove(item.id)} />
              </View>
            ))}
          </ScrollView>
        )}
        <PasteChips draft={draft} disabled={locked !== null || saving} open={(chip) => setEditing({ sessionId: session.id, chip })} />
        <View className="flex-row flex-wrap items-end">
          {locked === null && <IconButton testID="attach" icon={icons.attach} label={ATTACH} disabled={reading || saving} onPress={() => setChoosing(true)} />}
          <TextInput
            ref={ref}
            selection={selection}
            placeholderTextColorClassName="accent-muted-foreground"
            testID="prompt"
            accessibilityLabel="Message"
            multiline
            editable={locked === null && !saving}
            value={draft.text}
            onChangeText={(text) => {
              const change = textChange(draft, text, selected.current, lost.current)
              lost.current = change.lost
              setSelection(change.caret === null ? undefined : { start: change.caret, end: change.caret })
              setDraft(session.id, change.draft)
              setCursor(change.caret ?? text.length)
            }}
            onSelectionChange={({ nativeEvent: { selection } }) => {
              selected.current = selection
              setSelection(undefined)
              setCursor(selection.start === selection.end ? selection.end : null)
            }}
            onBlur={() => setCursor(null)}
            placeholder={locked ?? (defers ? DEFER_PLACEHOLDER : PROMPT_PLACEHOLDER)}
            className={`min-h-11 min-w-0 flex-1 px-2 py-2.5 text-base leading-6 text-foreground ${MAX_INPUT_LINES_CLASS}`}
          />
          {running && locked === null && <IconButton testID="stop" icon={icons.stop} label={STOP_LABEL} onPress={() => stop(session.id)} disabled={!ready} />}
          <View className={`flex-row flex-wrap items-center justify-end gap-2 ${steering || queueEdit ? "w-full" : ""}`}>
            {queueEdit ? <>
              <ComposerButton testID="queue-edit-cancel" icon={icons.deny} label={EDIT_CANCEL} disabled={saving || reading} tone="outline" onPress={() => store.getState().cancelQueueEdit(session.id)} />
              <ComposerButton testID="queue-edit-save" icon={editGone ? icons.send : icons.check} label={editGone ? EDIT_SEND : EDIT_SAVE} disabled={!ready || !sendable || saving} tone="primary" onPress={() => send("next")} />
            </> : <>
              {steering && (
                <ComposerButton testID="guide" icon={icons.guide} label={MENU_LABELS.guide} hint={SEND_TIPS.guide} onPress={() => send("guide")} disabled={!ready || !sendable} tone="outline" />
              )}
              <ComposerButton testID="send" iconOnly={!aside && !defers} icon={aside ? icons.question : defers ? icons.next : icons.send} label={aside ? ASK : defers ? NEXT_LABEL : SEND_LABEL}
                hint={!aside && defers ? SEND_TIPS.next : undefined} onPress={() => send("next")} disabled={!sendable} tone="primary" />
            </>}
          </View>
        </View>
        <ComposerToolbar session={session} ready={ready} settings={locked === null} />
      </View>
      {choosing && <ActionMenu title={ATTACH} testID="attach-menu" visible onClose={() => setChoosing(false)}
        actions={PICK_SOURCES.map((source) => ({ icon: SOURCE_ICONS[source], title: source, onPress: () => void attach(source) }))} />}
      {inspected && <AttachmentSheet key={inspected.id} sessionId={session.id} attachment={inspected} locked={locked !== null || saving} save={(attachment) => store.getState().updateAttachment(session.id, attachment)}
        remove={() => {
          remove(inspected.id)
          setInspecting(null)
        }} onClose={() => setInspecting(null)} />}
      {editing && editedPaste && <PasteEditor key={`${editing.sessionId}:${editing.chip.start}:${editing.chip.id}`} target={editing} paste={editedPaste} onClose={() => setEditing(null)} />}
    </View>
  )
}

/** One chip per pasted text the draft folds, each opening its editor. */
function PasteChips({ draft, disabled, open }: { draft: Draft; disabled: boolean; open: (chip: ChipRange) => void }) {
  const pastes = new Map(draft.pastes?.map((paste) => [paste.id, paste]))
  const chips = chipRanges(draft).flatMap((chip) => {
    const paste = pastes.get(chip.id)
    return paste ? [{ chip, preview: previewLine(paste.text), lines: linesLabel(paste.text), label: editChipLabel(paste.text) }] : []
  })
  if (chips.length === 0) return null
  return (
    <ScrollView horizontal keyboardShouldPersistTaps="handled" className="grow-0">
      {chips.map(({ chip, preview, lines, label }) => (
        <Pressable key={chip.start} testID={`paste-chip-${chip.id}`} accessibilityRole="button" accessibilityLabel={label} disabled={disabled}
          onPress={() => open(chip)} className="mr-2 min-h-11 max-w-64 flex-row items-center gap-2 rounded-md border border-border bg-muted px-3">
          <Text numberOfLines={1} className="shrink font-mono text-sm text-foreground">{preview}</Text>
          <Text className="text-xs text-muted-foreground">{lines}</Text>
        </Pressable>
      ))}
    </ScrollView>
  )
}

function SuggestionList({ items, empty, choose }: { items: Suggestion[]; empty: string; choose: (item: Suggestion) => void }) {
  return (
    <ScrollView keyboardShouldPersistTaps="handled" className="max-h-32 grow-0 rounded-md border border-border bg-background">
      {items.length === 0 && <Text className="px-3 py-2 text-sm text-muted-foreground">{empty}</Text>}
      {items.map((item) => (
        <Pressable key={`${item.detail}:${item.id}`} accessibilityRole="button" accessibilityLabel={item.label} accessibilityHint={item.detail}
          onPress={() => choose(item)} className="min-h-11 justify-center px-3 py-1">
          <Text numberOfLines={1} className="text-sm text-foreground">{item.label}</Text>
          <Text numberOfLines={1} className="text-xs text-muted-foreground">{item.detail}</Text>
        </Pressable>
      ))}
    </ScrollView>
  )
}
