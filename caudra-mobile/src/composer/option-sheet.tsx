import type { SessionConfigOption } from "@agentclientprotocol/sdk"
import { useContext, useEffect, useState } from "react"
import { Text, TextInput, View } from "react-native"

import { LIVE_SWITCH_FEATURE } from "@/acp/controls"
import { EFFORT_OPTION, MODE_OPTION, MODEL_OPTION } from "@/acp/wire"
import { modelGroups } from "@/composer/catalog"
import { CHOOSE_MODEL, NO_MATCHING_MODELS, pendingMode, pendingModeText, SEARCH_MODELS, SETTINGS_NOTE, SWITCHED_TEXT } from "@/controls/model"
import { useControl } from "@/headless/use-control"
import { modelsOf, sessionFeatures, sessionNode, StoreContext, useApp } from "@/store"
import { BottomSheet, OptionRow, SaidLine } from "~/asks/controls"

export type SelectOption = Extract<SessionConfigOption, { type: "select" }>
type Choice = { value: string; name: string; detail?: string }
type ChoiceGroup = { heading: string | null; choices: Choice[] }

export const LIVE_NOTE = "A run is going on, so this also switches it before its next request."
const LIVE_OPTIONS = [MODEL_OPTION, EFFORT_OPTION]

function groupsOf(option: SelectOption): ChoiceGroup[] {
  return option.options.map((entry) =>
    "group" in entry ? { heading: entry.name, choices: entry.options } : { heading: null, choices: [entry] }
  )
}

/** The choices of one of the session's settings, the current one picked. A
 * pick applies to the next prompt and closes the sheet; while a run goes on, a
 * model or effort pick also switches the run where the session can. */
export function OptionSheet({ sessionId, option, running, onClose }: { sessionId: string; option: SelectOption; running: boolean; onClose: () => void }) {
  const store = useContext(StoreContext)!
  const model = option.id === MODEL_OPTION
  const node = useApp((state) => sessionNode(state, sessionId))
  const instance = useApp((state) => state.sessions[sessionId]?.instance)
  const catalog = useApp((state) => (model ? modelsOf(state, node, instance) : null))
  const live = useApp((state) => running && LIVE_OPTIONS.includes(option.id) && sessionFeatures(state, sessionId).includes(LIVE_SWITCH_FEATURE))
  const inForce = useApp((state) => state.sessions[sessionId]?.inForce ?? null)
  const waiting = option.id === MODE_OPTION ? pendingMode([option], inForce) : null
  const { said, pending, run } = useControl()
  const [search, setSearch] = useState("")

  useEffect(() => {
    if (model) void store.getState().refreshModels(node, instance)
  }, [model, store, node, instance])

  const groups: ChoiceGroup[] = catalog
    ? modelGroups(catalog, search).map((group) => ({
        heading: group.name,
        choices: group.models.map((entry) => ({ value: entry.id, name: entry.name, detail: `${entry.provider} · ${entry.contextWindow.toLocaleString()} context` })),
      }))
    : groupsOf(option)

  function pick(value: string) {
    void run(async () => {
      const { setOption, liveSwitch } = store.getState()
      const before = store.getState().chatError
      await setOption(sessionId, option.id, value)
      const refused = store.getState().chatError
      if (refused !== null && refused !== before) throw new Error(refused)
      if (!live) {
        onClose()
        return null
      }
      await liveSwitch(sessionId, model ? { model: value } : { thinking: value })
      return SWITCHED_TEXT
    })
  }

  return (
    <BottomSheet testID={`sheet-${option.id}`} visible onClose={onClose}>
      <Text accessibilityRole="header" className="text-base font-semibold text-foreground">{model ? CHOOSE_MODEL : option.name}</Text>
      <Text className="text-xs text-muted-foreground">{live ? LIVE_NOTE : SETTINGS_NOTE}</Text>
      {waiting && <Text testID="mode-waiting" className="text-xs text-muted-foreground">{pendingModeText(waiting)}</Text>}
      {catalog && (
        <TextInput
          placeholderTextColorClassName="accent-muted-foreground"
          accessibilityLabel={SEARCH_MODELS}
          placeholder={`${SEARCH_MODELS}…`}
          value={search}
          onChangeText={setSearch}
          className="min-h-11 rounded-md border border-border px-3 py-2 text-base text-foreground"
        />
      )}
      {groups.map((group, index) => (
        <View key={group.heading ?? index} accessibilityRole="radiogroup" className="gap-1">
          {group.heading && <Text className="text-xs font-medium text-muted-foreground">{group.heading}</Text>}
          {group.choices.map((choice) => (
            <OptionRow
              key={choice.value}
              label={choice.name}
              description={choice.detail}
              picked={choice.value === option.currentValue}
              many={false}
              disabled={pending}
              onPress={() => pick(choice.value)}
            />
          ))}
        </View>
      ))}
      {catalog && groups.length === 0 && <Text className="text-sm text-muted-foreground">{NO_MATCHING_MODELS}</Text>}
      <SaidLine said={said} />
    </BottomSheet>
  )
}
