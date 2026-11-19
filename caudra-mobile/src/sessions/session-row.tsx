import { Alert, Pressable, Text, View } from "react-native"
import { router } from "expo-router"

import { errorMessage } from "@/lib/error-message"
import { nodeOf, SELF_NODE } from "@/lib/node"
import { placeLabel } from "@/projects/api"
import { outcomeLine, sessionLabel, type ListedSession } from "@/sessions/api"
import { ATTENTION_LABELS, needsUser, sessionAttention } from "@/sessions/organization"
import { BLOCKERS, blockerDetail, finishedSinceLooked, waited, waitingSince } from "@/sessions/triage"
import { nodeLabel, projectsOf, useApp, type AppState } from "@/store"
import { chatHref } from "~/navigation/routes"
import { receiptHref } from "~/receipt/link"
import { RECEIPT_LABEL } from "@/receipt/review"
import { useSilence } from "~/push/session-notifications"
import { SessionGlyph } from "~/sessions/session-glyph"
import { SwipeRow } from "~/sessions/swipe-row"
import { Icon } from "~/ui/icon"
import { icons } from "~/ui/icons"

export const ARCHIVE = "Archive"
export const PIN = "Pin"
export const UNPIN = "Unpin"
export const SESSION_ARCHIVED = "Session archived"
export const SESSION_PINNED = "Session pinned"
export const SESSION_UNPINNED = "Session unpinned"
const ERROR_TITLE = "Error"
const PLACE_SEPARATOR = " · "

/** Where `session` works: its project and checkout, and the machine when it is not the server's own. */
export function placeLine(state: AppState, session: ListedSession): string {
  const node = nodeOf(session)
  const place = placeLabel(session.cwd, projectsOf(state, node) ?? [])
  return node === SELF_NODE ? place : `${place}${PLACE_SEPARATOR}${nodeLabel(state, node)}`
}

/** One session in the home list: its title, whether its notifications are
 * muted or snoozed, what it waits on and for how long, what it last came to,
 * and where it works. A swipe archives or pins it, each with an Undo. */
export function SessionRow({ session }: { session: ListedSession }) {
  const title = sessionLabel(session, useApp((state) => state.sessions[session.id]?.title))
  const pill = useApp((state) => sessionAttention(state, session.id))
  const detail = useApp((state) => blockerDetail(state.sessions[session.id]))
  const heard = useApp((state) => state.heardWaiting[session.id])
  const place = useApp((state) => placeLine(state, session))
  const changeSession = useApp((state) => state.changeSession)
  const silence = useSilence(session.id)
  const waiting = needsUser(pill)
  const finished = useApp(state => finishedSinceLooked(session, pill, state.looked)) || (pill === null && !!session.lastReply)
  const since = waiting ? waitingSince(session, heard) : null
  const blocker = waiting && pill !== null ? [BLOCKERS[pill], since === null ? null : waited(since, Date.now())].filter(Boolean).join(PLACE_SEPARATOR) : null
  const outcome = outcomeLine(session, title)
  const pinLabel = session.pinned ? UNPIN : PIN

  function change(patch: { archived?: boolean; pinned?: boolean }, label: string) {
    changeSession(session, patch, label).catch((error: unknown) => Alert.alert(ERROR_TITLE, errorMessage(error)))
  }
  const archive = () => change({ archived: true }, SESSION_ARCHIVED)
  const pin = () => change({ pinned: !session.pinned }, session.pinned ? SESSION_UNPINNED : SESSION_PINNED)

  return (
    <SwipeRow left={{ label: ARCHIVE, icon: icons.archive, run: archive }} right={{ label: pinLabel, icon: icons.pin, run: pin }}>
      <Pressable
        testID={`session-${session.id}`}
        accessibilityRole="button"
        accessibilityActions={[
          { name: "archive", label: ARCHIVE },
          { name: "pin", label: pinLabel },
        ]}
        onAccessibilityAction={({ nativeEvent }) => (nativeEvent.actionName === "archive" ? archive() : pin())}
        className="gap-1 border-b border-border px-4 py-3 active:bg-accent"
        onPress={() => router.push(chatHref(nodeOf(session), session.id))}
      >
        <View className="flex-row items-center gap-2">
          <SessionGlyph pill={pill} pinned={session.pinned} />
          <Text numberOfLines={1} className="flex-1 text-base text-foreground">
            {title}
          </Text>
          {silence !== null && (
            <View testID={`silenced-${session.id}`} accessible accessibilityLabel={silence}>
              <Icon icon={icons.mute} size="sm" className="text-muted-foreground" />
            </View>
          )}
          {pill !== null && (
            <Text className={`rounded-md px-2 py-0.5 text-xs ${waiting ? "bg-destructive text-white" : "bg-muted text-muted-foreground"}`}>
              {ATTENTION_LABELS[pill]}
            </Text>
          )}
        </View>
        {blocker !== null && (
          <Text testID={`blocker-${session.id}`} numberOfLines={2} className="text-sm font-medium text-destructive">
            {detail === null ? blocker : `${blocker}${PLACE_SEPARATOR}${detail}`}
          </Text>
        )}
        {outcome !== null && (
          <Text numberOfLines={1} className="text-sm text-muted-foreground">
            {outcome}
          </Text>
        )}
        <Text numberOfLines={1} className="text-xs text-muted-foreground">
          {place}
        </Text>
      </Pressable>
      {finished && <Pressable accessibilityRole="button" accessibilityLabel={`${RECEIPT_LABEL}: ${title}`} testID={`receipt-${session.id}`} className="min-h-11 justify-center px-4" onPress={() => router.push(receiptHref(nodeOf(session), session.id))}>
        <Text className="text-sm text-primary">{RECEIPT_LABEL}</Text>
      </Pressable>}
    </SwipeRow>
  )
}
