import { describe, expect, test } from "bun:test"

import { closeOpenBlocks, codeSpan, fenced, sectionsMarkdown, sourceOffset, SECTION_BREAK } from "@/chat/copy-markdown"

describe("where a drawn offset falls in its source", () => {
  test.each<[string, string, string, number, number]>([
    ["plain text maps one to one", "Some words", "Some words", 7, 7],
    ["an escape goes with the character it escapes", "a \\* b", "a * b", 2, 2],
    ["the end after an escaped character keeps it whole", "a \\* b", "a * b", 3, 4],
    ["an entity goes with the character it draws", "x &amp; y", "x & y", 2, 2],
    ["a soft break matches the space it may draw as", "one\ntwo", "one two", 5, 5],
    ["the start of the drawn text is the start of the source", "- item", "item", 0, 0],
    ["the end of the drawn text is the end of the source", "x &amp;", "x &", 3, 7],
    ["a character the source never held does not move the rest", "ab", "a✓b", 3, 2],
  ])("%s", (_name, source, rendered, index, expected) => {
    expect(sourceOffset(source, rendered, index)).toBe(expected)
  })
})

describe("closing what a slice leaves open", () => {
  test.each<[string, string, string]>([
    ["a closed fence stays as it is", "```sh\nls\n```", "```sh\nls\n```"],
    ["an open fence closes with its own marker", "````text\nls", "````text\nls\n````"],
    ["open display math closes", "$$\nE = mc^2", "$$\nE = mc^2\n$$"],
    ["prose needs nothing", "Some **bold**", "Some **bold**"],
  ])("%s", (_name, slice, expected) => {
    expect(closeOpenBlocks(slice)).toBe(expected)
  })
})

describe("fences and code spans", () => {
  test("a fence is longer than any backtick run inside it", () => {
    expect(fenced("```bash\nls\n```")).toBe("````text\n```bash\nls\n```\n````")
  })

  test("a fence names its language", () => {
    expect(fenced("ls\n", "sh")).toBe("```sh\nls\n```")
  })

  test.each<[string, string]>([
    ["shell", "`shell`"],
    ["a`b", "``a`b``"],
    ["`x", "`` `x ``"],
  ])("%s as inline code", (text, expected) => {
    expect(codeSpan(text)).toBe(expected)
  })
})

describe("sections", () => {
  test("each section has its heading and facts, with a rule between", () => {
    const copied = sectionsMarkdown([
      { heading: "User", body: "Hi" },
      { heading: "Tool: `shell`", metadata: "Status: success | View: open", body: "ls", fenced: true },
      { heading: "Thinking", metadata: "View: collapsed", body: "" },
    ])
    expect(copied).toBe(
      ["## User\n\nHi", "## Tool: `shell`\n\n_Status: success | View: open_\n\n```text\nls\n```", "## Thinking\n\n_View: collapsed_"].join(SECTION_BREAK)
    )
  })

  test("an unfenced body's open fence is closed", () => {
    expect(sectionsMarkdown([{ heading: "Assistant", body: "```sh\nls" }])).toBe("## Assistant\n\n```sh\nls\n```")
  })
})
