import { expect, test } from "@jest/globals"
import { render, screen } from "@testing-library/react-native"
import { StyleSheet } from "react-native"

import { LIGHT_SYNTAX } from "@/highlight/syntax"
import { CodeBlock } from "~/markdown/code-block"

const SCRIPT = `const answer = "yes"\nanswer.length`
const DIFF = `@@ -1 +1 @@\n-old\n+new`

function colour(text: string) {
  return StyleSheet.flatten(screen.getByText(text).props.style).color
}

test("a script block colours its tokens once its parser loads, keeping the text", async () => {
  await render(<CodeBlock text={SCRIPT} language="ts" />)
  expect(await screen.findByText("const")).toBeTruthy()
  expect(colour("const")).toBe(LIGHT_SYNTAX.keyword)
  expect(colour("\"yes\"")).toBe(LIGHT_SYNTAX.string)
  expect(colour("answer")).toBe(LIGHT_SYNTAX.constant)
  expect(screen.getByText(SCRIPT)).toBeTruthy()
})

test("a diff block colours its lines at once", async () => {
  await render(<CodeBlock text={DIFF} language="diff" />)
  expect(colour("-old")).toBe(LIGHT_SYNTAX.red)
  expect(colour("+new")).toBe(LIGHT_SYNTAX.green)
})

test.each<[string | null]>([["brainfuck"], [null]])("a block in language %p stays plain", async (language) => {
  await render(<CodeBlock text={SCRIPT} language={language} />)
  expect(screen.getByText(SCRIPT)).toBeTruthy()
  expect(screen.queryByText("const")).toBeNull()
})
