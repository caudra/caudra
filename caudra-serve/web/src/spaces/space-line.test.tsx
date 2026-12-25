import { expect, test } from "bun:test"
import { renderToStaticMarkup } from "react-dom/server"

import { SpaceLine } from "#web/spaces/space-line"

const FOLDER = "caudra · spaces-web-fixes"

test("a folder is cut apart from the space before it, so a long name leaves it its share of the line", () => {
  const line = document.createElement("div")
  line.innerHTML = renderToStaticMarkup(<SpaceLine space="Customer projects/Release" rest={FOLDER} />)
  const [name, separator, folder] = line.firstElementChild!.children

  expect(line.textContent).toBe(`Customer projects/Release · ${FOLDER}`)
  expect([name, separator, folder].map((part) => [part!.textContent, part!.classList.contains("truncate")])).toEqual([["Customer projects/Release", true], [" · ", false], [FOLDER, true]])
})

test("a folder in no named space takes the whole line, as it does without spaces", () => {
  expect(renderToStaticMarkup(<SpaceLine space={null} rest={FOLDER} />)).toBe(`<span class="truncate">${FOLDER}</span>`)
})
