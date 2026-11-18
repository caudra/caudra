import { Text, View } from "react-native"

import type { ChatSession, Holder } from "@/chat/types"
import { closedNotice, REOPEN } from "@/headless/composer"
import {
  HELD_DETAIL,
  heldTitle,
  KEEP_WAITING,
  MOVE_TO_SERVER,
  MOVE_TO_SERVER_NOW,
  OPEN_HERE,
  STOP_AND_MOVE,
  TAKE_OVER_DETAIL,
  TAKE_OVER_NOW_QUESTION,
  TAKING_OVER,
  useTakeOver,
} from "@/headless/held-session"
import { useApp } from "@/store"
import { Buttons, SheetButton } from "~/asks/controls"

export const CANNOT_MOVE = "The server cannot ask this process to let go. Moving a session works only on Linux and macOS, from a recent Caudra."

function TakeOverActions({ sessionId }: { sessionId: string }) {
  const { asking, waiting, error, ask, cancel, start } = useTakeOver(sessionId)
  return (
    <View className="gap-2">
      {asking ? (
        <>
          <Text className="text-sm text-foreground">{TAKE_OVER_NOW_QUESTION}</Text>
          <Buttons>
            <SheetButton testID="confirm-take-over-now" tone="destructive" label={STOP_AND_MOVE} onPress={() => start("now")} />
            <SheetButton testID="cancel-take-over-now" label={KEEP_WAITING} onPress={cancel} />
          </Buttons>
        </>
      ) : (
        <Buttons>
          <SheetButton testID="take-over" tone="primary" label={MOVE_TO_SERVER} disabled={waiting !== null} onPress={() => start("idle")} />
          <SheetButton testID="take-over-now" label={MOVE_TO_SERVER_NOW} disabled={waiting !== null} onPress={ask} />
        </Buttons>
      )}
      {waiting !== null && (
        <Text testID="take-over-progress" accessibilityLiveRegion="polite" className="text-xs text-muted-foreground">
          {TAKING_OVER[waiting]}
        </Text>
      )}
      {error !== null && (
        <Text testID="take-over-error" accessibilityRole="alert" className="text-xs text-destructive">
          {error}
        </Text>
      )}
    </View>
  )
}

/** Who holds the session open and how to continue here: move it to the
 * server where the server can ask the holder, else close it there. */
export function HeldNote({ session, holder }: { session: ChatSession; holder: Holder }) {
  const open = useApp((state) => state.open)
  const cwd = session.cwd
  return (
    <View testID="held-note" className="gap-2 rounded-md border border-border px-3 py-2">
      <Text className="text-sm font-medium text-foreground">{heldTitle(holder)}</Text>
      <Text className="text-sm text-muted-foreground">{holder.takeOver ? TAKE_OVER_DETAIL : `${CANNOT_MOVE} ${HELD_DETAIL}`}</Text>
      {holder.takeOver && <TakeOverActions sessionId={session.id} />}
      {cwd !== null && (
        <Buttons>
          <SheetButton testID="open-here" label={OPEN_HERE} onPress={() => open({ id: session.id, cwd, title: session.title, node: session.node, instance: session.instance })} />
        </Buttons>
      )}
    </View>
  )
}

/** The server closed the session so its worktree could be removed. */
export function ClosedNote({ sessionId, worktree }: { sessionId: string; worktree: string }) {
  const reopen = useApp((state) => state.reopen)
  return (
    <View testID="closed-session" className="flex-row items-center gap-2 rounded-md border border-border px-3 py-2">
      <Text className="min-w-0 flex-1 text-sm text-muted-foreground">{closedNotice(worktree)}</Text>
      <SheetButton testID="reopen-session" label={REOPEN} onPress={() => reopen(sessionId)} />
    </View>
  )
}
