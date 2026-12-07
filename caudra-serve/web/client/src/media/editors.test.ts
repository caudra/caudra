import { expect, test } from "bun:test"
import type { AnyMessage } from "@agentclientprotocol/sdk"

import { connectAcp } from "@/acp/connection"
import { EDITOR_SAVE } from "@/acp/wire"
import { SELF_NODE } from "@/lib/node"
import { testNodeId } from "@/test/ids"
import { linkedFile, openEditor, saveEditors } from "@/media/editors"

const SESSION = "ses_0vkjvr2phecyyz4a0pmkzqbyq8"
const DRAWING = "/project/plan.excalidraw"
const OTHER = "/project/other.excalidraw"
const LINKED = testNodeId("linked")
const REFUSED = "the file changed on disk"
const ALIAS = "/project/link.excalidraw"
const TARGET = "/project/drawings/plan.excalidraw"
const RETARGETED = "/project/drawings/next.excalidraw"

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

test("a link a call names leads to the file it answered until a call finds it leads elsewhere, or is the file itself", async () => {
  const target = heldSave()
  const close = openEditor({ path: TARGET }, target.run)
  const follow = async (named: string, file: string) => {
    const saving = saveEditors(SELF_NODE, [named, file], { named, file })
    target.save.settle()
    await saving
    return linkedFile(SELF_NODE, named)
  }

  expect([await follow(ALIAS, TARGET), await follow(ALIAS, RETARGETED), await follow(ALIAS, ALIAS)]).toEqual([TARGET, RETARGETED, ALIAS])
  expect(target.save.asked).toBe(1)
  close()
})

test("an editor open at a link's path saves when a call names the file the link leads to", async () => {
  const shown = heldSave()
  const close = openEditor({ path: ALIAS }, shown.run)
  const learning = saveEditors(SELF_NODE, [ALIAS, TARGET], { named: ALIAS, file: TARGET })
  shown.save.settle()
  await learning
  const saving = saveEditors(SELF_NODE, [TARGET], { named: TARGET, file: TARGET })
  shown.save.settle()
  await saving

  expect(shown.save.asked).toBe(2)
  close()
  await saveEditors(SELF_NODE, [ALIAS], { named: ALIAS, file: ALIAS })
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
