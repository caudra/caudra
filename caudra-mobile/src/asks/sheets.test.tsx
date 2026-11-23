import { expect, jest, test } from "@jest/globals"
import { fireEvent, render, screen, within } from "@testing-library/react-native"
import { Text } from "react-native"

import { DECLINE, DONE, NEXT_ASK, QUESTION, SAVE, SECRET_REQUESTED, SKIP, SUBMIT } from "@/chat/ask-words"
import type { QuestionAsk } from "@/chat/question"
import type { Ask } from "@/chat/types"
import { StoreContext } from "@/store"
import { quietStore } from "~/test/quiet-store"
import { AttentionSeat } from "./attention"
import { BottomSheet } from "./controls"

jest.mock("react-native-safe-area-context", () => require("react-native-safe-area-context/jest/mock").default)
jest.mock("expo-router", () => ({ ...jest.requireActual<object>("expo-router"), useIsFocused: () => true }))

const field = { header: "Color", question: "Choose a color", options: [{ label: "Blue", description: "" }], multiple: false, optional: false, default: [] }
const question: QuestionAsk = { kind: "question", requestId: 1, nativeId: "q", message: "", source: null, subagentId: null, questions: [field] }
const form: Ask = { kind: "form", requestId: 2, message: "Name the project", schema: { type: "object", properties: { project: { type: "string", title: "Project" } } } }

async function open(...asks: Ask[]) {
  await render(<StoreContext value={quietStore()}><AttentionSeat sessionId="session" asks={asks} writable>{null}</AttentionSeat></StoreContext>)
}

function expectLayout(evidence: string, ...actions: string[]) {
  const body = screen.getByTestId("sheet-body")
  const footer = screen.getByTestId("sheet-footer")
  expect(body.type).toMatch(/ScrollView$/)
  expect(screen.container.queryAll(node => node.type === body.type)).toHaveLength(1)
  expect(within(body).getByText(evidence)).toBeOnTheScreen()
  expect(body).not.toContainElement(footer)
  for (const name of actions) expect(within(footer).getByRole("button", { name })).toBeOnTheScreen()
}

test("only the body scrolls and the visible close button calls onClose", async () => {
  const close = jest.fn()
  await render(<BottomSheet visible testID="example" onClose={close} header={<Text>Title</Text>} footer={<Text>Action</Text>}><Text>Content</Text></BottomSheet>)
  const body = screen.getByTestId("sheet-body")
  expect(body.type).toMatch(/ScrollView$/)
  expect(body).toContainElement(screen.getByText("Content"))
  for (const text of ["Title", "Action"]) expect(body).not.toContainElement(screen.getByText(text))
  const header = within(screen.getByTestId("sheet-header"))
  expect(header.getByText("Title")).toBeOnTheScreen()
  await fireEvent.press(header.getByRole("button", { name: "Close" }))
  expect(close).toHaveBeenCalledTimes(1)
})

test("the pinned ask stepper switches from question fields to form fields and their submit actions", async () => {
  await open(question, form)
  const header = within(screen.getByTestId("sheet-header"))
  expect(header.getByText(QUESTION)).toBeOnTheScreen()
  expect(header.getByTestId("ask-position")).toBeOnTheScreen()
  expectLayout(field.question, SUBMIT)
  await fireEvent.press(header.getByRole("button", { name: NEXT_ASK }))
  expectLayout(form.message, SUBMIT, SKIP)
  expect(within(screen.getByTestId("sheet-body")).getByLabelText("Project")).toBeOnTheScreen()
})

test("secret and link questions keep their own actions outside the evidence", async () => {
  const url = "https://example.test/review"
  await open({ ...question, questions: [{ ...field, answer: { kind: "secret", name: "COLOR" } }] },
    { ...question, requestId: 2, nativeId: "link", questions: [], source: { source: "mcp", server: "test", message: "Review", url } })
  expectLayout(field.question, SAVE, DECLINE)
  expect(within(screen.getByTestId("sheet-header")).getByText(SECRET_REQUESTED)).toBeOnTheScreen()
  await fireEvent.press(screen.getByRole("button", { name: NEXT_ASK }))
  expectLayout(`Open ${url}`, DONE, DECLINE)
})
