import { afterEach, expect, jest, test } from "@jest/globals"
import { fireEvent, render, screen, within } from "@testing-library/react-native"

import { emptySession } from "@/chat/reducer"
import type { Readiness } from "@/chat/types"
import { byteLength, contextAttachment, fileMention, type Draft } from "@/composer/draft"
import { TOKENS_ESTIMATE_FEATURE } from "@/acp/tokens"
import { EDIT, LINK_NOTE, SENT_UNDER, tokensLabel, VIEW } from "@/composer/inspect"
import { StoreContext, type AppStore } from "@/store"
import { NO_CONTROLS } from "@/store/controls"
import { Composer } from "~/composer/composer"
import { DISCARD_QUESTION } from "~/composer/paste-editor"
import { quietStore } from "~/test/quiet-store"

const SESSION = "s1"
const LABEL = "Reply"
const QUOTED = "first quoted line\nsecond quoted line"
const EDITED = "only the edited line"
const MENTIONED = "src/main.rs"
const ESTIMATED = "a quote the server estimates"
const TOKENS = 1_234

jest.mock("expo-image-picker", () => ({ launchImageLibraryAsync: jest.fn(), requestCameraPermissionsAsync: jest.fn(), launchCameraAsync: jest.fn() }))
jest.mock("expo-document-picker", () => ({ getDocumentAsync: jest.fn() }))
jest.mock("react-native-safe-area-context", () => require("react-native-safe-area-context/jest/mock").default)
afterEach(() => {
  jest.clearAllMocks()
})

async function composer(draft: Draft, readiness: Readiness = "ready", prepare: (store: AppStore) => void = () => undefined): Promise<AppStore> {
  const store = quietStore()
  prepare(store)
  store.getState().setDraft(SESSION, draft)
  await render(
    <StoreContext value={store}>
      <Composer session={{ ...emptySession(SESSION, null), readiness }} ready />
    </StoreContext>
  )
  return store
}

const quoted = (): Draft => ({ text: "", attachments: [contextAttachment({ label: LABEL, text: QUOTED, source: { kind: "selection" } })] })
const attachmentsOf = (store: AppStore) => store.getState().drafts[SESSION].attachments
const sheet = () => within(screen.getByTestId("attachment-sheet"))

test("a quote opens in a sheet whose Save puts the edited text and its size into the draft", async () => {
  const store = await composer(quoted())
  await fireEvent.press(screen.getByRole("button", { name: `${EDIT} ${LABEL}` }))

  expect(sheet().getByText(`--- context:${LABEL} ---`)).toBeTruthy()
  expect(sheet().getByText(SENT_UNDER, { exact: false })).toBeTruthy()
  await fireEvent.changeText(sheet().getByTestId("attachment-text"), EDITED)
  await fireEvent.press(sheet().getByTestId("attachment-save"))

  expect(attachmentsOf(store)).toMatchObject([{ name: LABEL, text: EDITED, size: byteLength(EDITED) }])
  expect(screen.queryByTestId("attachment-sheet")).toBeNull()
})

test("closing a sheet with edits asks first, and Discard keeps the quote as it was", async () => {
  const store = await composer(quoted())
  await fireEvent.press(screen.getByRole("button", { name: `${EDIT} ${LABEL}` }))
  await fireEvent.changeText(sheet().getByTestId("attachment-text"), EDITED)

  await fireEvent.press(sheet().getByRole("button", { name: "Close" }))
  expect(sheet().getByText(DISCARD_QUESTION)).toBeTruthy()
  await fireEvent.press(sheet().getByTestId("attachment-discard"))

  expect(attachmentsOf(store)).toMatchObject([{ text: QUOTED }])
  expect(screen.queryByTestId("attachment-sheet")).toBeNull()
})

test("a file mention opens read-only, and its sheet's Remove takes it out of the draft", async () => {
  const store = await composer({ text: "", attachments: [fileMention("/project", MENTIONED)!] })
  await fireEvent.press(screen.getByRole("button", { name: `${VIEW} ${MENTIONED}` }))

  expect(sheet().getByText(LINK_NOTE)).toBeTruthy()
  expect(sheet().queryByTestId("attachment-text")).toBeNull()
  await fireEvent.press(sheet().getByTestId("attachment-remove"))

  expect(attachmentsOf(store)).toEqual([])
  expect(screen.queryByTestId("attachment-sheet")).toBeNull()
})

test("a closed chat's sheet shows the quote but neither saves nor removes it", async () => {
  await composer(quoted(), "closed")
  await fireEvent.press(screen.getByRole("button", { name: `${EDIT} ${LABEL}` }))

  expect(sheet().getByTestId("attachment-save")).toBeDisabled()
  expect(sheet().getByTestId("attachment-remove")).toBeDisabled()
})

test("a chip's own Remove takes the attachment out without opening it", async () => {
  const store = await composer(quoted())
  await fireEvent.press(screen.getByRole("button", { name: `Remove ${LABEL}` }))

  expect(attachmentsOf(store)).toEqual([])
  expect(screen.queryByTestId("attachment-sheet")).toBeNull()
})

test("the chip and the sheet show the server's estimate", async () => {
  const estimateTokens = jest.fn(async (_sessionId: string, items: unknown[]) => ({ tokens: items.map(() => TOKENS), total: TOKENS * items.length }))
  await composer({ text: "", attachments: [contextAttachment({ label: LABEL, text: ESTIMATED, source: { kind: "selection" } })] }, "ready", (store) =>
    store.setState({
      sessions: { [SESSION]: { ...emptySession(SESSION, null), readiness: "ready" } },
      sessionControls: { [SESSION]: { ...NO_CONTROLS, features: [TOKENS_ESTIMATE_FEATURE] } },
      estimateTokens
    })
  )

  expect((await screen.findByTestId("attachment-tokens")).props.children).toBe(tokensLabel(TOKENS))
  await fireEvent.press(screen.getByRole("button", { name: `${EDIT} ${LABEL}` }))
  expect(await sheet().findByText(tokensLabel(TOKENS), { exact: false })).toBeTruthy()
})
