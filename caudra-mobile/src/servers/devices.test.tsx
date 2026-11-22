import { afterEach, expect, jest, test } from "@jest/globals"
import { Alert, type AlertButton } from "react-native"
import { fireEvent, render, screen } from "@testing-library/react-native"

import type { Device } from "@/devices/api"
import { NOT_SAVED, UNSAVED_SIGN_OUTS } from "@/devices/text"
import { StoreContext, type AppState, type AppStore } from "@/store"
import { Devices, NO_DEVICES, SIGN_OUT_DEVICE_DETAIL, signOutTitle, THIS_DEVICE } from "~/servers/devices"
import { SIGN_OUT } from "~/servers/sign-out"
import { quietStore } from "~/test/quiet-store"

const CANCEL = "Cancel"
const SEEN = "2026-11-19T09:00:00Z"
const PHONE: Device = { id: "phone", label: "Pixel 9", created_at: SEEN, last_seen: SEEN, expires_at: SEEN, current: true, unsaved_sign_out: null, push: null }
const LAPTOP: Device = { ...PHONE, id: "laptop", label: "Firefox on Linux", current: false, push: "push.example" }
const TABLET: Device = { ...PHONE, id: "tablet", label: "Old tablet", current: false, unsaved_sign_out: "file_kept" }

jest.mock("react-native-safe-area-context", () => ({ useSafeAreaInsets: () => ({ top: 0, bottom: 0, left: 0, right: 0 }) }))

afterEach(() => { jest.restoreAllMocks() })

function answerAlert(text: string) {
  return jest.spyOn(Alert, "alert").mockImplementation((_title, _message, buttons?: AlertButton[]) => buttons?.find((button) => button.text === text)?.onPress?.())
}

async function show(devices: Device[]): Promise<AppStore> {
  const store = quietStore()
  const refreshDevices = jest.fn<AppState["refreshDevices"]>(async () => store.setState({ devices }))
  store.setState({ refreshDevices, signOutDevice: jest.fn<AppState["signOutDevice"]>(async () => {}) })
  await render(
    <StoreContext value={store}>
      <Devices />
    </StoreContext>
  )
  return store
}

test("lists the server's devices fresh, marks this phone, and offers Sign out only for the others", async () => {
  const store = await show([PHONE, LAPTOP])
  expect(store.getState().refreshDevices).toHaveBeenCalledTimes(1)
  expect(screen.getByText(PHONE.label)).toBeOnTheScreen()
  expect(screen.getByText(LAPTOP.label)).toBeOnTheScreen()
  expect(screen.getByTestId("this-device")).toHaveTextContent(THIS_DEVICE)
  await fireEvent.press(screen.getByTestId(`device-more-${PHONE.id}`))
  expect(screen.queryByTestId(`device-sign-out-${PHONE.id}`)).toBeNull()
  await fireEvent.press(screen.getByTestId(`device-more-${LAPTOP.id}`))
  expect(screen.getByTestId(`device-sign-out-${LAPTOP.id}`)).toBeOnTheScreen()
})

test("a server with no devices listed says so", async () => {
  await show([])
  expect(screen.getByText(NO_DEVICES)).toBeOnTheScreen()
})

test("signing out another device asks first, and Cancel keeps it signed in", async () => {
  const store = await show([PHONE, LAPTOP])
  const alert = answerAlert(CANCEL)
  await fireEvent.press(screen.getByTestId(`device-more-${LAPTOP.id}`))
  await fireEvent.press(screen.getByTestId(`device-sign-out-${LAPTOP.id}`))
  expect(alert).toHaveBeenCalledWith(signOutTitle(LAPTOP.label), SIGN_OUT_DEVICE_DETAIL, expect.any(Array))
  expect(store.getState().signOutDevice).not.toHaveBeenCalled()
})

test("confirming signs that device out", async () => {
  const store = await show([PHONE, LAPTOP])
  answerAlert(SIGN_OUT)
  await fireEvent.press(screen.getByTestId(`device-more-${LAPTOP.id}`))
  await fireEvent.press(screen.getByTestId(`device-sign-out-${LAPTOP.id}`))
  expect(store.getState().signOutDevice).toHaveBeenCalledWith(LAPTOP.id)
})

test("a sign-out the server could not save says so and retries without asking again", async () => {
  const store = await show([PHONE, TABLET])
  const alert = jest.spyOn(Alert, "alert")
  expect(screen.getByText(NOT_SAVED)).toBeOnTheScreen()
  expect(screen.getByText(UNSAVED_SIGN_OUTS.file_kept)).toBeOnTheScreen()
  await fireEvent.press(screen.getByTestId(`device-retry-${TABLET.id}`))
  expect(alert).not.toHaveBeenCalled()
  expect(store.getState().signOutDevice).toHaveBeenCalledWith(TABLET.id)
})
