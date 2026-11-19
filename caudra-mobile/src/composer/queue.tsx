import { useContext, useState } from "react"
import { Text, View } from "react-native"

import type { OwnerQueueItem } from "@/acp/controls"
import { ACTION_LABELS, DISMISS_LABEL, laneMove, MOVES_WAIT_TEXT, queueActions, queuedText, ROW_MENU_LABEL, sectionHeading, traySections, TRAY_LABEL, type QueueAction, type QueueMove } from "@/composer/lanes"
import { errorMessage } from "@/lib/error-message"
import { controlsOf, movesFull, noticeOf, shownQueue, StoreContext, useApp } from "@/store"
import { Buttons, SheetButton } from "~/asks/controls"
import { nativeNotifier } from "~/servers/notifier"
import { Icon } from "~/ui/icon"
import { IconButton } from "~/ui/icon-button"
import { icons } from "~/ui/icons"

const HELD_SECTION = "held"
/** What a phone does with a waiting prompt: no editor and no send-now here. */
const PHONE_ACTIONS: ReadonlySet<QueueAction> = new Set(["up", "down", "guide", "next", "delete"])
const NO_ABILITIES = { place: false, send: false, replace: false, content: false }
const NO_MODE = { selected: null, inForce: null }
const NO_ITEMS: readonly OwnerQueueItem[] = []
const ACTION_ICONS: Partial<Record<QueueAction, typeof icons.guide>> = { guide: icons.guide, next: icons.queue, delete: icons.deny }

/** The prompts that wait in the owner's queue, by lane: Guide joins the run
 * before its next model request, Up next waits for it to end. Each moves
 * between lanes, up or down its lane, or out of the queue. Why the owner
 * refused a change stays until dismissed, even once no prompt waits. */
export function PromptQueue({ sessionId }: { sessionId: string }) {
  const store = useContext(StoreContext)!
  const items = useApp((state) => shownQueue(controlsOf(state, sessionId))?.items ?? NO_ITEMS)
  const notice = useApp((state) => controlsOf(state, sessionId).queueNotice)
  const [menu, setMenu] = useState<number | null>(null)
  const sections = traySections(items).filter(({ section }) => section !== HELD_SECTION)
  const waiting = sections.reduce((count, { items: rows }) => count + rows.length, 0)
  if (waiting === 0 && notice === null) return null

  async function guarded(work: () => Promise<boolean>) {
    try {
      await work()
    } catch (error) {
      nativeNotifier.error(errorMessage(error))
    }
  }

  function move(queueMove: QueueMove) {
    const { moveQueued, patchControls } = store.getState()
    if (movesFull(controlsOf(store.getState(), sessionId))) return patchControls(sessionId, { queueNotice: noticeOf(MOVES_WAIT_TEXT) })
    void guarded(() => moveQueued(sessionId, queueMove))
  }

  function run(action: QueueAction, item: OwnerQueueItem) {
    setMenu(null)
    switch (action) {
      case "up":
      case "down":
        return move({ kind: "step", id: item.id, up: action === "up" })
      case "guide":
      case "next":
        return move(laneMove(item, action))
      case "delete":
        return void guarded(() => store.getState().changeOwnerQueue(sessionId, { kind: "remove", id: item.id }))
    }
  }

  return (
    <View testID="queue" accessibilityLabel={TRAY_LABEL} className="gap-1 px-1">
      {waiting > 0 && (
        <View className="flex-row items-center gap-1.5">
          <Icon icon={icons.queue} size="sm" className="text-muted-foreground" />
          <Text className="text-xs font-medium text-muted-foreground">{queuedText(waiting)}</Text>
        </View>
      )}
      {notice !== null && (
        <View testID="queue-notice" className="flex-row items-center gap-1">
          <Text accessibilityLiveRegion="polite" className="min-w-0 flex-1 text-xs text-muted-foreground">{notice.text}</Text>
          <IconButton icon={icons.deny} size="sm" label={DISMISS_LABEL} onPress={() => store.getState().patchControls(sessionId, { queueNotice: null })} />
        </View>
      )}
      {sections.map(({ section, items: rows }) => (
        <View key={section} testID={`queue-${section}`} className="gap-0.5">
          <Text className="text-xs text-muted-foreground">{sectionHeading(section, rows.length)}</Text>
          {rows.map((item) => {
            const actions = queueActions(items, item, NO_ABILITIES, NO_MODE).filter((action) => PHONE_ACTIONS.has(action))
            return (
              <View key={item.id} testID="queued-prompt" className="gap-1">
                <View className="flex-row items-center gap-1 rounded-md border border-dashed border-border pl-3">
                  <Text numberOfLines={1} className="min-w-0 flex-1 text-sm text-foreground">{item.summary}</Text>
                  {actions.length > 0 && <IconButton testID="queued-menu" icon={icons.menu} size="sm" label={ROW_MENU_LABEL} onPress={() => setMenu(menu === item.id ? null : item.id)} />}
                </View>
                {menu === item.id && (
                  <Buttons>
                    {actions.map((action) => (
                      <SheetButton key={action} testID={`queued-${action}`} icon={ACTION_ICONS[action]} label={ACTION_LABELS[action]} tone={action === "delete" ? "ghost" : "outline"} onPress={() => run(action, item)} />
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
