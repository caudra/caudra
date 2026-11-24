import { afterEach, beforeEach, expect, jest, test } from "@jest/globals"
import { act, fireEvent, render, screen } from "@testing-library/react-native"
import { NavigationBar } from "expo-navigation-bar"
import * as SecureStore from "expo-secure-store"
import { StatusBar } from "expo-status-bar"
import { BackHandler, Platform, Pressable, View } from "react-native"

import { EXIT_FULL_SCREEN, FULL_SCREEN } from "@/navigation/full-screen"
import { CHOICES_KEY, FullScreenExit, fullScreenChoices, fullScreenPadding, useFullScreen } from "~/ui/full-screen"
import type { ScreenChoices, ScreenKind } from "~/ui/screen-choices"

const STORED: ScreenChoices = { terminal: true, chat: false }
const mockInsets = { top: 32, bottom: 16, left: 40, right: 8 }
const mockSight = { focused: true, foreground: true }

jest.mock("expo-secure-store", () => ({ getItem: jest.fn(() => JSON.stringify({ terminal: true, chat: false })), setItemAsync: jest.fn(async () => {}) }))
jest.mock("expo-status-bar", () => ({ StatusBar: { setHidden: jest.fn() } }))
jest.mock("expo-navigation-bar", () => ({ NavigationBar: { setHidden: jest.fn() } }))
jest.mock("expo-router", () => ({ useIsFocused: () => mockSight.focused }))
jest.mock("~/terminal/use-foreground", () => ({ useForeground: () => mockSight.foreground }))
jest.mock("react-native-safe-area-context", () => ({ useSafeAreaInsets: () => mockInsets }))

const loaded = fullScreenChoices().getState()
type BackListener = Parameters<typeof BackHandler.addEventListener>[1]
const BACK_PRESS: Parameters<BackListener>[0] = { type: "hardwareBackPress", timeStamp: 0 }
let pressBack: BackListener | null = null

function Screen({ kind }: { kind: ScreenKind }) {
  const fullScreen = useFullScreen(kind)
  return (
    <View>
      {!fullScreen.full && <Pressable accessibilityRole="button" accessibilityLabel={FULL_SCREEN} onPress={fullScreen.enter} />}
      {fullScreen.full && <FullScreenExit onExit={fullScreen.exit} onBack={fullScreen.leave} />}
    </View>
  )
}

const exitButton = () => screen.queryByRole("button", { name: EXIT_FULL_SCREEN })
const hiddenCalls = () => ({ status: jest.mocked(StatusBar.setHidden).mock.calls.map(([hidden]) => hidden), navigation: jest.mocked(NavigationBar.setHidden).mock.calls.map(([hidden]) => hidden) })

async function rerender(view: Awaited<ReturnType<typeof render>>, kind: ScreenKind) {
  await act(async () => view.rerender(<Screen kind={kind} />))
}

beforeEach(() => {
  jest.clearAllMocks()
  jest.replaceProperty(Platform, "OS", "android")
  jest.spyOn(BackHandler, "addEventListener").mockImplementation((_event, handler) => {
    pressBack = handler
    return { remove: () => { if (pressBack === handler) pressBack = null } }
  })
  fullScreenChoices().setState(STORED)
  mockSight.focused = true
  mockSight.foreground = true
})

afterEach(() => {
  jest.restoreAllMocks()
})

test("each kind opens as the device last chose for it", async () => {
  expect(loaded).toEqual(STORED)
  await render(<Screen kind="terminal" />)
  expect(exitButton()).toBeOnTheScreen()
  await render(<Screen kind="chat" />)
  expect(exitButton()).toBeNull()
})

test("a shown full screen hides the bars, and gives them back when it loses focus, sleeps or goes", async () => {
  const view = await render(<Screen kind="terminal" />)
  expect(hiddenCalls()).toEqual({ status: [true], navigation: [true] })

  mockSight.focused = false
  await rerender(view, "terminal")
  mockSight.focused = true
  await rerender(view, "terminal")
  mockSight.foreground = false
  await rerender(view, "terminal")
  mockSight.foreground = true
  await rerender(view, "terminal")
  await act(async () => view.unmount())
  expect(hiddenCalls()).toEqual({ status: [true, false, true, false, true, false], navigation: [true, false, true, false, true, false] })
})

test("a full screen reaches the top edge and keeps clear of side cutouts", () => {
  expect(fullScreenPadding(true, mockInsets)).toEqual({ paddingLeft: mockInsets.left, paddingRight: mockInsets.right })
  expect(fullScreenPadding(false, mockInsets)).toBeNull()
})

test("the exit button stays below the top cutout", async () => {
  await render(<Screen kind="terminal" />)
  let placed = screen.getByTestId("full-screen-exit").parent
  while (placed !== null && placed.props.style?.top === undefined) placed = placed.parent
  expect(placed?.props.style.top).toBeGreaterThan(mockInsets.top)
})

test("iOS hides only the status bar", async () => {
  jest.replaceProperty(Platform, "OS", "ios")
  await render(<Screen kind="terminal" />)
  expect(hiddenCalls()).toEqual({ status: [true], navigation: [] })
})

test("a full screen that opens as another goes keeps the bars hidden", async () => {
  fullScreenChoices().setState({ terminal: true, chat: true })
  const view = await render(<Screen key="chat" kind="chat" />)
  await act(async () => view.rerender(<Screen key="terminal" kind="terminal" />))
  expect(exitButton()).toBeOnTheScreen()
  expect(hiddenCalls()).toEqual({ status: [true], navigation: [true] })
})

test("Back leaves full screen once and keeps the choice, and the next screen opens in full screen", async () => {
  const view = await render(<Screen kind="terminal" />)
  let handled: boolean | undefined
  await act(async () => {
    handled = pressBack?.(BACK_PRESS)
  })
  expect(handled).toBe(true)
  expect(exitButton()).toBeNull()
  expect(pressBack).toBeNull()
  expect(hiddenCalls().status.at(-1)).toBe(false)
  expect(fullScreenChoices().getState().terminal).toBe(true)
  expect(SecureStore.setItemAsync).not.toHaveBeenCalled()

  await act(async () => view.unmount())
  await render(<Screen kind="terminal" />)
  expect(exitButton()).toBeOnTheScreen()
})

test("Exit full screen and Full screen change the device's choice for the kind alone", async () => {
  await render(<Screen kind="terminal" />)
  await fireEvent.press(exitButton()!)
  expect(fullScreenChoices().getState()).toEqual({ terminal: false, chat: false })
  expect(jest.mocked(SecureStore.setItemAsync).mock.calls.at(-1)).toEqual([CHOICES_KEY, JSON.stringify({ terminal: false, chat: false })])

  await fireEvent.press(screen.getByRole("button", { name: FULL_SCREEN }))
  expect(exitButton()).toBeOnTheScreen()
  expect(fullScreenChoices().getState()).toEqual(STORED)
})
