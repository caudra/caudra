import { useContext, useState } from "react"
import { Text, TextInput } from "react-native"

import { draftRefusal, EMPTY_DRAFT, type Draft } from "@/composer/draft"
import type { Paste } from "@/composer/pastes"
import { StoreContext } from "@/store"
import { BottomSheet, Buttons, SheetButton } from "~/asks/controls"
import { linesLabel, replaceChip, savePaste } from "~/composer/paste-edits"
import { nativeNotifier } from "~/servers/notifier"

export const PASTE_TITLE = "Pasted text"
export const DISCARD_QUESTION = "Discard your edits?"
const MAX_EDITOR_HEIGHT_CLASS = "max-h-96"

/** Edits the paste behind one chip of `sessionId`'s draft. Each action reads
 * the draft as it stands, and closing with edits asks before dropping them. */
export function PasteEditor({ sessionId, paste, onClose }: { sessionId: string; paste: Paste; onClose: () => void }) {
  const store = useContext(StoreContext)!
  const [text, setText] = useState(paste.text)
  const [discarding, setDiscarding] = useState(false)
  const dirty = text !== paste.text

  function apply(change: (draft: Draft) => Draft | null) {
    const next = change(store.getState().drafts[sessionId] ?? EMPTY_DRAFT)
    const refusal = next && draftRefusal(next)
    if (refusal) return nativeNotifier.error(refusal)
    if (next) store.getState().setDraft(sessionId, next)
    onClose()
  }

  function close() {
    if (dirty) setDiscarding(true)
    else onClose()
  }

  return (
    <BottomSheet visible onClose={close} testID="paste-editor">
      <Text className="text-base font-medium text-foreground">{PASTE_TITLE}</Text>
      <Text className="text-xs text-muted-foreground">{linesLabel(text)}</Text>
      <TextInput
        testID="paste-text"
        accessibilityLabel={PASTE_TITLE}
        multiline
        autoCorrect={false}
        autoCapitalize="none"
        value={text}
        onChangeText={setText}
        className={`min-h-40 rounded-md border border-border px-3 py-2 font-mono text-sm text-foreground ${MAX_EDITOR_HEIGHT_CLASS}`}
      />
      {discarding ? (
        <>
          <Text accessibilityRole="alert" className="text-sm text-foreground">{DISCARD_QUESTION}</Text>
          <Buttons>
            <SheetButton testID="paste-keep" label="Keep editing" tone="primary" onPress={() => setDiscarding(false)} />
            <SheetButton testID="paste-discard" label="Discard" tone="destructive" onPress={onClose} />
          </Buttons>
        </>
      ) : (
        <Buttons>
          <SheetButton testID="paste-save" label="Save" tone="primary" disabled={text.trim() === ""} onPress={() => (dirty ? apply((draft) => savePaste(draft, paste.id, text)) : onClose())} />
          <SheetButton testID="paste-cancel" label="Cancel" onPress={close} />
          <SheetButton testID="paste-insert" label="Insert as text" onPress={() => apply((draft) => replaceChip(draft, paste.id, text))} />
          <SheetButton testID="paste-remove" label="Remove" tone="destructive" onPress={() => apply((draft) => replaceChip(draft, paste.id, ""))} />
        </Buttons>
      )}
    </BottomSheet>
  )
}
