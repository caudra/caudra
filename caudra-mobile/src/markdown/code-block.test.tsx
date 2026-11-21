import { afterEach, expect, jest, test } from "@jest/globals"
import { fireEvent, render, screen } from "@testing-library/react-native"
import { setStringAsync } from "expo-clipboard"
import { StyleSheet } from "react-native"

import { LIGHT_SYNTAX } from "@/highlight/syntax"
import { CodeBlock } from "~/markdown/code-block"
import { Markdown } from "~/markdown/markdown"
import { nativeNotifier } from "~/servers/notifier"

const SCRIPT = `const answer = "yes"\nanswer.length`
const DIFF = `@@ -1 +1 @@\n-old\n+new`
const SHELL = `python3 - <<'PY'\nimport os\nPY`

afterEach(() => { jest.restoreAllMocks() })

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

test("a shell command colours its words and the heredoc body in the language it feeds", async () => {
  await render(<CodeBlock text={SHELL} language="shellscript" />)
  expect(await screen.findByText("python3")).toBeTruthy()
  expect(colour("python3")).toBe(LIGHT_SYNTAX.entity)
  expect(colour("<<'PY'")).toBe(LIGHT_SYNTAX.keyword)
  expect(colour("import")).toBe(LIGHT_SYNTAX.keyword)
  expect(colour("PY")).toBe(LIGHT_SYNTAX.keyword)
})

test("a fence copies only its code, not the surrounding prose or a sibling block", async () => {
  const notice = jest.spyOn(nativeNotifier, "message").mockImplementation(() => {})
  await render(<Markdown text={["```diff", DIFF, "```", "", "Try this:", "", "```ts", SCRIPT, "```"].join("\n")} />)
  const buttons = screen.getAllByRole("button", { name: "Copy code" })
  expect(buttons).toHaveLength(2)
  await fireEvent.press(buttons[1]!)
  expect(setStringAsync).toHaveBeenCalledWith(SCRIPT)
  expect(notice).toHaveBeenCalledWith("Copied")
})

test.each<[string | null]>([["brainfuck"], [null]])("a block in language %p stays plain", async (language) => {
  await render(<CodeBlock text={SCRIPT} language={language} />)
  expect(screen.getByText(SCRIPT)).toBeTruthy()
  expect(screen.queryByText("const")).toBeNull()
})
