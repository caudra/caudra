import { useContext, useRef, useState } from "react"
import { Pressable, Text, View } from "react-native"

import type { OwnerQueueItem } from "@/acp/controls"
import { actionLabel, DISMISS_LABEL, laneMove, MOVES_WAIT_TEXT, queueAbilities, queueActions, queuedText, rowMeta, ROW_MENU_LABEL, sectionHeading, traySections, TRAY_LABEL, waitingCount, type QueueAction, type QueueMove } from "@/composer/lanes"
import { selectedMode } from "@/controls/model"
import { errorMessage } from "@/lib/error-message"
import { chatOpenFor, controlsOf, movesFull, noticeOf, sessionFeatures, shownQueue, StoreContext, useApp } from "@/store"
import { Buttons, SheetButton } from "~/asks/controls"
import { nativeNotifier } from "~/servers/notifier"
import { Icon } from "~/ui/icon"
import { IconButton } from "~/ui/icon-button"
import { icons } from "~/ui/icons"

const NO_ITEMS: readonly OwnerQueueItem[] = []
const ACTION_ICONS: Partial<Record<QueueAction, typeof icons.guide>> = { send: icons.send, edit: icons.edit, guide: icons.guide, next: icons.queue, delete: icons.deny }

/** The prompts that wait in the owner's queue, folded to their count until
 * opened, and open while one of them is being edited. By lane: Guide joins
 * the run before its next model request, Up next waits for it to end. Each
 * moves between lanes, up or down its lane, or out of the queue. Why the
 * owner refused a change stays until dismissed, even once no prompt waits. */
export function PromptQueue({ sessionId, busy = false }: { sessionId: string; busy?: boolean }) {
  const store = useContext(StoreContext)!
  const items = useApp((state) => shownQueue(controlsOf(state, sessionId))?.items ?? NO_ITEMS)
  const notice = useApp((state) => controlsOf(state, sessionId).queueNotice)
  const editing = useApp((state) => controlsOf(state, sessionId).queueEdit?.id)
  const ready = useApp((state) => chatOpenFor(state, sessionId) && state.sessions[sessionId]?.readiness === "ready")
  const features = useApp((state) => sessionFeatures(state, sessionId))
  const selected = useApp((state) => selectedMode(state.sessions[sessionId]?.configOptions ?? []))
  const inForce = useApp((state) => state.sessions[sessionId]?.inForce ?? null)
  const abilities = queueAbilities(features)
  const mode = { selected, inForce }
  const [menu, setMenu] = useState<number | null>(null)
  const [open, setOpen] = useState(false)
  const pending = useRef(new Set<number>())
  const sections = traySections(items)
  const waiting = waitingCount(items)
  if (waiting === 0 && notice === null) return null
  const shown = open || editing !== undefined

  function move(queueMove: QueueMove) {
    const { moveQueued, patchControls } = store.getState()
    if (movesFull(controlsOf(store.getState(), sessionId))) return patchControls(sessionId, { queueNotice: noticeOf(MOVES_WAIT_TEXT) })
    return moveQueued(sessionId, queueMove)
  }

  function apply(action: QueueAction, item: OwnerQueueItem) {
    const { changeOwnerQueue, editQueued } = store.getState()
    switch (action) {
      case "edit":
        return editQueued(sessionId, item.id)
      case "send":
        return changeOwnerQueue(sessionId, { kind: "send", id: item.id })
      case "replace":
        return changeOwnerQueue(sessionId, { kind: "admission", id: item.id, admission: "interrupt" })
      case "up":
      case "down":
        return move({ kind: "step", id: item.id, up: action === "up" })
      case "guide":
      case "next":
        return move(laneMove(item, action))
      case "delete":
        return changeOwnerQueue(sessionId, { kind: "remove", id: item.id })
    }
  }

  async function run(action: QueueAction, item: OwnerQueueItem) {
    setMenu(null)
    if (pending.current.has(item.id)) return
    pending.current.add(item.id)
    try {
      await apply(action, item)
    } catch (error) {
      nativeNotifier.error(errorMessage(error))
    } finally {
      pending.current.delete(item.id)
    }
  }

  return (
    <View testID="queue" accessibilityLabel={TRAY_LABEL} className="gap-1 px-1">
      {waiting > 0 && (
        <Pressable testID="queue-summary" accessibilityRole="button" accessibilityState={{ expanded: shown }} disabled={editing !== undefined}
          onPress={() => setOpen(!open)} className="min-h-11 flex-row items-center gap-1.5 active:opacity-70">
          <Icon icon={icons.queue} size="sm" className="text-muted-foreground" />
          <Text className="flex-1 text-xs font-medium text-muted-foreground">{queuedText(waiting)}</Text>
          <Icon icon={shown ? icons.down : icons.up} size="sm" className="text-muted-foreground" />
        </Pressable>
      )}
      {notice !== null && (
        <View testID="queue-notice" className="flex-row items-center gap-1">
          <Text accessibilityLiveRegion="polite" className="min-w-0 flex-1 text-xs text-muted-foreground">{notice.text}</Text>
          <IconButton icon={icons.deny} size="sm" label={DISMISS_LABEL} onPress={() => store.getState().patchControls(sessionId, { queueNotice: null })} />
        </View>
      )}
      {shown && sections.map(({ section, items: rows }) => (
        <View key={section} testID={`queue-${section}`} className="gap-0.5">
          <Text className="text-xs text-muted-foreground">{sectionHeading(section, rows.length)}</Text>
          {rows.map((item) => {
            const actions = ready && !busy && editing !== item.id
              ? queueActions(items, item, abilities, mode).filter((action) => action !== "edit" || editing === undefined)
              : []
            return (
              <View key={item.id} testID="queued-prompt" className="gap-1">
                <View className="flex-row items-center gap-1 rounded-md border border-dashed border-border pl-3">
                  <View className="min-w-0 flex-1">
                    <Text accessibilityState={{ selected: editing === item.id }} numberOfLines={1} className="text-sm text-foreground">{item.summary}</Text>
                    <Text className="text-xs text-muted-foreground">{rowMeta(item, mode).join(" · ")}</Text>
                  </View>
                  {actions.length > 0 && <IconButton testID="queued-menu" icon={icons.menu} size="sm" label={ROW_MENU_LABEL} onPress={() => setMenu(menu === item.id ? null : item.id)} />}
                </View>
                {menu === item.id && (
                  <Buttons>
                    {actions.map((action) => (
                      <SheetButton key={action} testID={`queued-${action}`} icon={ACTION_ICONS[action]} label={actionLabel(action, item, mode)} tone={action === "delete" ? "ghost" : "outline"} onPress={() => void run(action, item)} />
                    ))}
                  </Buttons>
                )}
              </View>
            )
          })}
        </View>
      ))}
    </View>
  )
}
