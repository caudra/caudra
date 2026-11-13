import { expect, test } from "bun:test"
import { PlugIcon } from "lucide-react"
import { createElement } from "react"
import { renderToStaticMarkup } from "react-dom/server"
import { integrationIcon, integrationLogos } from "./registry"

const LOGO_CLASS = "size-4"

test.each(Object.entries(integrationLogos))("%s draws its logo in the text color", (id, icon) => {
  expect(icon.slug).toBe(id)
  const markup = renderToStaticMarkup(createElement(integrationIcon(id), { className: LOGO_CLASS }))
  expect(markup).toContain(`d="${icon.path}"`)
  expect(markup).toContain('fill="currentColor"')
  expect(markup).toContain(`class="${LOGO_CLASS}"`)
})

test("an unknown integration keeps the plug icon", () => {
  expect(integrationIcon("unknown")).toBe(PlugIcon)
})
