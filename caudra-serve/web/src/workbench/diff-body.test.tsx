import { afterEach, expect, test } from "bun:test"
import { act, Activity, type ReactNode } from "react"
import { createRoot, type Root } from "react-dom/client"

import { PANE } from "#web/binary/source"
import { DiffBody, useFileDiff, type DiffState } from "#web/workbench/diff-body"
import type { CachedDiff, workbenchClient } from "@/workbench/client"
import type { DiffQuery } from "@/workbench/schema"
import { worktreeFile } from "@/sessions/source"

globalThis.IS_REACT_ACT_ENVIRONMENT = true

type Client = ReturnType<typeof workbenchClient>

const QUERY = { path: "src/main.rs", source: { commit: "abc" } } as unknown as DiffQuery
const OTHER = { path: "src/lib.rs", source: { commit: "abc" } } as unknown as DiffQuery
const REPLY = { value: { old: "a\n", new: "b\n", binary: false } } as unknown as CachedDiff
const BINARY_PATH = "image.bin"
const BYTES = { size: 64, kind: "application/octet-stream", hash: "a".repeat(64) }
const BINARY: DiffState = { kind: "ready", value: { path: BINARY_PATH, old: "", new: "", binary: true, structure: null, sides: { old: BYTES, new: { ...BYTES, size: 96 }, first_difference: 0 } } }
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
})

function counting() {
  const asked: DiffQuery[] = []
  const client = { diff: (query: DiffQuery) => {
    asked.push(query)
    return query === OTHER ? new Promise(() => undefined) : Promise.resolve(REPLY)
  } } as unknown as Client
  return { client, asked }
}

function Reader({ client, refresh, query = QUERY }: { client: Client; refresh?: string; query?: DiffQuery }) {
  return <p>{useFileDiff(client, query, refresh).kind}</p>
}

async function render(node: ReactNode) {
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)
  await act(async () => root.render(node))
  return (next: ReactNode) => act(async () => root.render(next))
}

test("a diff that Activity hides and shows again is not read again", async () => {
  const { client, asked } = counting()
  const shown = (mode: "visible" | "hidden") => <Activity mode={mode}><Reader client={client} /></Activity>
  const rerender = await render(shown("visible"))

  await rerender(shown("hidden"))
  await rerender(shown("visible"))

  expect(asked).toHaveLength(1)
  expect(document.body.textContent).toBe("ready")
})

test("a diff shown again after its refresh changed while hidden is read again", async () => {
  const { client, asked } = counting()
  const shown = (mode: "visible" | "hidden", refresh: string) => <Activity mode={mode}><Reader client={client} refresh={refresh} /></Activity>
  const rerender = await render(shown("visible", "1"))

  await rerender(shown("hidden", "2"))
  await rerender(shown("visible", "2"))

  expect(asked).toHaveLength(2)
})

/** The box under a binary diff's summary, where its bytes draw. */
const bytesBox = () => document.querySelector('[role="group"][aria-label="Binary file"]')?.parentElement?.parentElement?.nextElementSibling ?? null

test("a binary diff draws its summary at once and holds its hex view's box until the view loads", async () => {
  const client = { blob: async () => new Response(new Uint8Array(BYTES.size)) } as unknown as Client
  const origin = { client, query: { ...QUERY, path: BINARY_PATH }, file: worktreeFile({ root: "/repo" }, BINARY_PATH) }
  const root = createRoot(document.body.appendChild(document.createElement("div")))
  mounted.push(root)

  act(() => root.render(<DiffBody path={BINARY_PATH} diff={BINARY} origin={origin} fit />))
  const pending = bytesBox()
  expect(pending?.className).toBe(PANE)

  await act(async () => { await import("#web/binary/hex") })
  const drawn = bytesBox()
  expect(drawn?.querySelector('[role="radiogroup"][aria-label="Side"]')).not.toBeNull()
  expect(drawn === pending).toBe(false)
  expect(drawn?.className).toBe(PANE)
})

test("a query asked again before another query's reply is read again", async () => {
  const { client, asked } = counting()
  const rerender = await render(<Reader client={client} />)

  await rerender(<Reader client={client} query={OTHER} />)
  await rerender(<Reader client={client} />)

  expect(asked).toEqual([QUERY, OTHER, QUERY])
  expect(document.body.textContent).toBe("ready")
})
