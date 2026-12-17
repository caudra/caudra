import { createContext, useContext, useState } from "react"
import { Alert, Pressable, Text, View } from "react-native"
import { router } from "expo-router"

import { errorMessage } from "@/lib/error-message"
import type { PillTone } from "@/lib/state-tone"
import { nodeOf, SELF_NODE } from "@/lib/node"
import { placeLabel } from "@/projects/api"
import { outcomeLine, sessionLabel, type ListedSession } from "@/sessions/api"
import { attentionLabel, needsUser, planLine, planProgress, sessionAttention, sessionMode, type Attention, type PlanLine } from "@/sessions/organization"
import { BLOCKERS, blockerDetail, finishedSinceLooked, waited, waitingSince } from "@/sessions/triage"
import { nodeLabel, projectsOf, remoteMachines, useApp, type AppState } from "@/store"
import { useServerName } from "~/servers/use-server-name"
import { chatHref } from "~/navigation/routes"
import { receiptHref } from "~/receipt/link"
import { RECEIPT_LABEL } from "@/receipt/review"
import { useSilence } from "~/push/session-notifications"
import { TodoSheet } from "~/chat/todo-sheet"
import { PlanDots } from "~/sessions/plan-line"
import { SessionGlyph } from "~/sessions/session-glyph"
import { SwipeRow } from "~/sessions/swipe-row"
import { Icon } from "~/ui/icon"
import { IconButton } from "~/ui/icon-button"
import { icons } from "~/ui/icons"
import { StatusPill } from "~/ui/status-pill"

export const ARCHIVE = "Archive"
export const CurrentChat = createContext<{ id: string; resume: () => void } | null>(null)
export const PIN = "Pin"
export const UNPIN = "Unpin"
export const SESSION_ARCHIVED = "Session archived"
export const SESSION_PINNED = "Session pinned"
export const SESSION_UNPINNED = "Session unpinned"
const ERROR_TITLE = "Error"
const PLACE_SEPARATOR = " · "
const ATTENTION_TONES: Record<Attention, PillTone> = {
  approval: "warn",
  secret: "warn",
  input: "warn",
  plan: "warn",
  failed: "error",
  working: "busy",
  unseen: "ok",
}

/** Where `session` works: its project and checkout, then its machine once
 * the server links others, the server's own by `serverName`. */
export function placeLine(state: AppState, session: ListedSession, serverName: string): string {
  const node = nodeOf(session)
  const place = placeLabel(session.cwd, projectsOf(state, node) ?? [])
  if (node !== SELF_NODE) return `${place}${PLACE_SEPARATOR}${nodeLabel(state, node)}`
  return remoteMachines(state).length > 0 ? `${place}${PLACE_SEPARATOR}${serverName}` : place
}

/** The steps of `line` as the todo sheet lists them. */
function planTodos(line: PlanLine) {
  return line.steps.map(({ text, status }) => ({ content: text, status }))
}

/** One session in the home list: its title, whether its notifications are
 * muted or snoozed, how it stands, and one line of what it waits on and for
 * how long, else what it last came to, then where it works, and the plan of
 * one that works or waits, whose steps a tap lists. A swipe archives
 * or pins it, each with an Undo. */
export function SessionRow({ session }: { session: ListedSession }) {
  const current = useContext(CurrentChat)
  const title = sessionLabel(session, useApp((state) => state.sessions[session.id]?.title))
  const pill = useApp((state) => sessionAttention(state, session.id))
  const mode = useApp((state) => sessionMode(state, session.id))
  const detail = useApp((state) => blockerDetail(state.sessions[session.id]))
  const heard = useApp((state) => state.heardWaiting[session.id])
  const serverName = useServerName()
  const place = useApp((state) => placeLine(state, session, serverName))
  const changeSession = useApp((state) => state.changeSession)
  const silence = useSilence(session.id)
  const waiting = needsUser(pill)
  const plan = useApp((state) => (waiting || pill === "working" ? planLine(state, session.id) : null))
  const [planOpen, setPlanOpen] = useState(false)
  const finished = useApp(state => finishedSinceLooked(session, pill, state.looked)) || (pill === null && !!session.lastReply)
  const since = waiting ? waitingSince(session, heard) : null
  const blocker = waiting && pill !== null ? [BLOCKERS[pill], since === null ? null : waited(since, Date.now()), detail].filter(Boolean).join(PLACE_SEPARATOR) : null
  const lead = blocker ?? outcomeLine(session, title)
  const pinLabel = session.pinned ? UNPIN : PIN

  function change(patch: { archived?: boolean; pinned?: boolean }, label: string) {
    changeSession(session, patch, label).catch((error: unknown) => Alert.alert(ERROR_TITLE, errorMessage(error)))
  }
  const archive = () => change({ archived: true }, SESSION_ARCHIVED)
  const pin = () => change({ pinned: !session.pinned }, session.pinned ? SESSION_UNPINNED : SESSION_PINNED)

  return (
    <SwipeRow left={{ label: ARCHIVE, icon: icons.archive, run: archive }} right={{ label: pinLabel, icon: icons.pin, run: pin }}>
      <View className="flex-row items-center border-b border-border pr-2">
        <Pressable
          testID={`session-${session.id}`}
          accessibilityRole="button"
          accessibilityActions={[
            { name: "archive", label: ARCHIVE },
            { name: "pin", label: pinLabel },
          ]}
          onAccessibilityAction={({ nativeEvent }) => (nativeEvent.actionName === "archive" ? archive() : pin())}
          className="min-w-0 flex-1 gap-1 py-3 pl-4 pr-2 active:bg-accent"
          onPress={current?.id === session.id ? current.resume : () => router.push(chatHref(nodeOf(session), session.id))}
        >
          <View className="flex-row items-center gap-2">
            <SessionGlyph pill={pill} pinned={session.pinned} mode={mode} />
            <Text numberOfLines={1} className="flex-1 text-base text-foreground">
              {title}
            </Text>
            {silence !== null && (
              <View testID={`silenced-${session.id}`} accessible accessibilityLabel={silence}>
                <Icon icon={icons.mute} size="sm" className="text-muted-foreground" />
              </View>
            )}
            {pill !== null && <StatusPill label={attentionLabel(pill, mode)} tone={ATTENTION_TONES[pill]} live={pill === "working"} />}
          </View>
          <Text testID={blocker === null ? undefined : `blocker-${session.id}`} numberOfLines={2} className="text-sm text-muted-foreground">
            {lead !== null && <Text className={blocker === null ? undefined : "font-medium text-foreground"}>{lead}{PLACE_SEPARATOR}</Text>}
            {place}
          </Text>
          {plan && <PlanDots line={plan} testID={`plan-line-${session.id}`} onOpen={() => setPlanOpen(true)} />}
        </Pressable>
        {plan && planOpen && <TodoSheet items={planTodos(plan)} task={null} title={planProgress(plan.done, plan.total)} onClose={() => setPlanOpen(false)} />}
        {finished && <IconButton testID={`receipt-${session.id}`} icon={icons.diff} label={`${RECEIPT_LABEL}: ${title}`} onPress={() => router.push(receiptHref(nodeOf(session), session.id))} />}
      </View>
    </SwipeRow>
  )
}
