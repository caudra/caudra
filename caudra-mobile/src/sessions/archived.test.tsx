import { afterEach, expect, jest, test } from "@jest/globals"
import { Alert, type AlertButton } from "react-native"
import { act, fireEvent, render, screen } from "@testing-library/react-native"

import type { ListedSession } from "@/sessions/api"
import { deleteEffect, deleteTitle } from "@/sessions/delete"
import { StoreContext, type AppState, type AppStore } from "@/store"
import { ArchivedSessions, DELETE, NO_ARCHIVED, RETRY_ARCHIVED, SESSION_RESTORED, UNARCHIVE } from "~/sessions/archived"
import { quietStore } from "~/test/quiet-store"

const CANCEL = "Cancel"
const REFUSAL = "Select a project to view archived sessions on this server"
const OLD: ListedSession = { id: "old", cwd: "/repo", title: "Fix the flaky test", name: "old", archivedAt: Date.UTC(2026, 10, 1) }
const OLDER: ListedSession = { id: "older", cwd: "/repo", title: "Bump the version", name: "older", archivedAt: Date.UTC(2026, 9, 1) }

jest.mock("expo-router", () => ({ router: { push: jest.fn() } }))
jest.mock("react-native-safe-area-context", () => ({ useSafeAreaInsets: () => ({ top: 0, bottom: 0, left: 0, right: 0 }) }))
jest.mock("~/servers/use-server-name", () => ({ useServerName: () => "Studio" }))
afterEach(() => { jest.restoreAllMocks() })

function answerAlert(text: string) {
  return jest.spyOn(Alert, "alert").mockImplementation((_title, _message, buttons?: AlertButton[]) => buttons?.find((button) => button.text === text)?.onPress?.())
}

async function show(rows: ListedSession[]): Promise<AppStore> {
  const store = quietStore()
  store.setState({
    showArchived: jest.fn<AppState["showArchived"]>(async () => store.setState({ archived: rows, archivedCursor: null })),
    changeSession: jest.fn<AppState["changeSession"]>(async () => {}),
    deleteSessions: jest.fn<AppState["deleteSessions"]>(async () => {}),
  })
  await render(
    <StoreContext value={store}>
      <ArchivedSessions />
    </StoreContext>
  )
  return store
}

test("lists the archived sessions once opened", async () => {
  const store = await show([OLD, OLDER])
  expect(store.getState().showArchived).toHaveBeenCalledTimes(1)
  expect(screen.getByText(OLD.title!)).toBeOnTheScreen()
  expect(screen.getByText(OLDER.title!)).toBeOnTheScreen()
})

test("says when nothing is archived", async () => {
  await show([])
  expect(screen.getByText(NO_ARCHIVED)).toBeOnTheScreen()
})

test("Unarchive restores the session with an Undo", async () => {
  const store = await show([OLD])
  await fireEvent.press(screen.getByTestId(`unarchive-${OLD.id}`))
  expect(store.getState().changeSession).toHaveBeenCalledWith(OLD, { archived: false }, SESSION_RESTORED)
})

test("Delete asks first, and Cancel keeps the session", async () => {
  const store = await show([OLD])
  const alert = answerAlert(CANCEL)
  await fireEvent.press(screen.getByTestId(`archived-more-${OLD.id}`))
  await fireEvent.press(screen.getByTestId(`delete-${OLD.id}`))
  expect(alert).toHaveBeenCalledWith(deleteTitle(1, OLD.title!), deleteEffect(1), expect.any(Array))
  expect(store.getState().deleteSessions).not.toHaveBeenCalled()
})

test("confirming Delete deletes the session", async () => {
  const store = await show([OLD])
  answerAlert(DELETE)
  await fireEvent.press(screen.getByTestId(`archived-more-${OLD.id}`))
  await fireEvent.press(screen.getByTestId(`delete-${OLD.id}`))
  expect(store.getState().deleteSessions).toHaveBeenCalledWith([OLD])
})

test("a refused list says why and offers to list again", async () => {
  const store = await show([OLD])
  await act(async () => store.setState({ archived: null, archiveError: REFUSAL }))
  expect(screen.getByText(REFUSAL)).toBeOnTheScreen()
  await fireEvent.press(screen.getByRole("button", { name: RETRY_ARCHIVED }))
  expect(store.getState().showArchived).toHaveBeenCalledTimes(2)
})

test("both actions wait while another change to the sessions is on its way", async () => {
  const store = await show([OLD])
  await act(async () => store.setState({ sessionActionBusy: true }))
  expect(screen.getByRole("button", { name: UNARCHIVE })).toBeDisabled()
  await fireEvent.press(screen.getByTestId(`archived-more-${OLD.id}`))
  expect(screen.getByTestId(`delete-${OLD.id}`)).toBeDisabled()
})
