import { describe, expect, mock, test } from "bun:test"

import type { SheetOutput } from "@/media/schema"
import { MAX_REVERT_BYTES, revertCheck, revertTurn, type RevertBlock, type RevertView } from "./revert"

const PATH = "/project/budget.xlsx"
const SESSION = "s"
const INSTANCE = "second"
const [V0, V1, V2, V9] = ["0", "1", "2", "9"].map((digit) => digit.repeat(64))
const BYTES = new Uint8Array([80, 75, 3, 4])
const WRITTEN = { hash: V0 }

function output(fields: Partial<SheetOutput> = {}): SheetOutput {
  return { action: "set", path: PATH, media: { sha256: V1, bytes: 10 }, before_media: { sha256: V0, bytes: 10 }, sheets: ["Q1"], text: "", ...fields }
}

const TWO_WRITES = [output(), output({ before_media: { sha256: V1, bytes: 10 }, media: { sha256: V2, bytes: 10 } })]
const READY: RevertView = { phone: false, agent: false, unsaved: false, disk: V2 }

describe("revertCheck", () => {
  test("chained writes on the file as the turn left it go back to the version the turn started from", () => {
    expect(revertCheck(TWO_WRITES, READY)).toEqual({ revert: { preimage: { sha256: V0, bytes: 10 }, expected: V2 } })
  })

  test.each<[string, SheetOutput[], Partial<RevertView>, RevertBlock]>([
    ["the view is on a phone", TWO_WRITES, { phone: true }, "phone"],
    ["the turn created the file", [output({ action: "create", before_media: undefined })], { disk: V1 }, "created"],
    ["the turn wrote a copy of another file", [output({ path: "/project/budget (copy).xlsx", copied_from: PATH })], { disk: V1 }, "created"],
    ["something else changed the file between the turn's writes", [output(), output({ before_media: { sha256: V9, bytes: 10 }, media: { sha256: V2, bytes: 10 } })], {}, "gap"],
    ["the file the turn started from is too large to write back", [output({ before_media: { sha256: V0, bytes: MAX_REVERT_BYTES + 1 }, media: { sha256: V2, bytes: 10 } })], {}, "large"],
    ["a turn writes the file now", TWO_WRITES, { agent: true }, "agent"],
    ["the view holds unsaved edits", TWO_WRITES, { unsaved: true }, "unsaved"],
    ["the file is already back to how the turn found it", TWO_WRITES, { disk: V0 }, "reverted"],
    ["the file changed since the turn", TWO_WRITES, { disk: V9 }, "changed"],
    ["the view does not know the file's version", TWO_WRITES, { disk: null }, "changed"],
  ])("nothing reverts when %s", (_name, outputs, view, reason) => {
    expect(revertCheck(outputs, { ...READY, ...view })).toEqual({ blocked: reason })
  })
})

describe("revertTurn", () => {
  test("reads the stored version the turn started from and writes it over the version the turn left", async () => {
    const send = mock(async (_path: string) => new Response(BYTES))
    const write = mock(async (_bytes: Uint8Array<ArrayBuffer>, _expected: string) => WRITTEN)
    const hash = await revertTurn({ preimage: { sha256: V0, bytes: BYTES.length }, expected: V2 }, { instance: INSTANCE, session: SESSION }, send, write)
    expect(hash).toBe(V0)
    const url = new URL(send.mock.calls[0][0], "http://host")
    expect(url.pathname).toEndWith(`/media/${V0}`)
    expect(Object.fromEntries(url.searchParams)).toEqual({ instance: INSTANCE, in_session: SESSION })
    expect(write.mock.calls).toEqual([[BYTES, V2]])
  })
})
