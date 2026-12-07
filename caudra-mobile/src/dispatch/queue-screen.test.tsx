import { expect, jest, test } from "@jest/globals"
import { render, screen } from "@testing-library/react-native"

import { StoreContext } from "@/store"
import QueueScreen from "~/app/queue/[node]/[worktree]"
import { INVALID_QUEUE_LINK } from "~/dispatch/project-queue"
import { quietStore } from "~/test/quiet-store"
import { testNodeId } from "@/test/ids"

const NODE = testNodeId("node")
const WORKTREE = "main"

let mockParams: Record<string, string | string[]> = {}
jest.mock("expo-router", () => ({ Stack: { Screen: () => null }, router: { push: jest.fn() }, useFocusEffect: () => undefined, useLocalSearchParams: () => mockParams }))
jest.mock("~/servers/server-screen", () => ({ ServerScreen: ({ children }: { children: (connection: object) => unknown }) => children({}) }))
jest.mock("~/servers/connection-note", () => ({ ConnectionNote: () => null }))

test.each([
  ["a malformed machine", { node: "not a node", worktree: WORKTREE }],
  ["a repeated instance", { node: NODE, worktree: WORKTREE, instance: ["first", "second"] }],
])("a queue link naming %s says so and asks nothing", async (_case, params) => {
  mockParams = params
  const store = quietStore()
  const worktreeClient = jest.fn(store.getState().worktreeClient)
  store.setState({ connection: "online", worktreeClient })

  await render(
    <StoreContext value={store}>
      <QueueScreen />
    </StoreContext>,
  )

  expect(screen.getByTestId("queue-invalid")).toHaveTextContent(INVALID_QUEUE_LINK)
  expect(worktreeClient).not.toHaveBeenCalled()
})
