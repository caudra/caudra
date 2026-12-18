import { expect, jest, test } from "@jest/globals"
import type { ComponentType } from "react"
import { Pressable, Text } from "react-native"
import { act, fireEvent, screen } from "@testing-library/react-native"
import { router, Stack, useNavigation } from "expo-router"
import { StackActions } from "expo-router/react-navigation"

import { SELF_NODE } from "@/lib/node"
import { StoreContext, type AppState } from "@/store"
import { useLeaveScreen } from "~/navigation/leave-screen"
import { chatHref, INBOX_ROUTE } from "~/navigation/routes"
import { NewSession } from "~/sessions/new-session"
import { quietStore } from "~/test/quiet-store"

const CHAT = "Chat"
const LEAVE = "leave"
const PROMPT = "Check the fixture"
jest.mock("~/servers/use-server-name", () => ({ useServerName: () => "Studio" }))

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

test.each([true, false])("only the starter's own navigation sends the first prompt (user switched away: %s)", async switched => {
  const store = quietStore()
  const opened = Promise.withResolvers<void>()
  const submitDraft = jest.fn<AppState["submitDraft"]>(() => true)
  const idle = async () => undefined
  store.setState({
    connection: "online",
    projectTree: [{ id: "app", name: "app", root: "/app", worktrees: null, sessions: [] }],
    refreshNodes: idle, refreshModels: idle, refreshSetup: idle, refreshProjects: idle,
    submitDraft,
    newSession: async () => {
      await opened.promise
      router.navigate(chatHref(SELF_NODE, CHAT))
      return CHAT
    },
  })
  await renderRouter({
    _layout: () => <Stack />, index: () => null, "n/[node]/s/[session]": () => <Text>{CHAT}</Text>, inbox: () => null,
    new: () => <StoreContext value={store}><NewSession /></StoreContext>,
  })
  await act(async () => router.push("/new"))
  await fireEvent.changeText(screen.getByTestId("new-session-draft"), PROMPT)
  await fireEvent.press(screen.getByTestId("start-session"))
  if (switched) await act(async () => router.push(INBOX_ROUTE))
  await act(async () => opened.resolve())
  expect(submitDraft).toHaveBeenCalledTimes(switched ? 0 : 1)
  if (switched) expect(store.getState().drafts[CHAT]?.text).toBe(PROMPT)
})
