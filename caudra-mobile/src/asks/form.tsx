import { useState } from "react"
import { Text, TextInput, View } from "react-native"

import { DISMISS, SKIP, SUBMIT } from "@/chat/ask-words"
import { brief } from "@/chat/budget"
import { byField, draftsOf, fieldsOf, submission, withDraft, type Draft, type Drafts, type Field } from "@/chat/form"
import type { Ask } from "@/chat/types"
import type { Answer } from "@/headless/asks"
import { SheetContent, Buttons, ErrorText, OptionRow, SheetButton } from "~/asks/controls"
import { Switch } from "~/ui/switch"

const INPUT_CLASS = "min-h-11 rounded-md border border-border px-3 py-2 text-base text-foreground"
const REQUIRED_MARK = " *"
const NUMBER_KEYBOARD = "decimal-pad"
const INTEGER_KEYBOARD = "number-pad"

type FormAsk = Extract<Ask, { kind: "form" }>

function Control({ field, draft, onChange }: { field: Field; draft: Draft; onChange: (draft: Draft) => void }) {
  const { control } = field
  switch (control.kind) {
    case "boolean":
      return <Switch accessibilityLabel={field.title} value={draft === true} onValueChange={onChange} />
    case "choice":
    case "choices": {
      const many = control.kind === "choices"
      const picked = Array.isArray(draft) ? draft : []
      return control.options.map((option) => {
        const on = many ? picked.includes(option.const) : draft === option.const
        return (
          <OptionRow
            key={option.const}
            label={brief(option.title)}
            picked={on}
            many={many}
            onPress={() => onChange(many ? (on ? picked.filter((chosen) => chosen !== option.const) : [...picked, option.const]) : option.const)}
          />
        )
      })
    }
    case "number":
    case "text":
      return (
        <TextInput
          placeholderTextColorClassName="accent-muted-foreground"
          accessibilityLabel={field.title}
          keyboardType={control.kind === "number" ? (control.integer ? INTEGER_KEYBOARD : NUMBER_KEYBOARD) : undefined}
          value={typeof draft === "string" ? draft : ""}
          onChangeText={onChange}
          className={INPUT_CLASS}
        />
      )
  }
}

/** A form the agent or an MCP server asks the user to fill, sent back with
 * each value typed as its schema says once every field checks out. One that
 * stands in for a form too long to show can only be declined. */
export function FormCard({ ask, answer }: { ask: FormAsk; answer: Answer }) {
  const [fields] = useState(() => fieldsOf(ask.schema))
  const [drafts, setDrafts] = useState<Drafts>(() => draftsOf(fields))
  const [errors, setErrors] = useState(byField<string>)
  const submit = () => {
    const checked = submission(fields, drafts)
    if ("errors" in checked) setErrors(checked.errors)
    else answer(ask.requestId, { action: "accept", content: checked.content })
  }
  return (
    <SheetContent footer={
      <Buttons>
        {!ask.replaced && <SheetButton label={SUBMIT} tone="primary" onPress={submit} />}
        <SheetButton label={SKIP} onPress={() => answer(ask.requestId, { action: "decline" })} />
        <SheetButton label={DISMISS} onPress={() => answer(ask.requestId, { action: "cancel" })} />
      </Buttons>
    }>
      <Text selectable className="text-base font-semibold text-foreground">
        {ask.message}
      </Text>
      {fields.map((field) => (
        <View key={field.name} className="gap-1">
          <Text className="text-sm font-medium text-foreground">
            {brief(field.title)}
            {field.required && REQUIRED_MARK}
          </Text>
          <Control field={field} draft={drafts[field.name] ?? field.initial} onChange={(draft) => setDrafts((current) => withDraft(current, field.name, draft))} />
          {field.description && <Text className="text-xs text-muted-foreground">{field.description}</Text>}
          <ErrorText text={errors[field.name]} />
        </View>
      ))}
    </SheetContent>
  )
}
