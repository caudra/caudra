import { expect, test } from "bun:test"
import { renderToStaticMarkup } from "react-dom/server"

import { SpaceLine } from "#web/spaces/space-line"

const SPACE = "Customer projects/Release"
const FOLDER = "caudra · spaces-web-fixes"

test("a folder is cut apart from the space before it, so a long name leaves it its share of the line and shows whole on hover", () => {
  const line = document.createElement("div")
  line.innerHTML = renderToStaticMarkup(<SpaceLine space={SPACE} rest={FOLDER} />)
  const [name, separator, folder] = line.firstElementChild!.children

  expect(line.textContent).toBe(`${SPACE} · ${FOLDER}`)
  expect([name, separator, folder].map((part) => [part!.textContent, part!.classList.contains("truncate")])).toEqual([[SPACE, true], [" · ", false], [FOLDER, true]])
  expect(name!.getAttribute("title")).toBe(SPACE)
})

test("a folder in no named space takes the whole line, as it does without spaces", () => {
  expect(renderToStaticMarkup(<SpaceLine space={null} rest={FOLDER} />)).toBe(`<span class="truncate">${FOLDER}</span>`)
})
