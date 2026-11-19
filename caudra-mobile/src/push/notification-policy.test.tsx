import { afterEach, beforeEach, expect, jest, test } from "@jest/globals"
import { act, fireEvent, render, screen } from "@testing-library/react-native"

import { COMPLETIONS_LABELS, deviceTimeZone, MUTE, NO_SETTING, SESSION_MUTED, SESSION_SNOOZED, SESSION_UNMUTED, SNOOZE_HOUR, type Notifications } from "@/push/policy"
import { StoreContext, type AppStore, type NotificationsState } from "@/store"
import { FROM, NotificationPolicySettings, NOT_A_SPAN, QUIET_HOURS } from "~/push/policy-settings"
import { ALERTS_ON, SessionNotificationsSheet, SETTINGS_FAILED, TRY_AGAIN } from "~/push/session-notifications"
import { quietStore } from "~/test/quiet-store"

const SESSION = "session-1"
const HOUR_MS = 60 * 60 * 1000
const TIME_ZONE = "Europe/Ljubljana"
const QUIET: Notifications = { policy: { quietHours: { start: 22 * 60, end: 7 * 60, timeZone: TIME_ZONE }, completions: "sound" }, sessions: {} }

jest.mock("react-native-safe-area-context", () => ({ useSafeAreaInsets: () => ({ top: 0, bottom: 0, left: 0, right: 0 }) }))

let store: AppStore
const setSession = jest.fn<NotificationsState["setSessionNotifications"]>()
const setPolicy = jest.fn<NotificationsState["setNotificationPolicy"]>()
const refresh = jest.fn<NotificationsState["refreshNotifications"]>()
const CUSTOM_START = "23:15"
const MINUTE_MS = 60 * 1000

beforeEach(() => {
  store = quietStore()
  setSession.mockReset().mockResolvedValue(undefined)
  setPolicy.mockReset().mockResolvedValue(undefined)
  refresh.mockReset().mockResolvedValue(undefined)
  store.setState({ notifications: QUIET, setSessionNotifications: setSession, setNotificationPolicy: setPolicy, refreshNotifications: refresh })
})

afterEach(() => {
  jest.useRealTimers()
})

async function renderSheet(onClose = jest.fn()) {
  await render(<StoreContext.Provider value={store}><SessionNotificationsSheet sessionId={SESSION} onClose={onClose} /></StoreContext.Provider>)
  return onClose
}

test("snoozing for an hour keeps the session and offers Undo under the snooze label", async () => {
  const before = Date.now()
  const onClose = await renderSheet()
  expect(screen.getByTestId("notifications-state")).toHaveTextContent(ALERTS_ON)
  expect(screen.queryByTestId("notifications-unmute")).toBeNull()
  await fireEvent.press(screen.getByText(SNOOZE_HOUR))
  const [id, setting, label] = setSession.mock.calls[0]!
  expect([id, setting.muted, label]).toEqual([SESSION, false, SESSION_SNOOZED])
  expect(setting.snoozedUntil).toBeGreaterThanOrEqual(before + HOUR_MS)
  expect(onClose).toHaveBeenCalled()
})

test("muting a session that alerts keeps it muted until undone", async () => {
  await renderSheet()
  await fireEvent.press(screen.getByText(MUTE))
  expect(setSession).toHaveBeenLastCalledWith(SESSION, { muted: true, snoozedUntil: null }, SESSION_MUTED)
})

test("a muted session offers only to turn its alerts back on", async () => {
  store.setState({ notifications: { ...QUIET, sessions: { [SESSION]: { muted: true, snoozedUntil: null } } } })
  await renderSheet()
  expect(screen.queryByTestId("notifications-mute")).toBeNull()
  await fireEvent.press(screen.getByTestId("notifications-unmute"))
  expect(setSession).toHaveBeenLastCalledWith(SESSION, NO_SETTING, SESSION_UNMUTED)
})

