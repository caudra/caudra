import { expect, jest, test } from "@jest/globals"
import { fireEvent, render, screen } from "@testing-library/react-native"

import { emptySession } from "@/chat/reducer"
import type { ChatSession, Readiness } from "@/chat/types"
import { MENU_LABELS, NEXT_LABEL, SEND_DELIVERY, SEND_LABEL } from "@/composer/send-keys"
import { StoreContext, type AppState } from "@/store"
import { Composer, LOCKED_TEXT } from "~/composer/composer"
import { quietStore } from "~/test/quiet-store"

const SESSION = "s1"
const PROMPT = "Explain the failing test"
const RUNNING = { promptId: null }
const LOCKED: Readiness[] = ["held", "closed"]

function session(readiness: Readiness, turn: ChatSession["turn"] = null): ChatSession {
  return { ...emptySession(SESSION, null), readiness, turn }
}

async function renderComposer(shown: ChatSession, store = quietStore()) {
  await render(
    <StoreContext value={store}>
      <Composer session={shown} ready={shown.readiness === "ready"} />
    </StoreContext>
  )
}

test.each(LOCKED)("a %s session says why it takes no text and offers only a disabled Send", async (readiness) => {
  await renderComposer(session(readiness, RUNNING))

  const prompt = screen.getByTestId("prompt")
  expect(prompt).toHaveProp("editable", false)
  expect(prompt).toHaveProp("placeholder", LOCKED_TEXT[readiness])
  expect(screen.queryByTestId("stop")).toBeNull()
  expect(screen.queryByTestId("guide")).toBeNull()
  expect(screen.getByTestId("send")).toBeDisabled()
})

test("an idle session offers Send alone", async () => {
  await renderComposer(session("ready"))

  expect(screen.getByTestId("prompt")).toHaveProp("editable", true)
  expect(screen.getByTestId("send")).toHaveAccessibleName(SEND_LABEL)
  expect(screen.queryByTestId("stop")).toBeNull()
  expect(screen.queryByTestId("guide")).toBeNull()
})

test("a running session offers Stop, Guide, and Next, and Stop stops it", async () => {
  const store = quietStore()
  const stop = jest.fn<AppState["stop"]>()
  store.setState({ stop })
  await renderComposer(session("ready", RUNNING), store)

  expect(screen.getByTestId("guide")).toHaveAccessibleName(MENU_LABELS.guide)
  expect(screen.getByTestId("send")).toHaveAccessibleName(NEXT_LABEL)
  await fireEvent.press(screen.getByTestId("stop"))
  expect(stop).toHaveBeenCalledWith(SESSION)
})

test("Send hands the typed prompt to the store", async () => {
  const store = quietStore()
  const submitDraft = jest.fn<AppState["submitDraft"]>(() => true)
  store.setState({ submitDraft })
  await renderComposer(session("ready"), store)

  expect(screen.getByTestId("send")).toBeDisabled()
  await fireEvent.changeText(screen.getByTestId("prompt"), PROMPT)
  await fireEvent.press(screen.getByTestId("send"))
  expect(submitDraft).toHaveBeenCalledWith(SESSION, expect.objectContaining({ text: PROMPT }), SEND_DELIVERY.next)
})
