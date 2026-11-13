import { afterEach, describe, expect, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import type { AskAnswer } from "@/acp/connection"
import { askAbout, attend } from "@/chat/attention"
import { SHOWN_LINES } from "@/chat/budget"
import { askedBy } from "@/chat/attention"
import { askPosition, AttentionSeat, NEXT_ASK } from "@/chat/attention-seat"
import { OPEN_CONVERSATION } from "@/chat/children/words"
import type { Ask, RequestId, Subagent, ToolItem, Transcript } from "@/chat/types"
import { runAt, sessionOf } from "@/test/transcript"

globalThis.IS_REACT_ACT_ENVIRONMENT = true

const CALL_ID = "call-2"
const DRAFT = "half a name"
const COMPOSER_DRAFT = "my next prompt"
const SUBAGENT = { id: "child", label: "Reviewer" } as Subagent
const ALLOW = { optionId: "allow", name: "Allow once", kind: "allow_once" } as const
const REJECT = { optionId: "reject", name: "Reject once", kind: "reject_once" } as const

const form: Ask = { kind: "form", requestId: 1, message: "Who?", schema: { type: "object", properties: { name: { type: "string", title: "Name" } } } }
const permission: Ask = { kind: "permission", requestId: 2, toolCall: { toolCallId: CALL_ID, title: "Run rm" }, options: [ALLOW, REJECT] }
/** An edit whose diff runs past a page, so a control to show more stands before its choices. */
const edit: Ask = {
  kind: "permission",
  requestId: 4,
  toolCall: { toolCallId: "call-4", title: "Edit a.ts", rawInput: { path: "a.ts", oldString: "", newString: Array.from({ length: SHOWN_LINES * 2 }, (_, line) => `line ${line}`).join("\n") } },
  options: [ALLOW, REJECT],
}
const question: Ask = { kind: "question", requestId: 3, nativeId: "q", message: "Which?", questions: [], source: null, subagentId: SUBAGENT.id }
const CHILD_SESSION = `parent/${SUBAGENT.id}`
const STREAMING_SUBAGENT = { ...SUBAGENT, childSessionId: CHILD_SESSION } as Subagent
const NESTED_CHILD = "grandchild"

/** A permission about a call the page never showed, which only its own copy of the call ties to the child `subagentId`. */
function lateAsk(subagentId: string): Ask {
  return { kind: "permission", requestId: 5, toolCall: { toolCallId: "elsewhere", title: "Run rm", _meta: { caudra: { subagentId } } }, options: [ALLOW, REJECT] }
}

const mounted: Root[] = []
afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

/** The seat over `asks` beside a composer holding a draft, and every answer it gave. */
function seat(asks: Ask[], items: Transcript["entities"] = {}, subagents: Subagent[] = [SUBAGENT], shownChild: string | null = null) {
  const answers: [RequestId, AskAnswer][] = []
  const opened: string[] = []
  const container = document.createElement("div")
  const composer = document.createElement("textarea")
  composer.value = COMPOSER_DRAFT
  document.body.append(composer, container)
  const root = createRoot(container)
  mounted.push(root)
  act(() => root.render(<AttentionSeat asks={asks} subagents={subagents} items={items} answer={(id, answer) => void answers.push([id, answer])} openChild={(id) => void opened.push(id)} shownChild={shownChild} />))
  const shown = () => container.querySelector<HTMLElement>("[data-shown=true]")!
  const press = (target: Element, key: string) => act(() => void target.dispatchEvent(new KeyboardEvent("keydown", { key, bubbles: true })))
  const openLink = () => [...container.querySelectorAll<HTMLElement>("button")].find((button) => button.textContent === OPEN_CONVERSATION)
  return { container, composer, answers, opened, shown, press, openLink }
}

describe("the attention seat", () => {
  test("shows one ask at a time, and steps through the rest", () => {
    const { container, shown } = seat([form, permission])

    expect(container.querySelector('[data-testid="ask-position"]')?.textContent).toBe(askPosition(0, 2))
    expect(shown().querySelector('[data-testid="question-card"]')).not.toBeNull()
    act(() => container.querySelector<HTMLElement>(`[aria-label="${NEXT_ASK}"]`)!.click())

    expect(container.querySelector('[data-testid="ask-position"]')?.textContent).toBe(askPosition(1, 2))
    expect(shown().querySelector('[data-testid="permission-card"]')).not.toBeNull()
  })

  test("keeps what was typed into an ask while another is shown", () => {
    const { container, shown } = seat([form, permission])
    const input = shown().querySelector("input")!
    act(() => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, DRAFT)
      input.dispatchEvent(new Event("input", { bubbles: true }))
    })

    const next = container.querySelector<HTMLElement>(`[aria-label="${NEXT_ASK}"]`)!
    act(() => next.click())
    act(() => next.click())

    expect(shown().querySelector("input")!.value).toBe(DRAFT)
  })

  test("a digit picks a choice only from inside the seat, and never from a field", () => {
    const { composer, answers, shown, press } = seat([permission])

    press(composer, "2")
    expect(answers).toEqual([])
    const field = shown().appendChild(document.createElement("input"))
    press(field, "1")
    expect(answers).toEqual([])
    press(shown().querySelector("button")!, "2")

    expect(answers).toEqual([[permission.requestId, { outcome: { outcome: "selected", optionId: REJECT.optionId } }]])
  })

  test.each<[string, Ask]>([
    ["a question's Answer", question],
    ["a call's Review", edit],
  ])("%s brings that ask forward from a queue, focuses its first choice, and the composer keeps its draft", async (_name, ask) => {
    const asks = [form, permission, question, edit]
    const { container, composer, shown } = seat(asks)
    composer.focus()

    act(() => attend(ask.requestId))
    await act(() => new Promise((done) => requestAnimationFrame(() => done(undefined))))

    expect(container.querySelector('[data-testid="ask-position"]')?.textContent).toBe(askPosition(asks.indexOf(ask), asks.length))
    expect(shown().contains(document.activeElement)).toBe(true)
    if (ask.kind === "permission") expect(document.activeElement?.getAttribute("data-kind")).toBe(ALLOW.kind)
    expect(composer.value).toBe(COMPOSER_DRAFT)
  })

  test("a call's Review finds the open ask about that call", () => {
    const asked = (settled: boolean, requestId: RequestId) => ({ type: "ask", key: `ask:${requestId}`, ask: { ...permission, requestId }, settled }) as const

    expect(askAbout(sessionOf([asked(true, 7), asked(false, 8)]), CALL_ID)).toBe(8)
    expect(askAbout(sessionOf([asked(true, 7)]), CALL_ID)).toBeUndefined()
  })

  test("names the subagent that asked a question", () => {
    const { container } = seat([question])

    expect(container.textContent).toContain(askedBy(SUBAGENT.label))
  })

  test("names the subagent whose call a permission is about, and no one for the session's own", () => {
    const call = (subagentId: string | null): ToolItem => ({
      type: "tool",
      key: `tool:${CALL_ID}`,
      id: CALL_ID,
      early: null,
      call: { title: "Run rm", toolName: "shell", kind: null, ...runAt("pending"), content: [], rawInput: null, rawOutput: null, subagentId },
    })

    expect(seat([permission], { [call(SUBAGENT.id).key]: call(SUBAGENT.id) }).container.textContent).toContain(askedBy(SUBAGENT.label))
    expect(seat([permission], { [call(null).key]: call(null) }).container.textContent).not.toContain(askedBy(SUBAGENT.label))
  })

  test("names the child whose session an ask came on, and opens its conversation", () => {
    const { container, opened, openLink } = seat([{ ...form, childSessionId: CHILD_SESSION }], {}, [STREAMING_SUBAGENT])

    expect(container.textContent).toContain(askedBy(SUBAGENT.label))
    act(() => openLink()!.click())

    expect(opened).toEqual([SUBAGENT.id])
  })

  test("after a late attach, names the child from the ask's own copy of a call the page never showed", () => {
    const { container, openLink } = seat([lateAsk(SUBAGENT.id)], {}, [STREAMING_SUBAGENT])

    expect(container.textContent).toContain(askedBy(SUBAGENT.label))
    expect(openLink()).toBeDefined()
  })

  test("a nested child's ask whose call names a child the page does not know still shows, with no one named and no link", () => {
    const { container, shown, openLink } = seat([lateAsk(NESTED_CHILD)], {}, [STREAMING_SUBAGENT])

    expect(shown().querySelector('[data-testid="permission-card"]')).not.toBeNull()
    expect(container.querySelector(".attention-asker")).toBeNull()
    expect(openLink()).toBeUndefined()
  })

  test.each<[string, string | null, boolean]>([
    ["the parent's", null, true],
    ["another child's", "another-child", true],
    ["the asking child's own", SUBAGENT.id, false],
  ])("a child's ask offers its conversation from %s view only if it is not the one shown", (_name, shownChild, offered) => {
    const { container, openLink } = seat([{ ...form, childSessionId: CHILD_SESSION }], {}, [STREAMING_SUBAGENT], shownChild)

    expect(container.textContent).toContain(askedBy(SUBAGENT.label))
    expect(openLink() !== undefined).toBe(offered)
  })

  test("a nested child's ask at the call that started it names that child and opens its delegator's conversation, where the call shows", () => {
    const nested = { id: NESTED_CHILD, label: "Test runner", childSessionId: `parent/${NESTED_CHILD}`, parentSessionId: CHILD_SESSION, parentToolCallId: CALL_ID } as Subagent
    const { container, opened, openLink } = seat([{ ...permission, childSessionId: CHILD_SESSION }], {}, [STREAMING_SUBAGENT, nested])

    expect(container.textContent).toContain(askedBy(nested.label))
    act(() => openLink()!.click())

    expect(opened).toEqual([SUBAGENT.id])
  })

  test("a child that streams no conversation of its own gets its name and no link", () => {
    const { container, openLink } = seat([lateAsk(SUBAGENT.id)])

    expect(container.textContent).toContain(askedBy(SUBAGENT.label))
    expect(openLink()).toBeUndefined()
  })
})
