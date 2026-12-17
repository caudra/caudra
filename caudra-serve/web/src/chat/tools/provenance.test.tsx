import { describe, expect, test } from "bun:test"
import { readFileSync } from "node:fs"
import { renderToStaticMarkup } from "react-dom/server"

import { structuredEventSchema, structuredTool, toolOutputSchema, type BatchEntry, type CardHints } from "@/acp/structured"
import { OutputBody } from "#web/chat/tools/bodies/output"
import { ABANDONED_FINISHED, ARGUMENTS_CHANGED, PROVENANCE_LABELS, STATE_LABELS } from "@/chat/tools/model"
import { ABANDON_REASONS, ABANDONED_EFFECTS, provenanceNote, REVISED_NOTE } from "#web/chat/tools/provenance"
import { ToolView } from "#web/chat/tools/row"
import type { ToolCallState } from "@/chat/types"
import { runAt } from "@/test/transcript"

const WROTE = "Wrote notes.md"
const BATCH = new URL("../../../e2e/fixtures/early/batch.jsonl", import.meta.url)
const WRITE_CARD: CardHints = { collapsed: false, compact: false, write: true, row: false, live: null, label: "Write", family: "file_write" }
const BASE: ToolCallState = { title: "notes.md", toolName: "file_write", kind: null, ...runAt("completed"), content: [], rawInput: null, rawOutput: null, subagentId: null, structured: { card: WRITE_CARD } }

function row(call: Partial<ToolCallState>): string {
  return renderToStaticMarkup(<ToolView item={{ type: "tool", key: "tool:w", id: "w", early: null, call: { ...BASE, ...call } }} />)
}

describe("what a row's detail says of how its call came to run", () => {
  test.each<[string, Partial<ToolCallState>, ReturnType<typeof provenanceNote>]>([
    ["an ordinary call", {}, null],
    ["an early call that ended, which its details say", { provenance: "early" }, null],
    ["an early call still running, which its chip marks", { provenance: "early", execution: "running" }, null],
    ["an adopted call still running, whose result does not exist yet", { provenance: "adopted", execution: "running" }, null],
    ["an adopted call, which its details say", { provenance: "adopted" }, null],
    ["a revised adoption", { provenance: "adopted", revised: true }, { mark: PROVENANCE_LABELS.adopted, lines: [REVISED_NOTE] }],
    ["a call cut off by a reset", { provenance: "abandoned", abandoned: { reason: "stream_reset", finished: false } }, { mark: PROVENANCE_LABELS.abandoned, lines: [ABANDON_REASONS.stream_reset, ABANDONED_EFFECTS.stopped] }],
    ["a finished call never claimed", { provenance: "abandoned", abandoned: { reason: "not_claimed", finished: true } }, { mark: PROVENANCE_LABELS.abandoned, lines: [ABANDON_REASONS.not_claimed, ABANDONED_EFFECTS.finished] }],
    ["a call left behind for a reason this page does not know", { provenance: "abandoned", abandoned: { reason: "other", finished: true } }, { mark: PROVENANCE_LABELS.abandoned, lines: [ABANDON_REASONS.other, ABANDONED_EFFECTS.finished] }],
    ["a call left behind with no word why", { provenance: "abandoned" }, { mark: PROVENANCE_LABELS.abandoned, lines: [ABANDON_REASONS.other] }],
    ["a call stopped, then left behind as its turn ended, as an older server says it", { provenance: "abandoned", execution: "cancelled", abandoned: { reason: "stream_reset", finished: true } }, { mark: PROVENANCE_LABELS.abandoned, lines: [ABANDON_REASONS.other, ABANDONED_EFFECTS.stopped] }],
    ["a call stopped, then left behind as its turn ended", { provenance: "abandoned", execution: "cancelled", abandoned: { reason: "turn_ended", finished: false } }, { mark: PROVENANCE_LABELS.abandoned, lines: [ABANDON_REASONS.turn_ended, ABANDONED_EFFECTS.stopped] }],
    ["a finished call left behind as its turn ended", { provenance: "abandoned", abandoned: { reason: "turn_ended", finished: true } }, { mark: PROVENANCE_LABELS.abandoned, lines: [ABANDON_REASONS.turn_ended, ABANDONED_EFFECTS.finished] }],
    ["a call adopted after a stop cut it off", { provenance: "adopted", execution: "cancelled" }, null],
  ])("%s", (_name, call, note) => {
    expect(provenanceNote({ ...BASE, ...call })).toEqual(note)
  })

  test("an open row draws the note under its body, and a row with nothing to say draws none", () => {
    const written = { output: { Plain: { text: WROTE } } }
    const adopted = row({ provenance: "adopted", revised: true, structured: { card: WRITE_CARD, ...written } })

    expect(row({ provenance: "abandoned", abandoned: { reason: "not_claimed", finished: true } })).toContain(ABANDONED_EFFECTS.finished)
    expect(adopted).toContain(WROTE)
    expect(adopted.indexOf(REVISED_NOTE)).toBeGreaterThan(adopted.indexOf(WROTE))
    expect(row({})).not.toContain('data-testid="tool-provenance"')
    expect(row({ provenance: "adopted" })).not.toContain('data-testid="tool-provenance"')
  })

  test.each<[string, Partial<ToolCallState>, string]>([
    ["cut off", { abandoned: { reason: "stream_reset", finished: false } }, PROVENANCE_LABELS.abandoned],
    ["finished", { abandoned: { reason: "stream_reset", finished: true } }, ABANDONED_FINISHED],
    ["stopped, which the server says finished", { execution: "cancelled", abandoned: { reason: "stream_reset", finished: true } }, PROVENANCE_LABELS.abandoned],
  ])("a call left behind %s says so from its closed header, once to a screen reader", (_name, call, said) => {
    const host = document.createElement("div")
    host.innerHTML = row({ provenance: "abandoned", ...call })
    const header = host.querySelector<HTMLElement>(".tool-header")!
    const spoken = [...host.querySelectorAll<HTMLElement>("[aria-label], .tool-qualifier, .tool-provenance-mark")].filter((node) => node.closest("[aria-hidden=true]") === null)

    expect(header.querySelector(".tool-qualifier")?.textContent).toBe(said)
    expect(header.querySelector(".tool-qualifier")?.getAttribute("title")).toBe(said)
    const badge = header.querySelector('.tool-mark > .tool-icon[aria-hidden="true"] + .tool-state[role="img"]')!
    expect(badge.getAttribute("aria-label")).toBe(said)
    expect(badge.querySelector(".lucide-minus")).not.toBeNull()
    expect(spoken.filter((node) => /abandoned/i.test(node.getAttribute("aria-label") ?? node.textContent ?? ""))).toHaveLength(1)
  })

  test("a reason or provenance a later server sends keeps the update, read as what this page knows", () => {
    const later = structuredTool({ caudra: { toolName: "shell", provenance: "sideways", abandoned: { reason: "superseded_later", finished: true }, durationMs: 42 } })
    const totals = structuredEventSchema.safeParse({ type: "turnTotals", messageId: "m", usage: { input_tokens: 1, output_tokens: 1, cache_creation_input_tokens: 0, cache_read_input_tokens: 0 }, costUsd: null, model: "m", provider: "p", durationMs: null })

    expect(later).toMatchObject({ toolName: "shell", abandoned: { reason: "other", finished: true }, durationMs: 42 })
    expect(later?.provenance).toBeUndefined()
    expect(totals.success).toBe(true)
  })
})

