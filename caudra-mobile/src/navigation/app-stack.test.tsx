import { beforeEach, expect, jest, test } from "@jest/globals"
import type { ReactNode } from "react"
import { act, render } from "@testing-library/react-native"

import { AppStack, CHAT_SCREEN, TERMINAL_SCREEN } from "~/navigation/app-stack"
import { chooseFullScreen, fullScreenChoices } from "~/ui/full-screen"

const mockOptions: Record<string, { headerShown?: boolean }> = {}

jest.mock("expo-secure-store", () => ({ getItem: () => null, setItemAsync: async () => {} }))
jest.mock("expo-router", () => ({
  Stack: Object.assign(({ children }: { children: ReactNode }) => children, {
    Screen: ({ name, options }: { name: string; options: { headerShown?: boolean } }) => {
      mockOptions[name] = options
      return null
    },
  }),
}))

beforeEach(() => {
  fullScreenChoices().setState({ terminal: false, chat: false })
})

test("each kind saved as full screen opens without a header before its screen sets any option", async () => {
  await render(<AppStack />)
  expect(mockOptions[CHAT_SCREEN]?.headerShown).toBe(true)
  expect(mockOptions[TERMINAL_SCREEN]?.headerShown).toBe(true)

  await act(async () => chooseFullScreen("chat", true))
  expect(mockOptions[CHAT_SCREEN]?.headerShown).toBe(false)
  expect(mockOptions[TERMINAL_SCREEN]?.headerShown).toBe(true)

  await act(async () => chooseFullScreen("terminal", true))
  expect(mockOptions[TERMINAL_SCREEN]?.headerShown).toBe(false)
})
