import { expect, jest, test } from "@jest/globals"
import { act, render, screen } from "@testing-library/react-native"

import type { ListedSession } from "@/sessions/api"
import { StoreContext } from "@/store"
import { savedCopyText } from "~/servers/saved-copy-note"
import { SessionList } from "~/sessions/session-list"
import { quietStore } from "~/test/quiet-store"

const SAVED_AT = Date.UTC(2026, 10, 18, 9, 30)
const SAVED: ListedSession = { id: "saved", cwd: "/repo", title: "Fix the flaky test", name: "saved" }
const LIVE: ListedSession = { id: "live", cwd: "/repo", title: "Ship the release", name: "live" }
const CONNECTION = { wake: async () => undefined }

jest.mock("expo-router", () => ({ router: { push: jest.fn() } }))

test("before the server lists its sessions, the list shows the saved copy and says so, until the server's own list replaces it", async () => {
  const store = quietStore()
  store.setState({ listed: null, savedCopy: { savedAt: SAVED_AT, listed: [SAVED], transcripts: [] } })
  await render(
    <StoreContext value={store}>
      <SessionList connection={CONNECTION} />
    </StoreContext>
  )

  expect(screen.getByTestId("saved-copy")).toHaveTextContent(savedCopyText(SAVED_AT))
  expect(screen.getByTestId(`session-${SAVED.id}`)).toBeOnTheScreen()

  await act(async () => store.setState({ listed: [LIVE] }))
  expect(screen.queryByTestId("saved-copy")).toBeNull()
  expect(screen.queryByTestId(`session-${SAVED.id}`)).toBeNull()
  expect(screen.getByTestId(`session-${LIVE.id}`)).toBeOnTheScreen()
})

test("with no saved copy, the list waits for the server", async () => {
  await render(
    <StoreContext value={quietStore()}>
      <SessionList connection={CONNECTION} />
    </StoreContext>
  )

  expect(screen.queryByTestId("saved-copy")).toBeNull()
  expect(screen.queryByTestId("start-first-session")).toBeNull()
})
