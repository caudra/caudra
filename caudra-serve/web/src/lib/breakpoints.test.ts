import { expect, test } from "bun:test"
import { Glob } from "bun"
import { readFileSync } from "node:fs"

import { PHONE_LAYOUT_PX, SMALL_SCREEN_PX } from "#web/lib/breakpoints"

const ROOT_PX = 16
const SOURCES = new URL("..", import.meta.url).pathname
const TAILWIND_THEME = new URL("../../node_modules/tailwindcss/theme.css", import.meta.url)
const BREAKPOINT = /--breakpoint-(\w+): ([\d.]+)rem;/g
const MAX_WIDTH = /@media[^{]*\(max-width: (\d+)px\)/g

const tailwind = Object.fromEntries(
  [...readFileSync(TAILWIND_THEME, "utf8").matchAll(BREAKPOINT)].map(([, name, rem]) => [
    name,
    Number(rem) * ROOT_PX
  ])
)

test("the shared breakpoints are Tailwind's md and lg", () => {
  expect([SMALL_SCREEN_PX, PHONE_LAYOUT_PX]).toEqual([tailwind.md, tailwind.lg])
})

test("every max-width media query stops just below a shared breakpoint or Tailwind's sm", () => {
  const breakpoints = [tailwind.sm, SMALL_SCREEN_PX, PHONE_LAYOUT_PX]
  const queries = [...new Glob("**/*.css").scanSync(SOURCES)].flatMap((file) =>
    [...readFileSync(`${SOURCES}${file}`, "utf8").matchAll(MAX_WIDTH)].map(([, width]) => ({
      file,
      breakpoint: Number(width) + 1
    }))
  )
  expect(queries.length).toBeGreaterThan(0)
  expect(queries.filter(({ breakpoint }) => !breakpoints.includes(breakpoint))).toEqual([])
})
