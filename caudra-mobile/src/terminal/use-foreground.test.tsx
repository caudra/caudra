import { afterEach, expect, jest, test } from "@jest/globals"
import { act, render, screen } from "@testing-library/react-native"
import { AppState, Text, type AppStateStatus } from "react-native"

import { useForeground } from "~/terminal/use-foreground"

const FOREGROUND = "foreground"
const BACKGROUND = "background"

function Shown() {
  return <Text>{useForeground() ? FOREGROUND : BACKGROUND}</Text>
}

// The React Native jest preset mocks `currentState` as a function, which `jest.replaceProperty` refuses.
const presetState = AppState.currentState

function setAppState(state: AppStateStatus) {
  Object.assign(AppState, { currentState: state })
}

afterEach(() => {
  Object.assign(AppState, { currentState: presetState })
  jest.restoreAllMocks()
})

test("a move to the background before the hook subscribes still counts", async () => {
  setAppState("active")
  jest.spyOn(AppState, "addEventListener").mockImplementation(() => {
    setAppState("background")
    return { remove: () => undefined }
  })
  await render(<Shown />)
  expect(screen.getByText(BACKGROUND)).toBeOnTheScreen()
})

test("the app's moves between background and foreground show", async () => {
  let listener: ((state: AppStateStatus) => void) | undefined
  jest.spyOn(AppState, "addEventListener").mockImplementation((_event, handler) => {
    listener = handler
    return { remove: () => undefined }
  })
  await render(<Shown />)
  await act(async () => listener?.("background"))
  expect(screen.getByText(BACKGROUND)).toBeOnTheScreen()
  await act(async () => listener?.("active"))
  expect(screen.getByText(FOREGROUND)).toBeOnTheScreen()
})
