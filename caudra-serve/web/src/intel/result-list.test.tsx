import { afterEach, expect, mock, test } from "bun:test"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"
import { ResultList } from "./result-list"

let root: Root | undefined
afterEach(() => { act(() => root?.unmount()); document.body.replaceChildren() })

test("group collapse keeps counts and keyboard selection reveals a result", async () => {
  const reveal = mock(() => undefined)
  const container = document.createElement("div")
  document.body.append(container)
  root = createRoot(container)
  await act(async () => root!.render(<ResultList label="Problems" items={[
    { id: "z", path: "z.rs", label: "second", reveal },
    { id: "a", path: "a.rs", label: "first", reveal },
  ]} />))
  const tree = container.querySelector<HTMLElement>('[role="tree"]')!
  const rows = () => [...container.querySelectorAll('[role="treeitem"]')].map(item => item.getAttribute("aria-label") ?? item.textContent)
  expect(rows()).toEqual(["a.rs (1)", "first", "z.rs (1)", "second"])
  const press = async (key: string) => { await act(async () => tree.dispatchEvent(new KeyboardEvent("keydown", { key, bubbles: true, cancelable: true }))) }
  await press("Enter")
  expect(rows()).toEqual(["a.rs (1)", "z.rs (1)", "second"])
  await press("Enter")
  await press("ArrowDown")
  await press("Enter")
  expect(reveal).toHaveBeenCalledTimes(1)
  expect(container.querySelector('[aria-selected="true"]')?.textContent).toBe("first")
})
