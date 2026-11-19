import { useContext, useState } from "react"
import { Text, TextInput } from "react-native"

import { draftRefusal, EMPTY_DRAFT, type Draft } from "@/composer/draft"
import { linesLabel, type ChipRange, type Paste } from "@/composer/pastes"
import { StoreContext } from "@/store"
import { BottomSheet, Buttons, SheetButton } from "~/asks/controls"
import { replaceChip, savePaste } from "~/composer/paste-edits"
import { nativeNotifier } from "~/servers/notifier"

export const PASTE_TITLE = "Edit pasted text"
export const DISCARD_QUESTION = "Discard your edits?"
const SAVE_LABEL = "Save"
const CANCEL_LABEL = "Cancel"
const INSERT_LABEL = "Insert as text"
const REMOVE_LABEL = "Remove"
const KEEP_LABEL = "Keep editing"
const DISCARD_LABEL = "Discard"
const MAX_EDITOR_HEIGHT_CLASS = "max-h-96"

/** The chip a paste editor edits: the label at `chip`'s range in `sessionId`'s draft. */
export interface PasteTarget {
  sessionId: string
  chip: ChipRange
}

/** Edits the paste behind `target`. Each action reads the draft as it stands
 * and changes it only while that label still sits at that range; closing
 * with edits asks before dropping them. */
export function PasteEditor({ target: { sessionId, chip }, paste, onClose }: { target: PasteTarget; paste: Paste; onClose: () => void }) {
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
            <SheetButton testID="paste-keep" label={KEEP_LABEL} tone="primary" onPress={() => setDiscarding(false)} />
            <SheetButton testID="paste-discard" label={DISCARD_LABEL} tone="destructive" onPress={onClose} />
          </Buttons>
        </>
      ) : (
        <Buttons>
          <SheetButton testID="paste-save" label={SAVE_LABEL} tone="primary" disabled={text.trim() === ""} onPress={() => (dirty ? apply((draft) => savePaste(draft, chip, text)) : onClose())} />
          <SheetButton testID="paste-cancel" label={CANCEL_LABEL} onPress={close} />
          <SheetButton testID="paste-insert" label={INSERT_LABEL} onPress={() => apply((draft) => replaceChip(draft, chip, text))} />
          <SheetButton testID="paste-remove" label={REMOVE_LABEL} tone="destructive" onPress={() => apply((draft) => replaceChip(draft, chip, ""))} />
        </Buttons>
      )}
    </BottomSheet>
  )
}