test("settings save the completion choice and keep quiet hours in the phone's time zone", async () => {
  await render(<NotificationPolicySettings store={store} />)
  await fireEvent.press(screen.getByLabelText(COMPLETIONS_LABELS.digest))
  expect(setPolicy).toHaveBeenLastCalledWith({ ...QUIET.policy, completions: "digest" })
  await fireEvent.changeText(screen.getByTestId("quiet-from"), "23:15")
  await fireEvent.press(screen.getByTestId("quiet-save"))
  const saved = setPolicy.mock.calls.at(-1)![0].quietHours
  expect(saved).toEqual({ start: 23 * 60 + 15, end: 7 * 60, timeZone: deviceTimeZone() })
})

test("quiet hours that start and end at the same time cannot be saved", async () => {
  await render(<NotificationPolicySettings store={store} />)
  await fireEvent.changeText(screen.getByTestId("quiet-until"), "22:00")
  expect(screen.getByText(NOT_A_SPAN)).toBeTruthy()
  expect(screen.getByTestId("quiet-save")).toBeDisabled()
  await fireEvent(screen.getByLabelText(QUIET_HOURS), "valueChange", false)
  expect(setPolicy).toHaveBeenLastCalledWith({ ...QUIET.policy, quietHours: null })
})

test("settings stay hidden on a server that keeps no notification settings", async () => {
  store.setState({ connection: "online", notifications: null, notificationsProblem: "unsupported" })
  await render(<NotificationPolicySettings store={store} />)
  expect(screen.queryByLabelText(QUIET_HOURS)).toBeNull()
  expect(screen.queryByTestId("notification-settings-state")).toBeNull()
})

test("settings that did not load offer a retry and nothing to change", async () => {
  store.setState({ notifications: null, notificationsProblem: "failed" })
  await renderSheet()

  expect(screen.getByTestId("notifications-state")).toHaveTextContent(SETTINGS_FAILED)
  expect(screen.queryByText(MUTE)).toBeNull()
  expect(screen.queryByText(SNOOZE_HOUR)).toBeNull()
  refresh.mockClear()
  await fireEvent.press(screen.getByText(TRY_AGAIN))
  expect(refresh).toHaveBeenCalledWith(deviceTimeZone())
})

test("a snooze shows as over once it ends", async () => {
  jest.useFakeTimers()
  store.setState({ notifications: { ...QUIET, sessions: { [SESSION]: { muted: false, snoozedUntil: Date.now() + MINUTE_MS } } } })
  await renderSheet()
  expect(screen.getByTestId("notifications-state")).not.toHaveTextContent(ALERTS_ON)

  await act(async () => {
    jest.advanceTimersByTime(MINUTE_MS + 1)
  })

  expect(screen.getByTestId("notifications-state")).toHaveTextContent(ALERTS_ON)
})

test("turning quiet hours off keeps the times entered", async () => {
  await render(<NotificationPolicySettings store={store} />)
  await fireEvent.changeText(screen.getByTestId("quiet-from"), CUSTOM_START)

  await fireEvent(screen.getByLabelText(QUIET_HOURS), "valueChange", false)
  await act(async () => store.setState({ notifications: { ...QUIET, policy: { ...QUIET.policy, quietHours: null } } }))

  expect(screen.getByLabelText(FROM).props.value).toBe(CUSTOM_START)
})

test("settings that did not load offer a retry in place of the form", async () => {
  store.setState({ connection: "online", notifications: null, notificationsProblem: "failed" })
  await render(<NotificationPolicySettings store={store} />)

  expect(screen.queryByLabelText(QUIET_HOURS)).toBeNull()
  expect(screen.getByTestId("notification-settings-state")).toHaveTextContent(SETTINGS_FAILED)
  refresh.mockClear()
  await fireEvent.press(screen.getByTestId("notification-settings-retry"))
  expect(refresh).toHaveBeenCalledWith(deviceTimeZone())
})
