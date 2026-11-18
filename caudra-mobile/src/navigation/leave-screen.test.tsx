import { expect, jest, test } from "@jest/globals"
import type { ComponentType } from "react"
import { Pressable, Text } from "react-native"
import { act, fireEvent, screen } from "@testing-library/react-native"
import { router, Stack, useNavigation } from "expo-router"
import { StackActions } from "expo-router/react-navigation"

import { useLeaveScreen } from "~/navigation/leave-screen"

const CHAT = "Chat"
const LEAVE = "leave"

interface RootState {
  routes: { state?: { routes: { name: string }[] } }[]
}

/** Typed here because importing expo-router/testing-library's own types replaces the jest-native matchers' types. */
interface RouterTesting {
  renderRouter(routes: Record<string, ComponentType>): Promise<{ getRouterState(): RootState | undefined }>
}

const { renderRouter } = jest.requireActual<RouterTesting>("expo-router/testing-library")

function NewScreen() {
  const navigation = useNavigation()
  const leave = useLeaveScreen()
  return (
    <Pressable
      testID={LEAVE}
      onPress={() => {
        navigation.dispatch(StackActions.push("chat"))
        leave()
      }}
    />
  )
}

test("leaving right after opening the next screen keeps that screen and drops only the one left", async () => {
  const app = await renderRouter({ _layout: () => <Stack />, index: () => null, new: NewScreen, chat: () => <Text>{CHAT}</Text> })
  await act(async () => router.push("/new"))
  await fireEvent.press(screen.getByTestId(LEAVE))
  expect(screen.getByText(CHAT)).toBeTruthy()
  expect(app.getRouterState()?.routes[0]?.state?.routes.map((route) => route.name)).toEqual(["index", "chat"])
})
