import { afterEach, describe, expect, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import type { RowFacts } from "@/chat/count-facts"
import { messageDetails } from "@/chat/message-details"
import { Thinking } from "#web/chat/thinking"
import type { TimelineRow } from "@/chat/timeline"
import { TimelineItem } from "#web/chat/timeline-row"
import { DETAIL_LABELS } from "@/chat/tools/model"
import { ToolView } from "#web/chat/tools/row"
import { TranscriptContext } from "@/chat/transcript"
import { TURN_LABELS } from "@/chat/turn/facts"
import type { MessageItem } from "@/chat/types"
import { runAt, sourceOf } from "@/test/transcript"

globalThis.IS_REACT_ACT_ENVIRONMENT = true

const MODEL = "anthropic/claude-test"
const THINKING = "high"
const TOOK_MS = 3_200
const TOOK = "3.2s"
const TRIGGER = '[data-testid="row-details"]'
const PANEL = '[data-testid="row-details-panel"]'
const MODEL_FACT = { label: TURN_LABELS.model, value: MODEL }
const THINKING_FACT = { label: TURN_LABELS.thinking, value: THINKING }
const TOOK_FACT = { label: DETAIL_LABELS.took, value: TOOK }

let root: Root | null = null

afterEach(() => {
  act(() => root?.unmount())
  root = null
  document.body.replaceChildren()
})

function message(role: MessageItem["role"], more: Partial<MessageItem> = {}): MessageItem {
  return { type: "message", key: `${role}:m1`, role, text: "**Weighing it up**\n\nBoth read the same file.", ...more }
}

/** `item` drawn as the timeline draws it, as a prompt, a reply or a thought. */
function drawn(item: MessageItem): HTMLElement {
  const host = document.createElement("div")
  document.body.append(host)
  root = createRoot(host)
  const kind = item.role === "user" ? "prompt" : item.role === "agent" ? "reply" : "thinking"
  const row: TimelineRow = { kind, id: item.key, key: item.key, turn: "", size: "", footer: null }
  act(() => root!.render(<TranscriptContext value={sourceOf([item])}>{kind === "thinking" ? <Thinking item={item} /> : <TimelineItem row={row} />}</TranscriptContext>))
  return host
}

/** The names and figures the ⋮ of `host` shows once pressed. */
async function shown(host: HTMLElement): Promise<string[]> {
  await act(async () => host.querySelector<HTMLElement>(TRIGGER)!.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true })))
  return [...(document.querySelector(PANEL)?.querySelectorAll("dt, dd") ?? [])].map((cell) => cell.textContent ?? "")
}

describe("what the details of a reply, a thought or a call say", () => {
  test.each<[string, Pick<MessageItem, "model" | "thinking">, number | undefined, RowFacts]>([
    ["a model and its thinking level", { model: MODEL, thinking: THINKING }, undefined, { facts: [MODEL_FACT, THINKING_FACT] }],
    ["a model with no thinking level", { model: MODEL, thinking: null }, undefined, { facts: [MODEL_FACT] }],
    ["an ended thought", { model: MODEL, thinking: THINKING }, TOOK_MS, { facts: [MODEL_FACT, THINKING_FACT, TOOK_FACT] }],
    ["a message saved by an older build", {}, undefined, { facts: [] }],
  ])("%s", (_name, writer, tookMs, details) => {
    expect(messageDetails(writer, tookMs)).toEqual(details)
  })

  test("a reply's ⋮ names the model that wrote it and its thinking level", async () => {
    const host = drawn(message("agent", { model: MODEL, thinking: THINKING }))

    expect(host.querySelector(TRIGGER)?.getAttribute("aria-label")).toBe("Actions for response")
    expect(await shown(host)).toEqual([TURN_LABELS.model, MODEL, TURN_LABELS.thinking, THINKING])
  })

  test.each<[string, MessageItem]>([
    ["a reply whose model is not known", message("agent")],
    ["a prompt", message("user", { model: MODEL, thinking: THINKING })],
  ])("%s has a menu even without facts", (_name, item) => {
    expect(drawn(item).querySelector(TRIGGER)).not.toBeNull()
  })

  test("an ended thought's ⋮ says its model, its thinking level and how long it took", async () => {
    expect(await shown(drawn(message("thought", { model: MODEL, thinking: THINKING, durationMs: TOOK_MS })))).toEqual([TURN_LABELS.model, MODEL, TURN_LABELS.thinking, THINKING, DETAIL_LABELS.took, TOOK])
  })

  test.each([[40, "", "<0.1s"], [TOOK_MS, TOOK, TOOK]])("a call that ran %d ms says %p on its row and %p in its ⋮", async (durationMs, onRow, inDetails) => {
    const call = { title: "ls", toolName: "shell", kind: null, ...runAt("completed"), durationMs, content: [], rawInput: null, rawOutput: null, subagentId: null }
    const host = document.createElement("div")
    document.body.append(host)
    root = createRoot(host)
    act(() => root!.render(<ToolView item={{ type: "tool", key: "tool:t", id: "t", early: null, call }} />))

    expect(host.querySelector(".tool-clock")?.textContent).toBe(onRow)
    expect((await shown(host)).slice(0, 2)).toEqual([DETAIL_LABELS.took, inDetails])
  })

  test("a thought under a second says its time in its ⋮ alone", async () => {
    const host = drawn(message("thought", { durationMs: 40 }))

    expect(host.querySelector(".thought-time")).toBeNull()
    expect(await shown(host)).toEqual([DETAIL_LABELS.took, "<0.1s"])
  })

  test("a thought with nothing known still has a Copy menu", () => {
    expect(drawn(message("thought")).querySelector(TRIGGER)).not.toBeNull()
  })
})
