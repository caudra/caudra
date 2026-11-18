import { expect, jest, test } from "@jest/globals"
import { fireEvent, render, screen } from "@testing-library/react-native"

import { SELF_NODE } from "@/lib/node"
import { StoreContext, type AppState } from "@/store"
import { LoadFailure } from "~/chat/load-failure"
import { quietStore } from "~/test/quiet-store"

const SESSION = "s1"
const FAILURE = "The session could not be read"

test("Try again opens the session that failed to load", async () => {
  const store = quietStore()
  const open = jest.fn<AppState["open"]>()
  store.setState({ open })
  await render(
    <StoreContext value={store}>
      <LoadFailure failure={FAILURE} sessionId={SESSION} node={SELF_NODE} />
    </StoreContext>
  )

  expect(screen.getByText(FAILURE)).toBeOnTheScreen()
  await fireEvent.press(screen.getByTestId("chat-retry"))
  expect(open).toHaveBeenCalledWith({ id: SESSION, title: null, cwd: null, node: SELF_NODE })
})
