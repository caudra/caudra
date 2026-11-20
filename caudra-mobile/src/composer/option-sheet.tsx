import { useContext, useEffect, useState } from "react"
import { SectionList, Text, TextInput, View } from "react-native"

import { LIVE_SWITCH_FEATURE } from "@/acp/controls"
import { EFFORT_OPTION, MODE_OPTION, MODEL_OPTION } from "@/acp/wire"
import { modelGroups } from "@/composer/catalog"
import { CHOOSE_MODEL, modelDetail, NO_MATCHING_MODELS, pendingMode, pendingModeText, SEARCH_MODELS, SETTINGS_NOTE, SWITCH_NOW, SWITCHED_TEXT, type SelectOption } from "@/controls/model"
import { useControl } from "@/headless/use-control"
import { modelsOf, sessionFeatures, sessionNode, sessionWritable, StoreContext, useApp, type AppState } from "@/store"
import { OptionRow, SaidLine, SheetButton, SheetFooter, SheetFrame, SheetTitle } from "~/asks/controls"

type Choice = { value: string; name: string; detail?: string }
type ChoiceGroup = { heading: string | null; choices: Choice[] }

export const LIVE_NOTE = "A run is going on. Switch now to use the selected one from its next request."
export const PICKED_LIVE_TEXT = "Applies to the next prompt unless you switch now."
export const OPTION_UNAVAILABLE_TEXT = "The session is not ready, so the setting did not change."
export const SWITCH_UNAVAILABLE_TEXT = "The run ended or the session is not ready, so nothing switched."
const LIVE_OPTIONS = [MODEL_OPTION, EFFORT_OPTION]
const READY = "ready"

function groupsOf(option: SelectOption): ChoiceGroup[] {
  return option.options.map((entry) =>
    "group" in entry ? { heading: entry.name, choices: entry.options } : { heading: null, choices: [entry] }
  )
}

/** Whether the session's running turn can switch to option `id` now. */
function switchable(state: AppState, sessionId: string, id: string): boolean {
  const session = state.sessions[sessionId]
  return (
    LIVE_OPTIONS.includes(id) &&
    session?.readiness === READY &&
    session.turn !== null &&
    sessionWritable(state, sessionId) &&
    sessionFeatures(state, sessionId).includes(LIVE_SWITCH_FEATURE)
  )
}

/** The choices of one of the session's settings, the current one picked. A
 * pick applies to the next prompt once the session takes it, and closes the
 * sheet. While a run that can switch goes on, the sheet stays open, and Switch
 * now moves the run to the selected model or effort as well. */
export function OptionSheet({ sessionId, option, ready, onClose }: { sessionId: string; option: SelectOption; ready: boolean; onClose: () => void }) {
  const store = useContext(StoreContext)!
  const model = option.id === MODEL_OPTION
  const node = useApp((state) => sessionNode(state, sessionId))
  const instance = useApp((state) => state.sessions[sessionId]?.instance)
  const catalog = useApp((state) => (model ? modelsOf(state, node, instance) : null))
  const live = useApp((state) => switchable(state, sessionId, option.id))
  const inForce = useApp((state) => state.sessions[sessionId]?.inForce ?? null)
  const waiting = option.id === MODE_OPTION ? pendingMode([option], inForce) : null
  const { said, pending, run } = useControl()
  const [search, setSearch] = useState("")
  const [picked, setPicked] = useState<string | null>(null)
  const selected = picked ?? option.currentValue
  const disabled = !ready || pending

  useEffect(() => {
    if (model) void store.getState().refreshModels(node, instance)
  }, [model, store, node, instance])

  const groups: ChoiceGroup[] = catalog
    ? modelGroups(catalog, search).map((group) => ({
        heading: group.name,
        choices: group.models.map((entry) => ({ value: entry.id, name: entry.name, detail: modelDetail(entry) })),
      }))
    : groupsOf(option)

  function pick(value: string) {
    void run(async () => {
      const outcome = await store.getState().setOption(sessionId, option.id, value)
      switch (outcome.status) {
        case "ok":
          if (switchable(store.getState(), sessionId, option.id)) {
            setPicked(value)
            return PICKED_LIVE_TEXT
          }
          onClose()
          return null
        case "refused":
          throw new Error(outcome.reason)
        case "unavailable":
          throw new Error(OPTION_UNAVAILABLE_TEXT)
      }
    })
  }

  function switchNow() {
    void run(async () => {
      const state = store.getState()
      if (!switchable(state, sessionId, option.id)) throw new Error(SWITCH_UNAVAILABLE_TEXT)
      await state.liveSwitch(sessionId, model ? { model: selected } : { thinking: selected })
      return SWITCHED_TEXT
    })
  }

  return (
    <SheetFrame testID={`sheet-${option.id}`} visible onClose={onClose} header={<>
      <SheetTitle>{model ? CHOOSE_MODEL : option.name}</SheetTitle>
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
    </>}>
      <SectionList testID="option-choices" accessibilityRole="radiogroup" accessibilityLabel={model ? CHOOSE_MODEL : option.name}
        className="shrink" contentContainerClassName="px-4 py-2" keyboardShouldPersistTaps="handled" stickySectionHeadersEnabled
        sections={groups.map((group, index) => ({ key: String(index), heading: group.heading, data: group.choices }))}
        keyExtractor={(choice) => choice.value}
        ListHeaderComponent={<View className="gap-1 pb-2">
          <Text className="text-xs text-muted-foreground">{live ? LIVE_NOTE : SETTINGS_NOTE}</Text>
          {waiting && <Text testID="mode-waiting" className="text-xs text-muted-foreground">{pendingModeText(waiting)}</Text>}
        </View>}
        renderSectionHeader={({ section }) => section.heading ? <Text accessibilityRole="header" className="bg-background py-1 text-xs font-medium text-muted-foreground">{section.heading}</Text> : null}
        renderItem={({ item }) => <OptionRow label={item.name} description={item.detail} picked={item.value === selected} many={false} disabled={disabled} onPress={() => pick(item.value)} />}
        ListEmptyComponent={catalog ? <Text className="text-sm text-muted-foreground">{NO_MATCHING_MODELS}</Text> : undefined}
      />
      {(live || said) && <SheetFooter>
        {live && <SheetButton testID="switch-now" label={SWITCH_NOW} disabled={disabled} onPress={switchNow} />}
        <SaidLine said={said} />
      </SheetFooter>}
    </SheetFrame>
  )
}
