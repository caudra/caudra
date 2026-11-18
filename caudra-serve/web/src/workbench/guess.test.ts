import { expect, test } from "bun:test"

import { DETECT_LANGUAGE_PATH, guessable, guessLanguage, MAX_GUESS_BYTES } from "#web/workbench/guess"
import { named } from "#web/workbench/language"

const LINE = "value = compute(first, second, third)"
const STORAGE = { getItem: () => null, setItem: () => {}, removeItem: () => {} }

function lines(count: number, line = LINE): string {
  return Array.from({ length: count }, () => line).join("\n")
}

function server(slug: string | null) {
  const bodies: Uint8Array[] = []
  const fetch = async (path: string, init?: RequestInit) => {
    expect(path).toBe(DETECT_LANGUAGE_PATH)
    expect(init?.method).toBe("POST")
    bodies.push(init?.body as Uint8Array)
    return Response.json({ language: slug })
  }
  return { bodies, guess: guessLanguage(fetch, STORAGE) }
}

test.each([
  ["twenty long lines", lines(20), true],
  ["nineteen long lines", lines(19), false],
  ["twenty short lines", lines(20, "x = 1"), false],
  ["blank lines between", lines(19).replace(/\n/g, "\n\n  \n") + "\n" + LINE, true],
])("%s guessable: %p", (_, text, expected) => {
  expect(guessable(text)).toBe(expected)
})

test.each([
  ["python", "Python"],
  ["objectivec", "Objective-C"],
  ["gemfile", "Ruby"],
  ["asm", "Gas"],
  [null, null],
])("the model's %p reads as %p", async (slug, expected) => {
  const guessed = await server(slug).guess(lines(20))
  expect(guessed === null ? null : (await named(guessed))?.name).toBe(expected)
})

test("sends at most the model's window, cut by bytes", async () => {
  const { bodies, guess } = server(null)
  await guess("é".repeat(MAX_GUESS_BYTES))
  expect(bodies[0].byteLength).toBe(MAX_GUESS_BYTES)
})

test("asks again only when the start changed", async () => {
  const { bodies, guess } = server("python")
  const start = "x".repeat(MAX_GUESS_BYTES)
  await guess(start)
  await guess(`${start}more at the end`)
  expect(bodies).toHaveLength(1)
  await guess(`y${start}`)
  expect(bodies).toHaveLength(2)
})
