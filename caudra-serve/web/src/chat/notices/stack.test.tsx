import { afterEach, expect, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { NOTICE_HEADING, NOTICES_HEADING, SECTION_BREAK, viewLabel } from "@/chat/copy-markdown"
import { NOTICES_NOUN } from "@/chat/observation"
import { MESSAGE_LIST, selectionMarkdown } from "#web/chat/selection-markdown"
import { deriveRows } from "@/chat/timeline"
import { TimelineItem } from "#web/chat/timeline-row"
import { fixedTranscript, TranscriptContext } from "@/chat/transcript"
import type { ChatItem, NoticeItem } from "@/chat/types"
import { sessionOf } from "@/test/transcript"

globalThis.IS_REACT_ACT_ENVIRONMENT = true

const TITLES = ["Environment", "Model favorites", "MCP servers", "Build Mode"]
const BODY = "Details"
const STACK = '[data-testid="notice-group"]'
const NOTICE = '[data-testid="notice"]'

let root: Root | null = null
/** Each test's notices have keys of their own, since a stack stays open by its key. */
let minted = 0

const URGENT = "Autopilot engaged"
const FAILED = "The model refused the request."

const notice = (title: string): NoticeItem => ({ type: "notice", key: `notice:${minted++}`, text: `<system-reminder>\n# ${title}\n\n${BODY}\n</system-reminder>`, tone: "info", observation: true })

/** A turn that opened with `items` (quiet notices by title), drawn as the timeline draws it. */
async function timeline(items: readonly (string | ChatItem)[]): Promise<HTMLElement> {
  const session = sessionOf([{ type: "message", key: "user:u1", role: "user", text: "Hi" }, ...items.map((item) => (typeof item === "string" ? notice(item) : item))])
  const rows = deriveRows(null, session).rows
  const host = document.createElement("div")
  host.setAttribute(MESSAGE_LIST, "")
  document.body.append(host)
  root = createRoot(host)
  await act(async () =>
    root!.render(
      <TranscriptContext value={fixedTranscript(session)}>
        {rows.map((row, index) => (
          <div key={row.key} data-row-key={row.key} data-row-index={index} data-kind={row.kind}>
            <TimelineItem row={row} />
          </div>
        ))}
      </TranscriptContext>
    )
  )
  return host
}

function stackOnly(host: HTMLElement): Range {
  const range = document.createRange()
  range.selectNodeContents(host.querySelector('[data-kind="notice-group"]')!)
  return range
}

afterEach(() => {
  act(() => root?.unmount())
  root = null
  document.body.replaceChildren()
})

test("a run of notices folds into one stack that only counts them, and opens to each as an item of its own", async () => {
  const host = await timeline(TITLES)
  const stack = host.querySelector(STACK)!
  const toggle = stack.querySelector("button")!

  expect(host.querySelectorAll(STACK)).toHaveLength(1)
  expect(stack.querySelectorAll(NOTICE)).toHaveLength(0)
  expect(stack.getAttribute("data-layers")).toBe("2")
  expect(stack.textContent).toBe(`${TITLES.length} ${NOTICES_NOUN}`)
  expect(toggle.getAttribute("aria-expanded")).toBe("false")

  await act(async () => toggle.click())

  expect(stack.getAttribute("data-open")).toBe("true")
  expect(toggle.getAttribute("aria-expanded")).toBe("true")
  const list = document.getElementById(toggle.getAttribute("aria-controls")!)!
  expect([...list.children].map((entry) => entry.querySelectorAll(NOTICE).length)).toEqual(TITLES.map(() => 1))
  expect([...list.querySelectorAll(`${NOTICE} summary`)].map((title) => title.textContent)).toEqual(TITLES)
})

test("a toned notice or a failure stays in sight beside a folded stack", async () => {
  const urgent: ChatItem = { ...notice(URGENT), tone: "autopilot" }
  const failed: ChatItem = { type: "notice", key: `notice:${minted++}`, text: FAILED, tone: "error", ended: "error" }
  const host = await timeline([...TITLES.slice(0, 2), urgent, failed, ...TITLES.slice(2)])

  expect([...host.querySelectorAll(STACK)].map((stack) => stack.textContent)).toEqual([`2 ${NOTICES_NOUN}`, `2 ${NOTICES_NOUN}`])
  expect([...host.querySelectorAll(`:not(${STACK}) > ${NOTICE}`)].map((shown) => (shown.querySelector("summary") ?? shown).textContent)).toEqual([URGENT, FAILED])
})

test("one notice alone draws as itself", async () => {
  const host = await timeline(TITLES.slice(0, 1))
  expect(host.querySelector(STACK)).toBeNull()
  expect(host.querySelectorAll(NOTICE)).toHaveLength(1)
})

test("a folded stack copies as one section, and an open one as a section per notice", async () => {
  const host = await timeline(TITLES.slice(0, 2))
  const line = `2 ${NOTICES_NOUN}`

  expect(selectionMarkdown(stackOnly(host), host)).toBe(line)
  const withPrompt = document.createRange()
  withPrompt.selectNodeContents(host)
  expect(selectionMarkdown(withPrompt, host)).toBe(`## User\n\nHi${SECTION_BREAK}## ${NOTICES_HEADING}\n\n_${viewLabel(false)}_\n\n${line}`)

  await act(async () => host.querySelector<HTMLButtonElement>(`${STACK} button`)!.click())

  expect(selectionMarkdown(stackOnly(host), host)).toBe(TITLES.slice(0, 2).map((title) => `## ${NOTICE_HEADING}\n\n${title}`).join(SECTION_BREAK))
})
