import { afterEach, expect, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { byteLength, contextAttachment, fileMention, type Draft } from "@/composer/draft"
import { TooltipProvider } from "#web/components/ui/tooltip"
import { EDIT, LINK_NOTE, SENT_UNDER, tokensLabel, VIEW } from "@/composer/inspect"
import { TOKENS_ESTIMATE, TOKENS_ESTIMATE_FEATURE } from "@/acp/tokens"
import { CLOSE } from "#web/composer/attachment-inspector-dialog"
import { Composer } from "#web/composer/composer"
import { CANCEL, REMOVE, SAVE } from "#web/composer/paste-editor-dialog"
import { StoreContext, type AppStore } from "@/store"
import { listing, opened, SESSION, type OwnerAgent } from "#web/test/owner-agent"
import { clickButton, settled, typeInEditor } from "#web/test/paste-chips"

const LABEL = "Reply"
const QUOTED = "first quoted line\nsecond quoted line"
const EDITED = "only the edited line"
const MENTIONED = "src/main.rs"
const INSPECTOR = '[data-testid="attachment-inspector"]'
const CHIP_TOKENS = '[data-testid="attachment-tokens"]'
const ESTIMATED = "a quote the server estimates"
const EDITED_ESTIMATE = "an edit the server estimates again"
const TOKENS = 1_234
const roots: Root[] = []
globalThis.IS_REACT_ACT_ENVIRONMENT = true

afterEach(() => {
  for (const root of roots.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

async function composer(draft: Draft, agent: OwnerAgent = listing([])): Promise<AppStore> {
  const [store] = await opened(agent)
  store.getState().setDraft(SESSION, draft)
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  roots.push(root)
  act(() =>
    root.render(
      <StoreContext.Provider value={store}>
        <TooltipProvider>
          <Composer session={store.getState().sessions[SESSION]} ready />
        </TooltipProvider>
      </StoreContext.Provider>
    )
  )
  return store
}

async function inspect(name: string, editable: boolean) {
  const button = document.querySelector<HTMLButtonElement>(`button[aria-label="${editable ? EDIT : VIEW} ${name}"]`)!
  act(() => button.click())
  await settled(() => document.querySelector(INSPECTOR) !== null)
}

const quoted = () => ({ text: "", attachments: [contextAttachment({ label: LABEL, text: QUOTED, source: { kind: "selection" } })] })
const attachmentsOf = (store: AppStore) => store.getState().drafts[SESSION].attachments

test("Save puts the edited quote and its size into the draft", async () => {
  const store = await composer(quoted())
  await inspect(LABEL, true)
  await settled(() => document.querySelector(`[aria-label="${LABEL}"]`) !== null)

  expect(document.querySelector(INSPECTOR)?.textContent).toContain(`${SENT_UNDER} --- context:${LABEL} ---`)
  typeInEditor(EDITED, LABEL)
  clickButton(SAVE)

  expect(attachmentsOf(store)).toMatchObject([{ name: LABEL, text: EDITED, size: byteLength(EDITED) }])
  await settled(() => document.querySelector(INSPECTOR) === null)
})

test.each([
  [CANCEL, [QUOTED]],
  [REMOVE, []]
])("%s throws the edit away", async (action, texts) => {
  const store = await composer(quoted())
  await inspect(LABEL, true)
  await settled(() => document.querySelector(`[aria-label="${LABEL}"]`) !== null)

  typeInEditor(EDITED, LABEL)
  clickButton(action)

  await settled(() => document.querySelector(INSPECTOR) === null && attachmentsOf(store).length === texts.length)
  expect(attachmentsOf(store).map((item) => item.kind === "context" && item.text)).toEqual(texts)
})

test("a file mention opens read-only, saying the agent reads the file itself", async () => {
  const store = await composer({ text: "", attachments: [fileMention("/project", MENTIONED)!] })
  await inspect(MENTIONED, false)

  expect(document.querySelector(INSPECTOR)?.textContent).toContain(LINK_NOTE)
  clickButton(CLOSE)

  await settled(() => document.querySelector(INSPECTOR) === null)
  expect(attachmentsOf(store)).toHaveLength(1)
})

function estimating(): OwnerAgent {
  const agent = listing([TOKENS_ESTIMATE_FEATURE])
  agent.answers[TOKENS_ESTIMATE] = (params: { items: unknown[] }) => ({ tokens: params.items.map(() => TOKENS), total: TOKENS * params.items.length })
  return agent
}

test("the chip and the inspector show the server's estimate, and an edit is estimated again", async () => {
  const agent = estimating()
  await composer({ text: "", attachments: [contextAttachment({ label: LABEL, text: ESTIMATED, source: { kind: "selection" } })] }, agent)

  await settled(() => document.querySelector(CHIP_TOKENS) !== null)
  expect(document.querySelector(CHIP_TOKENS)?.textContent).toContain(tokensLabel(TOKENS))
  await inspect(LABEL, true)
  await settled(() => document.querySelector(INSPECTOR)?.textContent?.includes(tokensLabel(TOKENS)) === true)
  typeInEditor(EDITED_ESTIMATE, LABEL)

  await settled(() => agent.requests(TOKENS_ESTIMATE).some((params) => JSON.stringify(params).includes(EDITED_ESTIMATE)))
})

test("a server that cannot estimate is not asked, and shows no estimate", async () => {
  const agent = listing([])
  await composer(quoted(), agent)
  await inspect(LABEL, true)

  expect(document.querySelector(CHIP_TOKENS)).toBeNull()
  expect(agent.requests(TOKENS_ESTIMATE)).toEqual([])
})
