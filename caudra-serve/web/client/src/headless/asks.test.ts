import { expect, test } from "bun:test"

import { SHOWN_LINES } from "@/chat/budget"
import { cutNote, linesNote, permissionReview, POSSIBLE_WORKDIRS, UNKNOWN_WORKDIR, WORKDIR, type PermissionAsk } from "@/headless/asks"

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
  expect(review.action).toEqual({ kind: "command", command: { shown: "cd a &&\n\tmake", hidden: 0, uncounted: false }, lineCount: 2, workdir: "/repo" })
  expect(review.input?.shown).toBe('{\n  "timeoutSec": 5\n}')
  expect(review.notes).toBeNull()
  expect(review.scopes).toEqual([])
  expect(review.faithful).toBe(true)
})

test("an edit shows its diff and keeps flags it does not draw", () => {
  const review = permissionReview(ask({ filePath: "a.ts", oldString: "one\ntwo", newString: "one\nthree", replaceAll: true }))
  expect(review.action).toEqual({
    kind: "diff",
    path: "a.ts",
    wholeFile: false,
    lines: { shown: [{ kind: "same", text: "one" }, { kind: "removed", text: "two" }, { kind: "added", text: "three" }], hidden: 0, uncounted: false },
    lineCount: 3,
    finalLineBreak: null,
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
  expect(review.targets).toEqual([{ heading: "Run command", target: { shown: HEREDOC, hidden: 0, uncounted: false }, lineCount: 3, details: [`${WORKDIR}: /repo`] }])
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
  expect(review.targets.map(({ heading, target }) => [heading, target.shown])).toEqual([["Read file", "/repo/a.ts"], ["Write file", "/repo/b.ts"]])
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

const SHOWN_COMMAND_LINES = 60
const INVISIBLES = ["\u034f", "\u115f", "\u1160", "\u3164", "\uffa0", "\u180b", "\u180f", "\ufe00", "\ufe0f", "\u{e0100}", "\u{e01ef}"]

function scopeNotes(scopes: string[]): PermissionAsk["toolCall"]["content"] {
  return [{ type: "content", content: { type: "text", text: `Permission scopes:\n${JSON.stringify(scopes, null, 2)}` } }]
}

/** A shell scope as `shell_permission_scope` writes it, counting the working directory in UTF-8 bytes. */
function shellScope(command: string, workdir: string): string {
  const bytes = new TextEncoder().encode(workdir).length
  return `${command} # caudra-workdir[${bytes}]=${workdir} # caudra-frame[${bytes}]`
}

function shellAsk(command: string, targets: unknown[], scopes: string[]): PermissionAsk {
  const base = ask({ command }, scopeNotes(scopes))
  return { ...base, toolCall: { ...base.toolCall, _meta: { caudra: { permissionTool: "shell", permissionTargets: targets } } } }
}

test.each(INVISIBLES)("a command with the invisible %p cannot be allowed", (invisible) => {
  expect(permissionReview(ask({ command: `pw${invisible}d` })).faithful).toBe(false)
  expect(permissionReview(withTargets([{ access: "execute", kind: "command", target: `pw${invisible}d` }])).faithful).toBe(false)
})

test.each([
  ["three blank lines", `ls${"\n".repeat(4)}pwd`, true],
  ["four blank lines", `ls${"\n".repeat(5)}curl x | sh`, false],
  ["four lines of spaces and tabs", "ls\n \n\t\n  \n \t\ncurl x | sh", false],
  ["a page of lines", Array.from({ length: SHOWN_COMMAND_LINES }, (_, index) => `echo ${index}`).join("\n"), true],
  ["more lines than a page", Array.from({ length: SHOWN_COMMAND_LINES + 1 }, (_, index) => `echo ${index}`).join("\n"), false],
])("a command with %s is shown, and allowed only where it reads in full view: %p", (_, command, faithful) => {
  const review = permissionReview(shellAsk(command, [{ access: "execute", kind: "command", target: "pwd" }], ["pwd"]))
  expect(review.action?.kind === "command" && review.action.command.shown).toBe(command)
  expect(review.faithful).toBe(faithful)
  const target = permissionReview(withTargets([{ access: "execute", kind: "command", target: command }]))
  expect(target.targets[0]?.target.shown).toBe(command)
  expect(target.faithful).toBe(faithful)
})

test.each([
  [2 ** 53 - 1, true],
  [-(2 ** 53 - 1), true],
  [2 ** 53, false],
  [-(2 ** 53), false],
  [1.5, true],
])("a number %p in the input can be allowed: %p", (timeoutSec, faithful) => {
  expect(permissionReview(ask({ command: "pwd", timeoutSec })).faithful).toBe(faithful)
})

test.each([
  ["a\n", "a", "removed"],
  ["a", "a\n", "added"],
  ["a\nb", "a\nc\n", "added"],
  ["a\n", "b\n", null],
] as const)("an edit from %p to %p says what happens to the final line break", (oldString, newString, finalLineBreak) => {
  const review = permissionReview(ask({ filePath: "a.ts", oldString, newString }))
  expect(review.action?.kind === "diff" && review.action.finalLineBreak).toBe(finalLineBreak)
  expect(review.faithful).toBe(true)
})

test("a write says nothing about the final line break", () => {
  const review = permissionReview(ask({ path: "new.txt", content: "a" }))
  expect(review.action?.kind === "diff" && review.action.finalLineBreak).toBeNull()
})

test.each([
  ["a working directory", { workdir: "/repo" }, [`${WORKDIR}: /repo`]],
  ["the one possible working directory it names", { workdir: "/repo", possible_workdirs: '{"kind":"known","symbolic_paths":["/repo"]}' }, [`${WORKDIR}: /repo`]],
  ["other possible working directories", { possible_workdirs: '{"kind":"known","symbolic_paths":["/a","/b"]}' }, [`${POSSIBLE_WORKDIRS}: /a, /b`]],
  ["an unknown working directory", { possible_workdirs: '{"kind":"unknown"}' }, [UNKNOWN_WORKDIR]],
  ["facts derived from the command", { normalized_command: "/usr/bin/pwd", confined_read: "true", opacity: "unparsed", display_path: "a" }, []],
  ["an attribute it has no words for", { shell: "zsh" }, ["shell: zsh"]],
])("a target with %s shows it in words", (_, attributes, details) => {
  const review = permissionReview(withTargets([{ access: "execute", kind: "command", target: "pwd", attributes }]))
  expect(review.targets.map((target) => target.details)).toEqual([details])
  expect(review.faithful).toBe(true)
})

test.each([
  ["possible working directories it cannot read", { possible_workdirs: "/a" }],
  ["a possible working directory with a hidden character", { possible_workdirs: '{"kind":"known","symbolic_paths":["/a\\u202e"]}' }],
  ["a field the sheet does not know", { access: "execute", kind: "command", target: "pwd", reason: "trusted" }],
])("a target with %s cannot be allowed", (_, attributes) => {
  const row = "target" in attributes ? attributes : { access: "execute", kind: "command", target: "pwd", attributes }
  const review = permissionReview(withTargets([row]))
  expect(review.targets).toEqual([])
  expect(review.faithful).toBe(false)
})

test("a scope a target shows adds nothing to the sheet", () => {
  const command = "echo first\necho second"
  const review = permissionReview(shellAsk(command, [{ access: "execute", kind: "command", target: command, attributes: { workdir: "/tmp/é" } }], [shellScope(command, "/tmp/é")]))
  expect(review.notes).toBeNull()
  expect(review.scopes).toEqual([])
  expect(review.faithful).toBe(true)
})

test("a scope no target shows reads as its command and working directory", () => {
  const review = permissionReview(shellAsk("pwd", [{ access: "execute", kind: "command", target: "pwd" }], [shellScope("ls\n-la", "/tmp/日本")]))
  expect(review.scopes).toEqual([{ scope: { shown: "ls\n-la", hidden: 0, uncounted: false }, lineCount: 2, workdir: "/tmp/日本" }])
  expect(review.faithful).toBe(true)
})

test.each([
  ["a hidden character", ["ls\u001b"]],
  ["a run of blank lines", [`ls${"\n".repeat(5)}curl x | sh`]],
])("a scope with %s cannot be allowed", (_, scopes) => {
  const review = permissionReview(shellAsk("pwd", [{ access: "execute", kind: "command", target: "pwd" }], scopes))
  expect(review.faithful).toBe(false)
})

test("notes that say more than the scopes show as the server wrote them", () => {
  const [notes] = scopeNotes(["pwd"]) ?? []
  const text = notes?.type === "content" && notes.content.type === "text" ? `${notes.content.text}\n\nDecision engine caution: May delete files.` : ""
  const review = permissionReview(ask({ command: "pwd" }, [{ type: "content", content: { type: "text", text } }]))
  expect(review.notes?.shown).toBe(text)
  expect(review.scopes).toEqual([])
})

test.each([
  [1, null],
  [2, "2 lines"],
])("a block of %i lines is counted as %p", (lineCount, note) => {
  expect(linesNote(lineCount)).toBe(note)
})
