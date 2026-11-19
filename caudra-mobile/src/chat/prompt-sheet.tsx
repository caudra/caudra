import { useContext, useState } from "react"
import { Text, View } from "react-native"

import { restoreText, UNREVERT_FEATURE } from "@/acp/controls"
import { brief } from "@/chat/budget"
import {
  canFork,
  EDIT_PROMPT,
  EDIT_PROMPT_TEXT,
  EDIT_PROMPT_TITLE,
  forkPoint,
  idle,
  PROMPT_ACTION_LABELS,
  RESTORE_LABEL,
  REVERT_LABEL,
  revertText,
  revertTitle,
  rowActions,
  rowAnchor,
  type RowAction,
} from "@/chat/row-actions"
import { lastPrompt, PROMPT_KEY } from "@/chat/turns"
import type { MessageItem } from "@/chat/types"
import { CANCEL_LABEL, RESTORE_MODES } from "@/controls/model"
import { useControl } from "@/headless/use-control"
import { controlsOf, sessionFeatures, StoreContext, useApp } from "@/store"
import type { RestoreMode } from "@/store/controls"
import { BottomSheet, Buttons, OptionRow, SaidLine, SheetButton } from "~/asks/controls"
import { nativeNotifier } from "~/servers/notifier"
import { COPY, copyText } from "~/ui/clipboard"
import { Icon } from "~/ui/icon"
import { icons } from "~/ui/icons"

export const PROMPT_ACTIONS = "Prompt actions"
export const NO_ACTIONS = "This prompt has no actions now."
const MENU_ACTIONS = ["edit", "retry", "forkBefore", "revert", "undo"] as const satisfies readonly RowAction[]
const ACTION_ICONS = { edit: icons.edit, retry: icons.retry, forkBefore: icons.fork, revert: icons.revert, undo: icons.retry }

type Step = "menu" | "edit" | "revert"
type MenuAction = (typeof MENU_ACTIONS)[number]

function inMenu(action: RowAction): action is MenuAction {
  return (MENU_ACTIONS as readonly RowAction[]).includes(action)
}

function ActionRow({ action, disabled, onPress }: { action: MenuAction; disabled: boolean; onPress: () => void }) {
  return (
    <SheetButton testID={`prompt-${action}`} icon={ACTION_ICONS[action]} label={PROMPT_ACTION_LABELS[action]} disabled={disabled} onPress={onPress} />
  )
}

/** What a person can do from one prompt: edit it, which rewinds the
 * conversation to before it; retry the last; fork before it; revert to
 * before it; and undo the last revert. Each shows only where the session
 * lists its feature and can take it now. */
export function PromptSheet({ sessionId, promptKey, onClose }: { sessionId: string; promptKey: string; onClose: () => void }) {
  const store = useContext(StoreContext)!
  const item = useApp((state) => state.sessions[sessionId]?.entities[promptKey]) as MessageItem | undefined
  const features = useApp((state) => sessionFeatures(state, sessionId))
  const ready = useApp((state) => idle(state, sessionId))
  const forkable = useApp((state) => canFork(state, sessionId, true))
  const last = useApp((state) => state.sessions[sessionId] !== undefined && lastPrompt(state.sessions[sessionId].turns) === promptKey)
  const pending = useApp((state) => controlsOf(state, sessionId).pendingRevert)
  const [step, setStep] = useState<Step>("menu")
  const [mode, setMode] = useState<RestoreMode>("both")
  const { said, pending: busy, run } = useControl()
  if (item?.type !== "message") return null
  const actions = rowActions(item, { features, ready, canFork: forkable, last, nested: false, pending }).filter(inMenu)
  const anchor = rowAnchor(item)
  const canUndo = features.includes(UNREVERT_FEATURE)
  const messageId = promptKey.slice(PROMPT_KEY.length)

  const edit = () =>
    void run(async () => {
      await store.getState().rewindPrompt(sessionId, messageId)
      onClose()
      return null
    })
  const retry = () =>
    void run(async () => {
      await store.getState().retryPrompt(sessionId)
      onClose()
      return null
    })
  const fork = () =>
    void run(async () => {
      const at = forkPoint(anchor, features)
      if (at === null) return null
      await store.getState().forkSession(sessionId, at)
      onClose()
      return null
    })
  const revert = () =>
    void run(async () => {
      if (anchor === null) return null
      const { revert: revertTo, unrevert } = store.getState()
      const status = await revertTo(sessionId, anchor, mode)
      const text = restoreText(status)
      if (status !== "applied" && status !== "rewound") return text
      if (canUndo) nativeNotifier.undo(text, async () => nativeNotifier.message(await unrevert(sessionId)))
      else nativeNotifier.message(text)
      onClose()
      return null
    })
  const undo = () => void run(() => store.getState().unrevert(sessionId))
  const copy = () => {
    onClose()
    void copyText(item.text)
  }

  const press: Record<MenuAction, () => void> = { edit: () => setStep("edit"), retry, forkBefore: fork, revert: () => setStep("revert"), undo }

  return (
    <BottomSheet testID="prompt-sheet" visible onClose={onClose}>
      <View className="flex-row items-center gap-2">
        <Icon icon={icons.edit} size="sm" className="text-muted-foreground" />
        <Text accessibilityRole="header" className="text-base font-semibold text-foreground">{PROMPT_ACTIONS}</Text>
      </View>
      <Text numberOfLines={3} className="text-sm text-muted-foreground">{brief(item.text)}</Text>
      {step === "menu" && (
        <View className="gap-2">
          {item.text !== "" && <SheetButton icon={icons.copy} label={COPY} disabled={busy} onPress={copy} />}
          {item.text === "" && actions.length === 0 && <Text className="text-sm text-muted-foreground">{NO_ACTIONS}</Text>}
          {actions.map((action) => <ActionRow key={action} action={action} disabled={busy} onPress={press[action]} />)}
        </View>
      )}
      {step === "edit" && (
        <View testID="prompt-edit-confirm" className="gap-2">
          <Text className="text-base font-medium text-foreground">{EDIT_PROMPT_TITLE}</Text>
          <Text className="text-sm text-muted-foreground">{EDIT_PROMPT_TEXT}</Text>
          <Buttons>
            <SheetButton label={CANCEL_LABEL} disabled={busy} onPress={() => setStep("menu")} />
            <SheetButton testID="prompt-edit-submit" label={EDIT_PROMPT} tone="primary" disabled={busy || !ready} onPress={edit} />
          </Buttons>
        </View>
      )}
      {step === "revert" && (
        <View testID="prompt-revert-confirm" className="gap-2">
          <Text className="text-base font-medium text-foreground">{revertTitle(true)}</Text>
          <Text className="text-sm text-muted-foreground">{revertText(true, canUndo)}</Text>
          <View accessibilityRole="radiogroup" accessibilityLabel={RESTORE_LABEL} className="gap-1">
            {(Object.keys(RESTORE_MODES) as RestoreMode[]).map((choice) => (
              <OptionRow key={choice} label={RESTORE_MODES[choice]} picked={choice === mode} many={false} onPress={() => setMode(choice)} />
            ))}
          </View>
          <Buttons>
            <SheetButton label={CANCEL_LABEL} disabled={busy} onPress={() => setStep("menu")} />
            <SheetButton testID="prompt-revert-submit" label={REVERT_LABEL} tone="primary" disabled={busy || !ready} onPress={revert} />
          </Buttons>
        </View>
      )}
      <SaidLine said={said} />
    </BottomSheet>
  )
}
