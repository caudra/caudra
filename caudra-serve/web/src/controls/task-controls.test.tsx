import { afterEach, expect, mock, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { ASK_FIELD, AskAboutTaskField } from "#web/controls/task-controls"
import { quietStore, seated, SEAT_SESSION } from "#web/test/seat"

const TASK = "tsk_child"
const QUESTION = "Which tests failed?"

globalThis.IS_REACT_ACT_ENVIRONMENT = true
let root: Root
afterEach(() => act(() => root.unmount()))

test.each(["Enter", "click"])("%s asks once about the task without submitting the surrounding form", async (method) => {
  const store = quietStore()
  const btwAsk = mock(async () => ({ asideId: "aside" }))
  store.setState({ btwAsk })
  const form = document.createElement("form")
  const submit = mock((event: Event) => event.preventDefault())
  form.addEventListener("submit", submit)
  root = createRoot(form)
  const show = (ready: boolean) => act(() => root.render(seated(<AskAboutTaskField sessionId={SEAT_SESSION} taskId={TASK} ready={ready} />, store)))
  show(false)
  const field = form.querySelector<HTMLTextAreaElement>(`[aria-label="${ASK_FIELD}"]`)!
  const button = form.querySelector("button")!
  const enter = (options: KeyboardEventInit = {}) => field.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true, ...options }))
  const write = () => act(() => {
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!.call(field, ` ${QUESTION} `)
    field.dispatchEvent(new Event("input", { bubbles: true }))
  })

  write()
  expect(button.disabled).toBe(true)
  act(() => { enter() })
  show(true)
  expect(button.disabled).toBe(false)
  for (const options of [{ shiftKey: true }, { isComposing: true }]) {
    act(() => { expect(enter(options)).toBe(true) })
  }
  expect(btwAsk).not.toHaveBeenCalled()

  await act(async () => {
    if (method === "Enter") enter()
    else button.click()
    enter()
  })
  expect(field.value).toBe("")
  expect(store.getState().btwOpen).toBe(SEAT_SESSION)
  write()
  expect(button.disabled).toBe(true)
  act(() => { enter() })
  expect(btwAsk).toHaveBeenCalledTimes(1)
  expect(store.getState().btwThreads[SEAT_SESSION]?.exchanges[0]).toMatchObject({ question: QUESTION, taskId: TASK })
  expect(submit).not.toHaveBeenCalled()
})
