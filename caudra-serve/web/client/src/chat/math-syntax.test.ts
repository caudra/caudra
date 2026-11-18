import { describe, expect, test } from "bun:test"

import { mathDelimiters } from "@/chat/math-syntax"

describe("LaTeX math delimiters", () => {
  test.each([
    ["inline", "Area is \\(\\pi r^2\\) here.", "Area is $\\pi r^2$ here."],
    ["inline with padding", "So \\( x + 1 \\).", "So $x + 1$."],
    ["display on one line", "\\[E = mc^2\\]", "$$\nE = mc^2\n$$"],
    ["display on its own lines", "Then:\n\\[\na^2 + b^2\n\n= c^2\n\\]\nDone.", "Then:\n$$\na^2 + b^2\n\n= c^2\n$$\nDone."],
    ["display opening with math", "  \\[ x\n  + y \\]", "  $$\n  x\n  + y \n  $$"],
    ["an escaped backslash", "A path like C:\\\\(x\\) stays.", "A path like C:\\\\(x\\) stays."],
    ["a code span", "Write `\\(x\\)` for math.", "Write `\\(x\\)` for math."],
    ["a code fence", "```tex\n\\[x\\]\n\\(y\\)\n```", "```tex\n\\[x\\]\n\\(y\\)\n```"],
    ["a bracket mid-line", "Escape it as a\\[b\\].", "Escape it as a\\[b\\]."],
    ["an unclosed inline", "Just \\( here", "Just \\( here"],
  ])("%s", (_, text, expected) => {
    expect(mathDelimiters(text)).toBe(expected)
  })
})
