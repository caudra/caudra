import { afterEach, expect, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { byteLength, contextAttachment, fileMention, type Draft } from "@/composer/draft"
import { TooltipProvider } from "#web/components/ui/tooltip"
import { CLOSE, LINK_NOTE, SENT_UNDER } from "#web/composer/attachment-inspector-dialog"
import { EDIT, VIEW } from "#web/composer/attachments"
import { Composer } from "#web/composer/composer"
import { CANCEL, REMOVE, SAVE } from "#web/composer/paste-editor-dialog"
import { StoreContext, type AppStore } from "@/store"
import { listing, opened, SESSION } from "#web/test/owner-agent"
import { clickButton, settled, typeInEditor } from "#web/test/paste-chips"

const LABEL = "Reply"
const QUOTED = "first quoted line\nsecond quoted line"
const EDITED = "only the edited line"
const MENTIONED = "src/main.rs"
const INSPECTOR = '[data-testid="attachment-inspector"]'
const roots: Root[] = []
globalThis.IS_REACT_ACT_ENVIRONMENT = true

afterEach(() => {
  for (const root of roots.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

async function composer(draft: Draft): Promise<AppStore> {
  const [store] = await opened(listing([]))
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
