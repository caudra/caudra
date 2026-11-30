import { expect, test } from "bun:test"
import type { AnyMessage } from "@agentclientprotocol/sdk"

import { connectAcp } from "@/acp/connection"
import { EDITOR_SAVE } from "@/acp/wire"
import { nodeIdSchema, SELF_NODE } from "@/lib/node"
import { openEditor, saveEditors } from "@/media/editors"

const SESSION = "ses_0vkjvr2phecyyz4a0pmkzqbyq8"
const DRAWING = "/project/plan.excalidraw"
const OTHER = "/project/other.excalidraw"
const LINKED = nodeIdSchema.parse("A".repeat(43))
const REFUSED = "the file changed on disk"

/** A save the test settles through `settle`, and how often it was asked. */
function heldSave() {
  let settle = (_error?: unknown) => {}
  const save = { asked: 0, settle: (error?: unknown) => settle(error) }
  const run = () => {
    save.asked++
    return new Promise<void>((resolve, reject) => {
      settle = (error) => (error === undefined ? resolve() : reject(new Error(String(error))))
    })
  }
  return { save, run }
}

test("only the editors of the named files on the node save, and the wait ends once each settled, saved or not", async () => {
  const drawing = heldSave()
  const other = heldSave()
  const linked = heldSave()
  const closed = [openEditor({ path: DRAWING }, drawing.run), openEditor({ path: OTHER }, other.run), openEditor({ path: DRAWING, node: LINKED }, linked.run)]
  let settled = false
  const saving = saveEditors(SELF_NODE, [DRAWING]).then(() => (settled = true))
  expect([drawing.save.asked, other.save.asked, linked.save.asked]).toEqual([1, 0, 0])
  await Promise.resolve()
  expect(settled).toBe(false)
  drawing.save.settle(REFUSED)
  await saving
  for (const close of closed) close()
})

test("a closed editor is asked nothing", async () => {
  const drawing = heldSave()
  openEditor({ path: DRAWING }, drawing.run)()
  await saveEditors(SELF_NODE, [DRAWING])
  expect(drawing.save.asked).toBe(0)
})

test("the page answers an editor save request once the save ended", async () => {
  let input!: ReadableStreamDefaultController<AnyMessage>
  const outgoing: AnyMessage[] = []
  let wake = () => {}
  const readable = new ReadableStream<AnyMessage>({
    start(controller) {
      input = controller
    },
  })
  const writable = new WritableStream<AnyMessage>({
    write(message) {
      outgoing.push(message)
      wake()
    },
  })
  const asked: string[][] = []
  let saved = () => {}
  const events = new Proxy(
    {
      saveEditors: (paths: readonly string[]) => {
        asked.push([...paths])
        return new Promise<void>((resolve) => (saved = resolve))
      },
    },
    { get: (target, key) => (key in target ? target[key as keyof typeof target] : () => undefined) },
  )
  const through = connectAcp({ stream: { readable, writable }, closed: new Promise(() => {}), close: () => {} }, events as never)
  input.enqueue({ jsonrpc: "2.0", id: 1000, method: EDITOR_SAVE, params: { sessionId: SESSION, paths: [DRAWING] } })
  while (asked.length === 0) await new Promise((resolve) => setTimeout(resolve))
  expect(asked).toEqual([[DRAWING]])
  expect(outgoing).toEqual([])
  saved()
  while (outgoing.length === 0) await new Promise<void>((resolve) => (wake = resolve))
  expect(outgoing[0]).toMatchObject({ id: 1000, result: {} })
  through.close()
})
