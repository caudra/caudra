import { expect, jest, test } from "@jest/globals"
import { act, render, screen } from "@testing-library/react-native"

import type { SessionStatus } from "@/events/stream"
import type { ListedSession } from "@/sessions/api"
import { StoreContext } from "@/store"
import { ALL_ANSWERED, NextBlocked } from "~/sessions/next-blocked"
import { quietStore } from "~/test/quiet-store"

const SHOWN: ListedSession = { id: "shown", cwd: "/repo", title: "Rotate the keys", name: "shown" }
const OTHER: ListedSession = { id: "other", cwd: "/repo", title: "Ship the release", name: "other" }

jest.mock("expo-router", () => ({ router: { replace: jest.fn() } }))

function blocked(session: string): SessionStatus {
  return { session, state: { blocked: "permission" }, subagents: [], more: 0, holder: "server" }
}

function idle(session: string): SessionStatus {
  return { session, state: "idle", subagents: [], more: 0, holder: "server" }
}

test("nothing shows while the shown session still waits", async () => {
  const store = quietStore()
  store.setState({ listed: [SHOWN, OTHER], statuses: { [SHOWN.id]: blocked(SHOWN.id), [OTHER.id]: blocked(OTHER.id) } })
  await render(
    <StoreContext value={store}>
      <NextBlocked sessionId={SHOWN.id} />
    </StoreContext>
  )

  expect(screen.queryByTestId("next-blocked")).toBeNull()
  expect(screen.queryByTestId("next-blocked-none")).toBeNull()
})

test("once answered, it offers the next session that waits, and when none does it says so", async () => {
  const store = quietStore()
  store.setState({ listed: [SHOWN, OTHER], statuses: { [SHOWN.id]: blocked(SHOWN.id), [OTHER.id]: blocked(OTHER.id) } })
  await render(
    <StoreContext value={store}>
      <NextBlocked sessionId={SHOWN.id} />
    </StoreContext>
  )

  await act(async () => store.setState((state) => ({ statuses: { ...state.statuses, [SHOWN.id]: idle(SHOWN.id) } })))
  expect(screen.getByTestId("next-blocked")).toHaveTextContent(OTHER.title!, { exact: false })

  await act(async () => store.setState((state) => ({ statuses: { ...state.statuses, [OTHER.id]: idle(OTHER.id) } })))
  expect(screen.getByTestId("next-blocked-none")).toHaveTextContent(ALL_ANSWERED)
})
