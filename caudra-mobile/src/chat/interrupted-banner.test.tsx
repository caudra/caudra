import { expect, test } from "@jest/globals"
import { render, screen } from "@testing-library/react-native"

import type { Interrupted } from "@/acp/meta"
import { interruptedDetail, NOT_RESUMED_TITLE, RESUMED_TITLE } from "@/chat/interrupted"
import { emptySession } from "@/chat/reducer"
import type { ChatSession } from "@/chat/types"
import { StoreContext } from "@/store"
import { Composer } from "~/composer/composer"
import { quietStore } from "~/test/quiet-store"

const SESSION = "s1"
const DIR = "/repo"
const RESUMED: Interrupted = { main: true, tasks: [], resumed: true }
const STOPPED: Interrupted = { main: false, tasks: ["task-1"], resumed: false }

async function renderComposer(interrupted: Interrupted | null) {
  const shown: ChatSession = { ...emptySession(SESSION, DIR), interrupted }
  const store = quietStore()
  store.setState({ sessions: { [SESSION]: shown } })
  await render(
    <StoreContext value={store}>
      <Composer session={shown} ready />
    </StoreContext>
  )
}

test.each([
  ["a resumed turn", RESUMED, RESUMED_TITLE],
  ["a task left stopped", STOPPED, NOT_RESUMED_TITLE],
])("a session cut off with %s says what was cut off above the composer", async (_, interrupted, title) => {
  await renderComposer(interrupted)

  expect(screen.getByTestId("interrupted-banner")).toHaveTextContent(title, { exact: false })
  expect(screen.getByTestId("interrupted-banner")).toHaveTextContent(interruptedDetail(interrupted), { exact: false })
})

test("a session nothing cut off shows no notice", async () => {
  await renderComposer(null)

  expect(screen.queryByTestId("interrupted-banner")).toBeNull()
})
