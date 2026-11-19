import { expect, test } from "bun:test"

import { SHOWN_LINES } from "@/chat/budget"
import { cutNote, permissionReview, type PermissionAsk } from "@/headless/asks"

const SCOPES = 'Permission scopes:\n[\n  "pwd"\n]'
const HEREDOC = "cat <<'EOF' > notes.txt\n\tfirst\nEOF"
const OPTIONS = [
  { kind: "allow_once", optionId: "once", name: "Allow once" },
  { kind: "reject_once", optionId: "deny", name: "Reject once" },
] as const

function ask(rawInput: unknown, content = [{ type: "content", content: { type: "text", text: SCOPES } }] as PermissionAsk["toolCall"]["content"]): PermissionAsk {
  return {
    kind: "permission",
    requestId: 1,
    toolCall: {
      toolCallId: "call",
      title: "Run it",
      rawInput,
      content,
      _meta: { caudra: { permissionTool: "shell", permissionTargets: [{ access: "execute", kind: "command", target: "pwd" }] } },
    },
    options: [...OPTIONS],
  }
}

test("a shell command shows whole, with its working directory and the rest of its input", () => {
  const review = permissionReview(ask({ command: "cd a &&\n\tmake", workdir: "/repo", timeoutSec: 5 }))
  expect(review.action).toEqual({ kind: "command", command: { shown: "cd a &&\n\tmake", hidden: 0, uncounted: false }, workdir: "/repo" })
  expect(review.input?.shown).toBe('{\n  "timeoutSec": 5\n}')
  expect(review.notes?.shown).toBe(SCOPES)
  expect(review.faithful).toBe(true)
})

test("an edit shows its diff and keeps flags it does not draw", () => {
  const review = permissionReview(ask({ filePath: "a.ts", oldString: "one\ntwo", newString: "one\nthree", replaceAll: true }))
  expect(review.action).toEqual({
    kind: "diff",
    path: "a.ts",
    wholeFile: false,
    lines: { shown: [{ kind: "same", text: "one" }, { kind: "removed", text: "two" }, { kind: "added", text: "three" }], hidden: 0, uncounted: false },
  })
  expect(review.input?.shown).toBe('{\n  "replaceAll": true\n}')
  expect(review.faithful).toBe(true)
})

test("a write lists the whole file as added", () => {
  const review = permissionReview(ask({ path: "new.txt", content: "a\nb\n" }))
  expect(review.action?.kind === "diff" && review.action.wholeFile).toBe(true)
  expect(review.action?.kind === "diff" && review.action.lines.shown.map((line) => line.kind)).toEqual(["added", "added"])
  expect(review.input).toBeNull()
  expect(review.faithful).toBe(true)
})

test("a diff past a page is cut, says how much, and cannot be allowed", () => {
  const content = Array.from({ length: SHOWN_LINES + 20 }, (_, index) => `line ${index}`).join("\n")
  const review = permissionReview(ask({ path: "big.txt", content }))
  expect(review.action?.kind === "diff" && review.action.lines.hidden).toBe(20)
  expect(review.faithful).toBe(false)
})

test.each([
  ["input that is not an object", ["pwd"]],
  ["a command with a hidden character", { command: "pwd\u202e" }],
  ["input with a line break outside a block", { query: "a\nb" }],
])("%s cannot be allowed", (_, rawInput) => {
  expect(permissionReview(ask(rawInput)).faithful).toBe(false)
})

function withTargets(permissionTargets: unknown[]): PermissionAsk {
  const base = ask({ command: "pwd" })
  return { ...base, toolCall: { ...base.toolCall, _meta: { caudra: { permissionTool: "shell", permissionTargets } } } }
}

test("a command target over several lines shows whole in its own block", () => {
  const review = permissionReview(withTargets([{ access: "execute", kind: "command", target: HEREDOC, attributes: { workdir: "/repo" } }]))
  expect(review.targets).toEqual([{ heading: 'execute command {"workdir":"/repo"}', target: { shown: HEREDOC, hidden: 0, uncounted: false } }])
  expect(review.faithful).toBe(true)
})

test("a command target past a page is cut and cannot be allowed", () => {
  const target = Array.from({ length: SHOWN_LINES + 5 }, (_, index) => `echo ${index}`).join("\n")
  const review = permissionReview(withTargets([{ access: "execute", kind: "command", target }]))
  expect(review.targets[0]?.target.hidden).toBe(5)
  expect(review.faithful).toBe(false)
})

test("two targets show as two rows", () => {
  const review = permissionReview(withTargets([
    { access: "read", kind: "file", target: "/repo/a.ts" },
    { access: "write", kind: "file", target: "/repo/b.ts" },
  ]))
  expect(review.targets.map(({ heading, target }) => [heading, target.shown])).toEqual([["read file", "/repo/a.ts"], ["write file", "/repo/b.ts"]])
  expect(review.faithful).toBe(true)
})

test.each([
  ["a file target over two lines", { access: "read", kind: "file", target: "/repo/a\nb.ts" }],
  ["a command target with a carriage return", { access: "execute", kind: "command", target: "pw\rd" }],
  ["a command target with a hidden character", { access: "execute", kind: "command", target: "pw\u200bd" }],
  ["a command attribute over two lines", { access: "execute", kind: "command", target: "pwd", attributes: { workdir: "/repo\nsrc" } }],
])("%s shows no targets and cannot be allowed", (_, target) => {
  const review = permissionReview(withTargets([{ access: "read", kind: "file", target: "/repo/a.ts" }, target]))
  expect(review.targets).toEqual([])
  expect(review.faithful).toBe(false)
})

test("content the sheet cannot draw cannot be allowed", () => {
  const review = permissionReview(ask({ command: "pwd" }, [{ type: "terminal", terminalId: "t" }]))
  expect(review.notes).toBeNull()
  expect(review.faithful).toBe(false)
})

test.each([
  [1, false, "And 1 more line."],
  [12, false, "And 12 more lines."],
  [100, true, "And more than 100 lines."],
  [0, true, "And more lines."],
])("%i hidden lines, uncounted %p, read %s", (hidden, uncounted, note) => {
  expect(cutNote(hidden, uncounted)).toBe(note)
})
