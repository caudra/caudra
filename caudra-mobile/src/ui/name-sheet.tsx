import { useState } from "react"
import { Text, TextInput, View } from "react-native"

import { SAVE_LABEL } from "@/sessions/rename"
import { BottomSheet, SheetButton, SheetTitle } from "~/asks/controls"
import { icons } from "~/ui/icons"

const MAX_LABEL_LENGTH = 64

type Outcome = boolean | void | Promise<boolean | void>

type Props = {
  testID: string
  /** Prefixes the field's and buttons' test ids. */
  ids: string
  title: string
  detail: string
  field: string
  initial: string
  /** Closes the sheet unless it answers false. */
  onSave: (label: string) => Outcome
  reset?: { label: string; onReset: () => Outcome }
  /** Shown once a save or reset answered false. */
  error?: string | null
  onClose: () => void
}

/** A sheet that names something: Save takes the trimmed text, and `reset` goes back to the name it had before. */
export function NameSheet({ testID, ids, title, detail, field, initial, onSave, reset, error = null, onClose }: Props) {
  const [name, setName] = useState(initial)
  const [busy, setBusy] = useState(false)
  const [refused, setRefused] = useState(false)
  const text = name.trim()
  const saveable = !busy && text !== "" && text !== initial

  async function finish(outcome: Outcome) {
    setBusy(true)
    const done = await outcome
    setBusy(false)
    setRefused(done === false)
    if (done !== false) onClose()
  }

  return (
    <BottomSheet testID={testID} visible onClose={onClose} header={<SheetTitle icon={icons.rename}>{title}</SheetTitle>}>
      <View className="gap-3">
        <Text className="text-sm text-muted-foreground">{detail}</Text>
        <TextInput
          autoFocus
          testID={`${ids}-input`}
          placeholderTextColorClassName="accent-muted-foreground"
          accessibilityLabel={field}
          value={name}
          maxLength={MAX_LABEL_LENGTH}
          onChangeText={setName}
          onSubmitEditing={() => saveable && void finish(onSave(text))}
          className="min-h-11 rounded-md border border-border px-3 py-2 text-base text-foreground"
        />
        {refused && error && <Text accessibilityRole="alert" className="text-sm text-destructive">{error}</Text>}
        <View className="flex-row flex-wrap gap-2">
          <SheetButton testID={`${ids}-save`} tone="primary" label={SAVE_LABEL} disabled={!saveable} busy={busy} onPress={() => void finish(onSave(text))} />
          {reset && <SheetButton testID={`${ids}-reset`} label={reset.label} disabled={busy} onPress={() => void finish(reset.onReset())} />}
        </View>
      </View>
    </BottomSheet>
  )
}