/** The batch's entries as the recorded frame at `line` (1-based) holds them. */
function batchAt(line: number): BatchEntry[] {
  const frame = JSON.parse(readFileSync(BATCH, "utf8").split("\n")[line - 1])
  const output = frame.params.update?._meta.caudra.output ?? { Batch: { entries: [frame.params.event.entry], text: "" } }
  const parsed = toolOutputSchema.parse(output)
  if (!("Batch" in parsed)) throw new Error(`line ${line} holds no batch`)
  return parsed.Batch.entries
}

/** Each mount its own scope, so no row opened by one test is open in the next. */
let mounted = 0

function nested(entries: BatchEntry[]): HTMLElement {
  const host = document.createElement("div")
  host.innerHTML = renderToStaticMarkup(<OutputBody output={{ Batch: { entries, text: "" } }} scope={`provenance-${mounted++}`} />)
  return host
}

describe("calls inside a batch", () => {
  test("children the stream started early carry the Early chip", () => {
    const rows = [...nested(batchAt(7)).querySelectorAll<HTMLElement>('[data-testid="nested-call"]')]

    expect(rows.map((row) => row.querySelector('[data-chip="early"]')?.textContent ?? null)).toEqual([PROVENANCE_LABELS.early, PROVENANCE_LABELS.early, null])
  })

  test("an adopted child reads as any call, and one adopted with changed arguments says so, opens as such a call does at the top, and never reads as failed", () => {
    const [adopted, revised] = batchAt(13)
    const rows = [...nested([adopted, revised]).querySelectorAll<HTMLElement>('[data-testid="nested-call"]')]

    expect(rows.map((row) => row.querySelector(".tool-chip"))).toEqual([null, null])
    expect(rows[1].querySelector(".tool-qualifier")?.textContent).toBe(ARGUMENTS_CHANGED)
    expect(rows[1].querySelector(".tool-state")?.getAttribute("aria-label")).toBe(STATE_LABELS.unknown)
    expect(rows[1].querySelector(".tool-header")?.getAttribute("data-tone")).toBeNull()
    expect(rows[1].querySelector(".tool-provenance")?.textContent).toContain(REVISED_NOTE)
  })

  test("a child adopted while it runs says nothing under its body until it ends", () => {
    const [adopted] = batchAt(13)
    const [row] = nested([{ ...adopted, status: "Running", effect: "mutating" }]).querySelectorAll<HTMLElement>('[data-testid="nested-call"]')

    expect(row.querySelector(".tool-body")).not.toBeNull()
    expect(row.querySelector(".tool-provenance")).toBeNull()
  })

  test.each<[string, BatchEntry["status"], string, string[]]>([
    ["finished", "Success", ABANDONED_FINISHED, [ABANDON_REASONS.other, ABANDONED_EFFECTS.finished]],
    ["that ended in an error or was cut off", "Error", PROVENANCE_LABELS.abandoned, [ABANDON_REASONS.other, ABANDONED_EFFECTS.ended]],
  ])("a child left behind %s reads as abandoned, never failed, and its detail says what is known", (_name, status, said, lines) => {
    const [abandoned] = batchAt(10)
    const [row] = nested([{ ...abandoned, status, effect: "mutating" }]).querySelectorAll<HTMLElement>('[data-testid="nested-call"]')

    expect(row.querySelector(".tool-qualifier")?.textContent).toBe(said)
    expect(row.querySelector(".tool-header")?.getAttribute("data-tone")).toBeNull()
    expect([...row.querySelectorAll(".tool-provenance p")].map((line) => line.textContent)).toEqual(lines)
  })
})
