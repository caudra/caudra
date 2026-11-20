import { useContext, useEffect, useReducer } from "react"
import { Text } from "react-native"

import { useControl } from "@/headless/use-control"
import { deviceTimeZone, MUTE, NO_SETTING, SESSION_MUTED, SESSION_SNOOZED, SESSION_UNMUTED, silenceLabel, silenced, snoozePresets, UNMUTE, type SessionNotifications } from "@/push/policy"
import { StoreContext, useApp, type NotificationsProblem } from "@/store"
import { BottomSheet, Buttons, SaidLine, SheetButton, SheetTitle } from "~/asks/controls"
import { icons } from "~/ui/icons"

export const SESSION_NOTIFICATIONS = "Notifications"
export const ALERTS_ON = "Alerts for this session come through."
export const SETTINGS_LOADING = "Loading notification settings…"
export const SETTINGS_FAILED = "Could not load the notification settings."
export const SETTINGS_UNSUPPORTED = "This server cannot keep notification settings. Update Caudra on the computer to use them."
export const TRY_AGAIN = "Try again"
const STILL_LISTED = "A muted or snoozed session still shows on the home screen."
/** The longest wait `setTimeout` keeps as asked. */
const MAX_TIMEOUT_MS = 2 ** 31 - 1

/** What stands in for settings the server has not told: loading, failed, or not kept at all. */
export function settingsUnknown(problem: NotificationsProblem | null): string {
  if (problem === "unsupported") return SETTINGS_UNSUPPORTED
  return problem === "failed" ? SETTINGS_FAILED : SETTINGS_LOADING
}

/** Renders again once `until`, in Unix milliseconds, has passed. */
function useRenderAfter(until: number | null) {
  const [renders, rerender] = useReducer((count: number) => count + 1, 0)
  useEffect(() => {
    const wait = until === null ? -1 : until - Date.now()
    if (wait < 0) return
    const timer = setTimeout(rerender, Math.min(wait + 1, MAX_TIMEOUT_MS))
    return () => clearTimeout(timer)
  }, [until, renders])
}

/** How the session's notifications stand now: "Muted", "Snoozed until 14:30", or null while they come. */
export function useSilence(sessionId: string): string | null {
  const setting = useApp((state) => state.notifications?.sessions[sessionId])
  useRenderAfter(setting?.snoozedUntil ?? null)
  return silenceLabel(setting, Date.now())
}

/** Snoozes or mutes the session's notifications on this device, each with an Undo, once the server told the settings. */
export function SessionNotificationsSheet({ sessionId, onClose }: { sessionId: string; onClose: () => void }) {
  const store = useContext(StoreContext)!
  const known = useApp((state) => state.notifications !== null)
  const problem = useApp((state) => state.notificationsProblem)
  const setting = useApp((state) => state.notifications?.sessions[sessionId])
  const shown = useSilence(sessionId)
  const { said, pending, run } = useControl()
  const off = silenced(setting, Date.now())
  const refresh = () => void store.getState().refreshNotifications(deviceTimeZone())

  useEffect(() => {
    if (!known) void store.getState().refreshNotifications(deviceTimeZone())
  }, [known, store])

  const keep = (next: SessionNotifications, label: string) =>
    void run(async () => {
      await store.getState().setSessionNotifications(sessionId, next, label)
      onClose()
      return null
    })

  return (
    <BottomSheet testID="notifications-sheet" visible onClose={onClose} header={<SheetTitle icon={off ? icons.mute : icons.notifications}>{SESSION_NOTIFICATIONS}</SheetTitle>}
      footer={(known || problem === "failed") && <Buttons>
        {known && !setting?.muted && <SheetButton testID="notifications-mute" icon={icons.mute} label={MUTE} disabled={pending} onPress={() => keep({ muted: true, snoozedUntil: null }, SESSION_MUTED)} />}
        {known && off && <SheetButton testID="notifications-unmute" icon={icons.notifications} label={UNMUTE} tone="primary" disabled={pending} onPress={() => keep(NO_SETTING, SESSION_UNMUTED)} />}
        {problem === "failed" && <SheetButton testID="notifications-retry" label={TRY_AGAIN} onPress={refresh} />}
      </Buttons>}>
      <Text testID="notifications-state" className="text-sm text-foreground">{known ? (shown ?? ALERTS_ON) : settingsUnknown(problem)}</Text>
      {known && (
        <Buttons>
          {snoozePresets(new Date()).map(({ label, until }) => (
            <SheetButton key={label} icon={icons.snooze} label={label} disabled={pending} onPress={() => keep({ muted: false, snoozedUntil: until }, SESSION_SNOOZED)} />
          ))}
        </Buttons>
      )}
      <Text className="text-xs text-muted-foreground">{STILL_LISTED}</Text>
      <SaidLine said={said} />
    </BottomSheet>
  )
}
