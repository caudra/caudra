import { beforeAll, expect, test } from "bun:test"

import { loadParser, SHELL, syntaxName } from "./languages"
import { highlightCode, parsersFor, SYNTAX_CLASSES, type SyntaxClass } from "./tokens"

const COMMAND = `cd /tmp && FOO=1 grep -n --color=never "a $HOME b" notes.txt 2>&1 | head -20 # first lines`
const LOOP = `for f in *.ts; do\n  echo "$f" \${#f} $'tab\\t'\ndone`
const PYTHON_BODY = `import os\nprint(os.sep, "x")\n`
const PYTHON_HEREDOC = `python3 - <<'PY'\n${PYTHON_BODY}PY\necho done`

beforeAll(() => loadParser("python"))

/** The class each piece of shell `code` gets, by its text. */
function classes(code: string): Map<string, SyntaxClass | null> {
  return new Map(highlightCode(code, SHELL)!.pieces())
}

/** The classes of line `line` of `code`, with the text each colours. */
function coloured(code: string, name: string, line: number): [string, SyntaxClass][] {
  const highlighted = highlightCode(code, name)!
  const runs = highlighted.runs(line)
  const text = code.split("\n")[line]!
  const pieces: [string, SyntaxClass][] = []
  for (let at = 0; at < runs.length; at += 3) pieces.push([text.slice(runs[at], runs[at + 1]), SYNTAX_CLASSES[runs[at + 2]!]!])
  return pieces
}

test.each<[string, SyntaxClass | undefined]>([
  ["cd", "entity"],
  ["/tmp", undefined],
  ["&&", "keyword"],
  ["FOO", "variable"],
  ["=", "keyword"],
  ["grep", "entity"],
  ["-n", "constant"],
  ["--color", "constant"],
  ["\"a ", "string"],
  ["$HOME", "variable"],
  ["2>&", "keyword"],
  ["|", "keyword"],
  ["head", "entity"],
  ["-20", "constant"],
  ["# first lines", "comment"],
])("command token %s takes the class %s", (token, expected) => {
  expect(classes(COMMAND).get(token) ?? undefined).toBe(expected)
})

test.each<[string, SyntaxClass | undefined]>([
  ["for", "keyword"],
  ["in", "keyword"],
  [";", "keyword"],
  ["do", "keyword"],
  ["echo", "entity"],
  ["\"", "string"],
  ["$f", "variable"],
  ["${#f}", "variable"],
  ["$'tab\\t'", "string"],
  ["done", "keyword"],
])("loop token %s takes the class %s", (token, expected) => {
  expect(classes(LOOP).get(token) ?? undefined).toBe(expected)
})

test("a heredoc body takes the colours of the language its command reads, and the shell reads on after it", () => {
  expect(coloured(PYTHON_HEREDOC, SHELL, 0)).toEqual([["python3", "entity"], ["<<'PY'", "keyword"]])
  expect([1, 2].map((line) => coloured(PYTHON_HEREDOC, SHELL, line))).toEqual([0, 1].map((line) => coloured(PYTHON_BODY, "python", line)))
  expect(coloured(PYTHON_HEREDOC, SHELL, 3)).toEqual([["PY", "keyword"]])
  expect(coloured(PYTHON_HEREDOC, SHELL, 4)).toEqual([["echo", "entity"]])
})

test.each<[string, string, [string, SyntaxClass][]]>([
  ["a program with no language", "cat <<EOF > notes.md\nimport os\nEOF", [["import os", "string"]]],
  ["a language with no parser", "ruby <<RB\nputs 1\nRB", [["puts 1", "string"]]],
  ["a shell", "bash <<SH\nls -la\nSH", [["ls", "entity"], ["-la", "constant"]]],
  ["a heredoc written inside one", "cat <<EOF\npython3 - <<PY\nPY\nEOF", [["python3 - <<PY", "string"]]],
  ["a tab-stripped delimiter", "python3 - <<-PY\n\timport os\n\tPY", [["import", "keyword"]]],
])("the body fed to %s", (_name, code, body) => {
  expect(coloured(code, SHELL, 1)).toEqual(body)
  expect(coloured(code, SHELL, code.split("\n").length - 1).at(-1)?.[1]).toBe("keyword")
})

test.each<[string]>([
  ["echo 'python3 - <<PY'\nimport os"],
  ["python3 - <<<'import os'\nimport os"],
  ["echo 'a\npython3 - <<PY'\nimport os"],
])("%j opens no heredoc", (code) => {
  expect(coloured(code, SHELL, code.split("\n").length - 1)).toEqual([["import", "entity"]])
})

test.each<[string]>([[COMMAND], [LOOP], [PYTHON_HEREDOC], ["x=$(python3 <<PY\na = f\"{b}\"\nPY\n)\n"], ["echo \"unclosed\n'also"], ["a \\\n  b"]])("pieces of %j put back together are the text", (code) => {
  expect(highlightCode(code, SHELL)!.pieces().map(([piece]) => piece).join("")).toBe(code)
})

test("a heredoc in a language whose parser has not loaded keeps the block plain until it loads", async () => {
  const code = "node <<'JS'\nconst a = 1\nJS"
  expect(parsersFor(code, SHELL)).toEqual(["javascript"])
  expect(highlightCode(code, SHELL)).toBeNull()
  await loadParser("javascript")
  expect(coloured(code, SHELL, 1)[0]).toEqual(["const", "keyword"])
})

test.each<[string, string[]]>([
  ["ls\ncat <<EOF\nEOF", []],
  ["bash <<SH\nSH", []],
  ["python3 <<A\nA\nnode <<B\nB", ["python", "javascript"]],
])("shell %j needs the parsers %j", (code, expected) => {
  expect(parsersFor(code, SHELL)).toEqual(expected)
})

test.each<[string]>([["sh"], ["bash"], ["zsh"], ["shellscript"], ["Shell"]])("fence %p names the shell", (fence) => {
  expect(syntaxName(fence)).toBe(SHELL)
})
