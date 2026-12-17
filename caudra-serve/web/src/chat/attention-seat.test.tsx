import { afterEach, describe, expect, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import type { AskAnswer } from "@/acp/connection"
import { BTW_FEATURE } from "@/acp/btw"
import { BTW_CLARIFY_FEATURE, BTW_TASKS_FEATURE, DEFERRED_ANSWER, questionReply, type AskedQuestion, type QuestionDelivery } from "@/acp/controls"
import {
  ADD_NOTE,
  ANSWERED_MARK,
  answeredCountText,
  ASK_ABOUT,
  asideText,
  askPosition,
  BACK,
  DEFERRED_QUESTION,
  DISMISS,
  FOLD_ASK,
  LATER,
  MORE_ASK_ACTIONS,
  NEXT_ASK,
  NO_ANSWER,
  nextUnansweredText,
  PUT_ASIDE,
  SHOW_ASIDE,
  SKIP,
  STOP_AGENT,
  SUBMIT,
  UNANSWERED_MARK,
  UNFOLD_ASK,
} from "@/chat/ask-words"
import { askAbout, askAction, ASK_KEYS, attend, type AskAction } from "#web/chat/attention"
import { clarification } from "#web/chat/clarify"
import { SHOWN_LINES } from "@/chat/budget"
import { askedBy } from "#web/chat/attention"
import { AttentionSeat } from "#web/chat/attention-seat"
import { OPEN_CONVERSATION } from "@/chat/children/words"
import type { QuestionAsk } from "@/chat/question"
import type { Ask, ChatSession, RequestId, Subagent, ToolItem, Transcript } from "@/chat/types"
import { until } from "#web/test/owner-agent"
import { quietStore, SEAT_SESSION, seated, seatSession } from "#web/test/seat"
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

const NOTE = "staging only"
const REGION: AskedQuestion = { question: "Which region?", header: "Region", options: [{ label: "eu", description: "" }], multiple: false, optional: true, default: [] }
const DEFERRABLE: QuestionDelivery = { kind: "deferrable" }

function docked(): QuestionDelivery {
  return { kind: "deferred", task_id: "task-1", docked: true }
}

/** The agent's own question, asked by the call `callId`. */
function native(requestId: number, delivery?: QuestionDelivery, callId = "call-a"): QuestionAsk {
  return { kind: "question", requestId, nativeId: `q-${requestId}`, message: "", questions: [REGION], source: null, subagentId: null, callId, ...(delivery && { delivery }) }
}

function type(field: HTMLTextAreaElement | HTMLInputElement, text: string) {
  act(() => {
    Object.getOwnPropertyDescriptor(Object.getPrototypeOf(field), "value")!.set!.call(field, text)
    field.dispatchEvent(new Event("input", { bubbles: true }))
  })
}

function keyed(target: Element, code: string, altKey = false) {
  act(() => void target.dispatchEvent(new KeyboardEvent("keydown", { code, key: code, altKey, bubbles: true, cancelable: true })))
}

/** A permission about a call the page never showed, which only its own copy of the call ties to the child `subagentId`. */
function lateAsk(subagentId: string): Ask {
  return { kind: "permission", requestId: 5, toolCall: { toolCallId: "elsewhere", title: "Run rm", _meta: { caudra: { subagentId } } }, options: [ALLOW, REJECT] }
}

function fold(container: HTMLElement): HTMLButtonElement {
  return container.querySelector<HTMLButtonElement>('[data-testid="ask-fold"]')!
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
  const store = quietStore()
  store.setState({ sessions: { [SEAT_SESSION]: seatSession(asks) } })
  act(() => root.render(seated(<AttentionSeat sessionId={SEAT_SESSION} asks={asks} subagents={subagents} items={items} answer={(id, answer) => void answers.push([id, answer])} openChild={(id) => void opened.push(id)} shownChild={shownChild} />, store)))
  const shown = () => container.querySelector<HTMLElement>("[data-shown=true]")!
  const press = (target: Element, key: string) => act(() => void target.dispatchEvent(new KeyboardEvent("keydown", { key, bubbles: true })))
  const openLink = () => [...container.querySelectorAll<HTMLElement>("button")].find((button) => button.textContent === OPEN_CONVERSATION)
  return { container, composer, answers, opened, shown, press, openLink, store }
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

  test("folding a request leaves its line, keeps what was typed, and another request shows open", () => {
    const { container, shown } = seat([form, permission])
    const next = () => act(() => container.querySelector<HTMLElement>(`[aria-label="${NEXT_ASK}"]`)!.click())
    type(shown().querySelector("input")!, DRAFT)

    act(() => container.querySelector<HTMLElement>(".attention-state")!.click())
    expect({ hidden: shown().hidden, expanded: fold(container).getAttribute("aria-expanded"), label: fold(container).getAttribute("aria-label"), line: container.querySelector(".attention-summary")?.textContent }).toEqual({
      hidden: true,
      expanded: "false",
      label: UNFOLD_ASK,
      line: form.message,
    })
    next()
    expect(shown().hidden).toBe(false)
    expect(container.querySelector(".attention-summary")).toBeNull()
    next()
    act(() => container.querySelector<HTMLElement>(".attention-summary")!.click())

    expect(shown().hidden).toBe(false)
    expect(fold(container).getAttribute("aria-label")).toBe(FOLD_ASK)
    expect(shown().querySelector("input")!.value).toBe(DRAFT)
  })

  test("a digit picks nothing from a folded request", () => {
    const { container, answers, shown, press } = seat([permission])

    act(() => fold(container).click())
    press(shown().querySelector("button")!, "2")
    expect(answers).toEqual([])
    act(() => fold(container).click())
    press(shown().querySelector("button")!, "2")

    expect(answers).toEqual([[permission.requestId, { outcome: { outcome: "selected", optionId: REJECT.optionId } }]])
  })

  test("a call's Review unfolds its folded request", () => {
    const { container, shown } = seat([permission])
    act(() => fold(container).click())

    act(() => attend(permission.requestId))

    expect(shown().hidden).toBe(false)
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

describe("a key press on an ask", () => {
  const press = (code: string, change: Partial<KeyboardEventInit> = {}, target: Element = document.createElement("button")) => {
    const event = new KeyboardEvent("keydown", { code, ...change })
    Object.defineProperty(event, "target", { value: target })
    return event
  }
  const field = () => document.createElement("input")

  test.each<[string, KeyboardEvent, boolean, boolean, AskAction | null]>([
    ["Alt+N on a button", press("KeyN", { altKey: true }), true, true, "note"],
    ["Alt+N in a text field off a Mac", press("KeyN", { altKey: true }, field()), true, false, "note"],
    ["Option+N in a text field on a Mac, which types a letter", press("KeyN", { altKey: true }, field()), true, true, null],
    ["Option+S in a text field on a Mac", press("KeyS", { altKey: true }, field()), true, true, null],
    ["Alt+N outside the seat", press("KeyN", { altKey: true }), false, false, null],
    ["F4 outside the seat", press("F4"), false, false, "later"],
    ["F2 outside the seat", press("F2"), false, false, "about"],
    ["F2 in a text field", press("F2", {}, field()), true, false, "about"],
    ["a held F4", press("F4", { repeat: true }), false, false, null],
    ["Shift+F4", press("F4", { shiftKey: true }), false, false, null],
    ["Alt+N while an input method composes", press("KeyN", { altKey: true, isComposing: true }), true, false, null],
    ["Esc in a text field", press("Escape", {}, field()), true, false, null],
  ])("%s", (_name, event, inside, mac, action) => {
    expect(askAction(event, inside, mac)).toBe(action)
  })
})

describe("a question's footer", () => {
  const button = (root: ParentNode, action: string) => root.querySelector<HTMLElement>(`[data-ask-action="${action}"]`)
  /** The item `testId` names in the ask's More actions menu, opened first, or null where the ask offers no such item. */
  const moreItem = (root: ParentNode, testId: string) => {
    const trigger = root.querySelector<HTMLElement>(`[aria-label="${MORE_ASK_ACTIONS}"]`)
    if (trigger === null) return null
    act(() => void trigger.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowDown", bubbles: true })))
    const item = document.querySelector<HTMLElement>(`[role="menu"] [data-testid="${testId}"]`)
    keyed(document.querySelector('[role="menu"]')!, "Escape")
    return item
  }
  const stop = (root: ParentNode) => moreItem(root, "ask-stop")
  const labels = (root: ParentNode) => [...root.querySelectorAll("button")].map((each) => each.textContent)

  test.each<[string, Ask, string[]]>([
    ["the agent's question it may put off", native(1, DEFERRABLE), ["Answer", ADD_NOTE, ""]],
    ["the agent's question it waits on", native(1), ["Answer", ADD_NOTE, ""]],
    ["a question put off, alone", native(1, docked()), ["Answer", PUT_ASIDE, ADD_NOTE]],
    ["a server's form", { ...native(1, DEFERRABLE), source: { source: "mcp", server: "shell", message: "Pick" } }, ["Answer", "Decline", ""]],
    ["a secret", { ...native(1), questions: [{ ...REGION, options: [], answer: { kind: "secret", name: "TOKEN" } }] }, ["Save", "Decline"]],
    ["an MCP form", form, ["Answer", SKIP, ""]],
  ])("of %s offers only its own actions", (_name, ask, offered) => {
    const { shown } = seat([ask])

    expect(labels(shown())).toEqual(offered)
  })

  test.each<[string, string[], Ask, boolean]>([
    ["the agent's question where the session takes a side question about it", [BTW_CLARIFY_FEATURE], native(1), true],
    ["an MCP form where the session takes a side question about it", [BTW_CLARIFY_FEATURE], form, true],
    ["the agent's question where the session takes none", [BTW_FEATURE], native(1), false],
    ["a secret", [BTW_CLARIFY_FEATURE], { ...native(1), questions: [{ ...REGION, options: [], answer: { kind: "secret", name: "TOKEN" } }] }, false],
  ])("%s offers Ask about this: %p", (_name, features, ask, offered) => {
    const { shown, store } = seat([ask])
    act(() => store.getState().patchControls(SEAT_SESSION, { features }))

    expect(shown().querySelector('button[data-testid="ask-about"]')?.textContent).toBe(offered ? ASK_ABOUT : undefined)
    expect(shown().querySelector('[data-testid="ask-keys"]')?.textContent?.includes(ASK_KEYS.about.label) ?? false).toBe(offered)
  })

  test.each<[string, QuestionAsk, string[], string | undefined]>([
    ["the main agent's question, over the conversation", native(1), [BTW_CLARIFY_FEATURE, BTW_TASKS_FEATURE], undefined],
    ["a subagent's question, over its task", { ...native(1), subagentId: SUBAGENT.id }, [BTW_CLARIFY_FEATURE, BTW_TASKS_FEATURE], SUBAGENT.id],
    ["a subagent's question where the session asks no task", { ...native(1), subagentId: SUBAGENT.id }, [BTW_CLARIFY_FEATURE], undefined],
  ])("F2 from anywhere on the page opens the side question about %s", (_name, ask, features, taskId) => {
    const { composer, store } = seat([ask])
    act(() => {
      store.getState().patchControls(SEAT_SESSION, { features })
      store.setState({ activeSessionId: SEAT_SESSION })
    })

    composer.focus()
    keyed(composer, "F2")

    expect(document.activeElement).toBe(composer)
    expect(store.getState().btwOpen).toBe(SEAT_SESSION)
    expect(store.getState().btwAbout).toEqual({
      requestId: ask.requestId,
      context: clarification(ask)!,
      ...(taskId !== undefined && { taskId }),
      questions: [{ labels: REGION.options.map((option) => option.label), multiple: false, typed: false }],
    })
  })

  test("offers Stop agent only while the run goes on", () => {
    const { shown, store } = seat([native(1)])
    expect(stop(shown())).toBeNull()

    act(() => store.setState({ sessions: { [SEAT_SESSION]: seatSession([native(1)], [{ type: "turn-started", promptId: "p1" }]) } }))

    expect(stop(shown())?.textContent).toBe(STOP_AGENT + ASK_KEYS.stop.label)
  })

  test("a child's question offers Stop agent while that child works, whatever the session's run, and stops that child", async () => {
    const asked = { ...native(1), subagentId: SUBAGENT.id }
    const stops: [string, RequestId, string | null][] = []
    const { shown, store } = seat([asked])
    act(() => store.setState({ stopFromAsk: (...args) => void stops.push(args) }))
    expect(stop(shown())).toBeNull()

    const working = { ...seatSession([asked]), readiness: "ready", subagents: [{ ...SUBAGENT, state: "working" }] } as ChatSession
    act(() => store.setState({ sessions: { [SEAT_SESSION]: working } }))
    const trigger = shown().querySelector<HTMLElement>(`[aria-label="${MORE_ASK_ACTIONS}"]`)!
    act(() => void trigger.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowDown", bubbles: true })))
    act(() => document.querySelector<HTMLElement>('[data-testid="ask-stop"]')!.click())
    await until(() => stops.length > 0)

    expect(stops).toEqual([[SEAT_SESSION, asked.requestId, SUBAGENT.id]])
    expect(document.activeElement).toBe(trigger)
  })

  test("Esc dismisses a server's form only from inside it, never from the seat's own controls, and Skip refuses it", () => {
    const { container, shown, answers } = seat([form, permission])

    keyed(container.querySelector(`[aria-label="${NEXT_ASK}"]`)!, "Escape")
    expect(answers).toEqual([])
    keyed(shown().querySelector("button")!, "Escape")
    act(() => [...shown().querySelectorAll("button")].find((each) => each.textContent === SKIP)!.click())

    expect(answers).toEqual([
      [form.requestId, { action: "cancel" }],
      [form.requestId, { action: "decline" }],
    ])
  })

  test("Later and Dismiss move to More with their shortcuts", () => {
    const { shown, answers } = seat([native(1, DEFERRABLE)])
    expect(moreItem(shown(), "ask-later")?.textContent).toBe(LATER + ASK_KEYS.later.label)
    expect(moreItem(shown(), "ask-dismiss")?.textContent).toBe(DISMISS + ASK_KEYS.dismiss.label)
    expect(answers).toEqual([])
  })

  test("Later puts the question off, and Dismiss sends the note with the dismissal", () => {
    const { shown, answers } = seat([native(1, DEFERRABLE)])

    act(() => button(shown(), "later")!.click())
    act(() => button(shown(), "note")!.click())
    type(shown().querySelector("textarea")!, NOTE)
    act(() => button(shown(), "dismiss")!.click())

    expect(answers).toEqual([
      [1, DEFERRED_ANSWER],
      [1, questionReply(null, NOTE)],
    ])
  })

  test("Next steps through the questions put off, and Put aside hides them, picks kept, until shown", () => {
    const { container, shown } = seat([native(1, docked()), native(2, docked(), "call-b")])
    const region = () => shown().querySelector<HTMLInputElement>('input[type="radio"]')!

    expect(container.textContent).toContain(DEFERRED_QUESTION)
    act(() => region().click())
    act(() => button(shown(), "later")!.click())
    expect(region().checked).toBe(false)
    act(() => button(shown(), "later")!.click())
    expect(region().checked).toBe(true)

    act(() => button(shown(), "dismiss")!.click())
    expect(container.querySelector('[data-testid="question-card"]')).toBeNull()
    expect(container.textContent).toContain(asideText(2))
    act(() => [...container.querySelectorAll("button")].find((each) => each.textContent === SHOW_ASIDE)!.click())

    expect(region().checked).toBe(true)
  })

  test("a question's Answer in the transcript brings it back from aside", () => {
    const ask = native(1, docked())
    const { container, store } = seat([ask])
    act(() => store.getState().editAsk(SEAT_SESSION, "call-a", { answers: [{ picked: [], typed: "" }], note: "", noting: false, aside: true }))
    expect(container.querySelector('[data-testid="question-card"]')).toBeNull()

    act(() => attend(ask.requestId))

    expect(container.querySelector('[data-testid="question-card"]')).not.toBeNull()
  })

  describe("a form of several questions", () => {
    const RELEASE: AskedQuestion = { ...REGION, question: "Release name?", header: "Release", options: [{ label: "Aurora", description: "" }] }
    const EXTRA: AskedQuestion = { ...REGION, question: "Anything else?", header: "Extra", options: [{ label: "No", description: "" }] }
    const several = (): QuestionAsk => ({ ...native(1), questions: [REGION, RELEASE, EXTRA] })
    const fields = (shown: HTMLElement) => [...shown.querySelectorAll("fieldset")]
    const choose = (shown: HTMLElement, index: number) => act(() => fields(shown)[index].querySelector<HTMLInputElement>('input[type="radio"]')!.click())
    const other = (shown: HTMLElement, index: number) => fields(shown)[index].querySelector<HTMLInputElement>('input[type="text"]')!
    const testId = (shown: HTMLElement, id: string) => shown.querySelector<HTMLElement>(`[data-testid="${id}"]`)
    const enter = (target: Element) => act(() => void target.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true })))

    test("counts and marks the answered questions, and its main button goes to the first one without an answer", () => {
      const { shown, answers } = seat([several()])
      expect(testId(shown(), "ask-progress")?.textContent).toBe(answeredCountText(0, 3))

      choose(shown(), 0)
      act(() => testId(shown(), "ask-next-unanswered")!.click())

      expect(testId(shown(), "ask-progress")?.textContent).toBe(answeredCountText(1, 3))
      expect(fields(shown()).map((field) => field.querySelector("legend [role=img]")?.getAttribute("aria-label"))).toEqual([ANSWERED_MARK, UNANSWERED_MARK, UNANSWERED_MARK])
      expect(testId(shown(), "ask-next-unanswered")?.textContent).toBe(nextUnansweredText(2))
      expect(document.activeElement === fields(shown())[1].querySelector("input")).toBe(true)
      expect(answers).toEqual([])
    })

    test("Enter in a field goes to the next question without an answer, and sends once none is left", () => {
      const { shown, answers } = seat([several()])

      type(other(shown(), 0), DRAFT)
      enter(other(shown(), 0))
      expect(document.activeElement === fields(shown())[1].querySelector("input")).toBe(true)
      expect(answers).toEqual([])
      choose(shown(), 1)
      choose(shown(), 2)
      enter(other(shown(), 0))

      expect(answers).toEqual([[1, questionReply([[DRAFT], ["Aurora"], ["No"]], "")]])
    })

    test("Send anyway shows what would go, Esc and Back return to the form, and Send sends the unanswered ones empty", () => {
      const { shown, answers } = seat([several()])
      choose(shown(), 0)
      const review = () => testId(shown(), "ask-review")

      act(() => testId(shown(), "ask-send-anyway")!.click())
      expect([...review()!.querySelectorAll("dd")].map((answer) => answer.textContent)).toEqual(["eu", NO_ANSWER, NO_ANSWER])
      keyed(testId(shown(), "ask-send")!, "Escape")
      expect(review()).toBeNull()
      act(() => testId(shown(), "ask-send-anyway")!.click())
      act(() => [...shown().querySelectorAll("button")].find((each) => each.textContent === BACK)!.click())
      expect(review()).toBeNull()
      expect(answers).toEqual([])
      act(() => testId(shown(), "ask-send-anyway")!.click())
      act(() => testId(shown(), "ask-send")!.click())

      expect(answers).toEqual([[1, questionReply([["eu"], [], []], "")]])
    })

    test("a lone question keeps its one Answer and no count", () => {
      const { shown } = seat([native(1)])

      expect(testId(shown(), "ask-progress")).toBeNull()
      expect(shown().querySelector("legend [role=img]")).toBeNull()
      expect(shown().querySelector('button[type="submit"]')?.textContent).toBe(SUBMIT)
    })
  })

  test("F4 puts the question off from anywhere on the page, the rest of the keys only from inside the seat", () => {
    const { composer, shown, answers, store } = seat([native(1, DEFERRABLE)])
    act(() => store.setState({ activeSessionId: SEAT_SESSION }))

    keyed(composer, "KeyN", true)
    keyed(composer, "Escape")
    expect(shown().querySelector("textarea")).toBeNull()
    expect(answers).toEqual([])

    keyed(shown().querySelector("button")!, "KeyN", true)
    const note = shown().querySelector("textarea")!
    keyed(note, "Escape")
    expect(shown().querySelector("textarea")).toBeNull()
    keyed(shown().querySelector('input[type="text"]')!, "Escape")
    expect(answers).toEqual([])

    keyed(composer, "F4")
    expect(answers).toEqual([[1, DEFERRED_ANSWER]])
    keyed(shown().querySelector("button")!, "Escape")
    expect(answers).toEqual([
      [1, DEFERRED_ANSWER],
      [1, questionReply(null)],
    ])
  })
})
