import { expect, test } from "bun:test"
import { renderToStaticMarkup } from "react-dom/server"
import { prerender } from "react-dom/static"

import { Markdown, MarkdownDocument } from "#web/chat/markdown"
import { CANCELLED_LABEL, DOING_LABEL } from "#web/chat/task-states"

type Renderer = (text: string) => Promise<string>

const RENDERERS: [string, Renderer][] = [
  ["a reply", async text => renderToStaticMarkup(<Markdown text={text} />)],
  ["a docs page", async text => renderToStaticMarkup(<MarkdownDocument text={text} />)],
  ["a document with HTML", async text => new Response((await prerender(<Markdown text={text} html />)).prelude).text()],
]

const CASES = RENDERERS.flatMap(([name, render]) => ["tight", "loose"].map(spacing => [name, spacing, render] as const))

async function rendered(render: Renderer, text: string): Promise<HTMLElement> {
  const host = document.createElement("div")
  host.innerHTML = await render(text)
  return host
}

function states(host: HTMLElement) {
  return [...host.querySelectorAll("li")].map(item => {
    const box = item.querySelector(":scope > input, :scope > p > input")
    return {
      item: item.dataset.taskState ?? null,
      box: box?.getAttribute("data-task-state") ?? null,
      label: box?.getAttribute("aria-label") ?? null,
      disabled: box?.hasAttribute("disabled") ?? false,
      tasked: item.classList.contains("task-list-item"),
      text: item.textContent?.trim(),
    }
  })
}

test.each(CASES)("in %s, %s doing and cancelled markers render as tasks", async (_, spacing, render) => {
  const host = await rendered(render, ["- [o] drafting", "- [/] testing", "- [-] dropped"].join(spacing === "tight" ? "\n" : "\n\n"))

  expect(states(host)).toEqual([
    { item: "doing", box: "doing", label: DOING_LABEL, disabled: true, tasked: true, text: "drafting" },
    { item: "doing", box: "doing", label: DOING_LABEL, disabled: true, tasked: true, text: "testing" },
    { item: "cancelled", box: "cancelled", label: CANCELLED_LABEL, disabled: true, tasked: true, text: "dropped" },
  ])
  expect(host.querySelector("ul")?.classList.contains("contains-task-list")).toBe(true)
})

test.each(RENDERERS)("in %s, open and done tasks keep GFM's rendering", async (_, render) => {
  const host = await rendered(render, "- [ ] open\n- [x] done\n")

  expect(host.querySelectorAll('input[type="checkbox"]')).toHaveLength(2)
  expect(host.querySelector("[data-task-state]")).toBeNull()
})

test.each(RENDERERS.flatMap(([name, render]) => [
  ["in code", "- `[o]` code\n"],
  ["mid-text", "- see [o] later\n"],
  ["without a space after it", "- [o]drafting\n"],
  ["in a fenced block", "```md\n- [o] fenced\n```\n"],
  ["that a definition makes a link", "- [o] linked\n\n[o]: https://caudra.ai/\n"],
  ["outside a list", "[o] alone\n"],
].map(([where, text]) => [name, where, text, render] as const)))("in %s, a marker %s stays as it is", async (_, __, text, render) => {
  const host = await rendered(render, text)

  expect(host.querySelector("input")).toBeNull()
  expect(host.querySelector("[data-task-state]")).toBeNull()
})

test.each(RENDERERS)("in %s, a doing task nested under a done one is marked alone", async (_, render) => {
  const host = await rendered(render, "- [x] done\n  - [o] drafting\n")

  expect(states(host).map(({ item, box }) => ({ item, box }))).toEqual([{ item: null, box: null }, { item: "doing", box: "doing" }])
  expect(host.querySelector("li ul")?.classList.contains("contains-task-list")).toBe(true)
})

test("a document's own HTML cannot set a task state", async () => {
  const host = await rendered(RENDERERS[2]![1], '<ul><li data-task-state="cancelled"><input type="checkbox" data-task-state="doing"> raw</li></ul>\n')

  expect(host.querySelector("[data-task-state]")).toBeNull()
})
