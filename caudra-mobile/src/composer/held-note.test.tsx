import { expect, jest, test } from "@jest/globals"
import { act, fireEvent, render, screen } from "@testing-library/react-native"

import { emptySession } from "@/chat/reducer"
import type { ChatSession, Holder } from "@/chat/types"
import type { SessionStatus } from "@/events/stream"
import { closedNotice, REOPEN } from "@/headless/composer"
import { HELD_DETAIL, heldTitle, TAKE_OVER_DETAIL, TAKE_OVER_NOW_QUESTION, TAKING_OVER } from "@/headless/held-session"
import { StoreContext, type AppState } from "@/store"
import { Composer } from "~/composer/composer"
import { CANNOT_MOVE } from "~/composer/held-note"
import { quietStore } from "~/test/quiet-store"

const SESSION = "s1"
const DIR = "/repo"
const WORKTREE = "/repo.worktrees/login"
const TITLE = "Fix the flaky test"
const HOLDER_PID = 4242
const TERMINAL: Holder = { pid: HOLDER_PID, kind: "tui", takeOver: true, listed: false }
const KEPT = "The terminal holding this session (pid 4242) did not let go of it within 10 s, so it keeps it."
const RUNNING = { promptId: null }
const NEVER = () => new Promise<void>(() => undefined)

function heldSession(holder: Holder, live: Partial<ChatSession> = {}): ChatSession {
  return { ...emptySession(SESSION, DIR), title: TITLE, readiness: "held", blockedBy: holder, ...live }
}

async function renderComposer(shown: ChatSession, takeOver: AppState["takeOver"] = NEVER, extra: Partial<AppState> = {}) {
  const store = quietStore()
  const move = jest.fn(takeOver)
  const open = jest.fn<AppState["open"]>()
  const reopen = jest.fn<AppState["reopen"]>()
  store.setState({ sessions: { [SESSION]: shown }, takeOver: move, open, reopen, ...extra })
  await render(
    <StoreContext value={store}>
      <Composer session={shown} ready={false} />
    </StoreContext>
  )
  return { store, move, open, reopen }
}

test("Move to server asks the terminal to let go once its turn ends and shows the wait", async () => {
  const { move } = await renderComposer(heldSession(TERMINAL))

  expect(screen.getByTestId("held-note")).toHaveTextContent(heldTitle(TERMINAL), { exact: false })
  expect(screen.getByTestId("held-note")).toHaveTextContent(TAKE_OVER_DETAIL, { exact: false })
  expect(screen.queryByTestId("take-over-progress")).toBeNull()
  await fireEvent.press(screen.getByTestId("take-over"))

  expect(move.mock.calls).toEqual([[SESSION, "idle"]])
  expect(screen.getByTestId("take-over-progress")).toHaveTextContent(TAKING_OVER.idle)
  expect(screen.getByTestId("take-over")).toBeDisabled()
  expect(screen.getByTestId("take-over-now")).toBeDisabled()
})

test.each([
  ["an idle terminal", heldSession(TERMINAL), {}],
  [
    "a terminal whose turn waits on an approval",
    heldSession(TERMINAL, { turn: RUNNING }),
    { statuses: { [SESSION]: { session: SESSION, state: { blocked: "permission" }, holder: "terminal", subagents: [], more: 0 } satisfies SessionStatus } },
  ],
])("Move to server now on %s asks first, Keep waiting does nothing, and only the confirmation stops the turn", async (_, shown, extra) => {
  const { move } = await renderComposer(shown, NEVER, extra)

  await fireEvent.press(screen.getByTestId("take-over-now"))
  expect(screen.getByTestId("held-note")).toHaveTextContent(TAKE_OVER_NOW_QUESTION, { exact: false })
  await fireEvent.press(screen.getByTestId("cancel-take-over-now"))
  expect(screen.queryByTestId("confirm-take-over-now")).toBeNull()
  expect(screen.queryByTestId("take-over-progress")).toBeNull()
  expect(move).not.toHaveBeenCalled()

  await fireEvent.press(screen.getByTestId("take-over-now"))
  await fireEvent.press(screen.getByTestId("confirm-take-over-now"))
  expect(move.mock.calls).toEqual([[SESSION, "now"]])
  expect(screen.getByTestId("take-over-progress")).toHaveTextContent(TAKING_OVER.now)
})

test("a move the terminal refuses shows why, keeps the session held, and may be asked again", async () => {
  const { move, store } = await renderComposer(heldSession(TERMINAL), async () => {
    throw new Error(KEPT)
  })

  await fireEvent.press(screen.getByTestId("take-over"))
  await act(async () => undefined)

  expect(screen.getByTestId("take-over-error")).toHaveTextContent(KEPT)
  expect(screen.queryByTestId("take-over-progress")).toBeNull()
  expect(screen.getByTestId("held-note")).toHaveTextContent(heldTitle(TERMINAL), { exact: false })
  expect(store.getState().sessions[SESSION]).toMatchObject({ readiness: "held", blockedBy: TERMINAL })
  expect(screen.getByTestId("prompt")).toHaveProp("editable", false)
  expect(screen.getByTestId("take-over")).toBeEnabled()
  move.mockImplementation(NEVER)
  await fireEvent.press(screen.getByTestId("take-over"))
  expect(move).toHaveBeenCalledTimes(2)
  expect(screen.queryByTestId("take-over-error")).toBeNull()
})

test.each([
  ["a process it names", HOLDER_PID],
  ["a process the platform does not name", null],
])("held by %s the server cannot ask, it says why, offers no move, and opens here again on asking", async (_, pid) => {
  const holder: Holder = { pid, kind: "process", takeOver: false, listed: false }
  const { open } = await renderComposer(heldSession(holder))

  const note = screen.getByTestId("held-note")
  expect(note).toHaveTextContent(heldTitle(holder), { exact: false })
  expect(note).toHaveTextContent(CANNOT_MOVE, { exact: false })
  expect(note).toHaveTextContent(HELD_DETAIL, { exact: false })
  expect(screen.queryByTestId("take-over")).toBeNull()
  expect(screen.queryByTestId("take-over-now")).toBeNull()
  await fireEvent.press(screen.getByTestId("open-here"))
  expect(open).toHaveBeenCalledWith(expect.objectContaining({ id: SESSION, cwd: DIR, title: TITLE }))
})

test("a session closed for a worktree removal says why and Reopen reopens it", async () => {
  const { reopen } = await renderComposer({ ...emptySession(SESSION, WORKTREE), readiness: "closed", closedFor: WORKTREE })

  expect(screen.getByTestId("closed-session")).toHaveTextContent(closedNotice(WORKTREE), { exact: false })
  expect(screen.queryByTestId("held-note")).toBeNull()
  await fireEvent.press(screen.getByRole("button", { name: REOPEN }))
  expect(reopen).toHaveBeenCalledWith(SESSION)
})
