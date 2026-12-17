const CODE_FENCE = /^ {0,3}(`{3,}|~{3,})/
const MATH_FENCE = /^ {0,3}(\${2,})[^$]*$/
const DISPLAY_OPENING = /^(\s*)\\\[(.*)$/
const INLINE_OPENING = "\\("
const DISPLAY_FENCE = "$$"
const CODE_SPAN = /^`+/
/** A run of digits with no LaTeX in sight is money, not maths: `$5 and $10`
 * stays text, while `$2^n$` is an equation. */
const CURRENCY = /^\d[^\\^_{]*$/
const PADDED = /^\s|\s$/
const SHELL_PATH = /\$(?:[A-Z_][A-Z_0-9]+|\{[a-zA-Z_]\w*\})\/[^\s$]*(?=\s|$)/y

interface MarkdownNode {
  type: string
  value?: string
  children?: MarkdownNode[]
  position?: { start: { offset?: number }; end: { offset?: number } }
  data?: object
}

/** The fence a block is inside after `line`, given the one it was inside
 * before, or null outside any. A fence opens code or display math, and only
 * a bare fence line of its kind, at least as long, closes it. */
export function fenceAfter(fence: string | null, line: string): string | null {
  const opening = (CODE_FENCE.exec(line) ?? MATH_FENCE.exec(line))?.[1] ?? null
  if (fence === null) return opening
  const closes = opening !== null && opening[0] === fence[0] && opening.length >= fence.length && line.trim() === opening
  return closes ? null : fence
}

/** Where in `line`, from `from`, an unescaped `\` followed by `bracket`
 * starts, or -1. */
function closing(line: string, from: number, bracket: string): number {
  for (let at = from; at < line.length; at++) {
    if (line[at] !== "\\") continue
    if (line[at + 1] === bracket) return at
    at++
  }
  return -1
}

/** `line` with each `\(…\)` outside a code span written as `$…$`. */
function inlineDelimiters(line: string): string {
  if (!line.includes(INLINE_OPENING) && !line.includes("$")) return line
  let written = ""
  let at = 0
  while (at < line.length) {
    const char = line[at]!
    if (char === "`") {
      const run = CODE_SPAN.exec(line.slice(at))![0]
      const close = line.indexOf(run, at + run.length)
      const end = close === -1 ? at + run.length : close + run.length
      written += line.slice(at, end)
      at = end
    } else if (char === "$" && line[at - 1] !== "$") {
      SHELL_PATH.lastIndex = at
      written += SHELL_PATH.test(line) ? "\\$" : "$"
      at++
    } else if (char === "\\") {
      const close = line[at + 1] === "(" ? closing(line, at + 2, ")") : -1
      const math = close === -1 ? "" : line.slice(at + 2, close).trim()
      if (math === "" || math.includes("$")) {
        written += line.slice(at, at + 2)
        at += 2
      } else {
        written += `$${math}$`
        at = close + 2
      }
    } else {
      written += char
      at++
    }
  }
  return written
}

/** The lines that end a display block: its last `math`, the closing fence,
 * and the `rest` of the line after `\]`. */
function displayEnd(indent: string, math: string, rest: string): string[] {
  return [...(math.trim() ? [math] : []), `${indent}${DISPLAY_FENCE}`, ...(rest.trim() ? [`${indent}${rest.trim()}`] : [])]
}

/**
 * `text` with LaTeX's own math delimiters written as remark-math reads them:
 * `\(…\)` as `$…$`, and `\[…\]` starting a line as a `$$` block. Code and
 * display math are left as they are, and so is an escaped delimiter.
 */
export function mathDelimiters(text: string): string {
  if (!text.includes("\\") && !text.includes("$")) return text
  const lines: string[] = []
  let fence: string | null = null
  let display: string | null = null
  for (const line of text.split("\n")) {
    if (display !== null) {
      const close = closing(line, 0, "]")
      if (close === -1) {
        lines.push(line)
        continue
      }
      lines.push(...displayEnd(display, line.slice(0, close), line.slice(close + 2)))
      display = null
      continue
    }
    const inside = fence !== null
    fence = fenceAfter(fence, line)
    const opening = DISPLAY_OPENING.exec(line)
    if (inside || fence !== null) {
      lines.push(line)
    } else if (opening) {
      const indent = opening[1] ?? ""
      const after = opening[2] ?? ""
      const close = closing(after, 0, "]")
      lines.push(`${indent}${DISPLAY_FENCE}`)
      if (close === -1) {
        if (after.trim()) lines.push(`${indent}${after.trim()}`)
        display = indent
      } else {
        lines.push(...displayEnd(indent, `${indent}${after.slice(0, close).trim()}`, after.slice(close + 2)))
      }
    } else {
      lines.push(inlineDelimiters(line))
    }
  }
  return lines.join("\n")
}

function sourceOf(node: MarkdownNode, source: string): string | null {
  const start = node.position?.start.offset
  const end = node.position?.end.offset
  return start === undefined || end === undefined ? null : source.slice(start, end)
}

function displayMath(value: string): MarkdownNode {
  return {
    type: "math",
    value,
    data: {
      hName: "pre",
      hChildren: [
        {
          type: "element",
          tagName: "code",
          properties: { className: ["language-math", "math-display"] },
          children: [{ type: "text", value }]
        }
      ]
    }
  }
}

function guard(node: MarkdownNode, source: string): MarkdownNode {
  if (node.type === "inlineMath") {
    const raw = sourceOf(node, source)
    const value = node.value ?? ""
    const single = raw !== null && !raw.startsWith(DISPLAY_FENCE)
    return single && (PADDED.test(value) || CURRENCY.test(value)) ? { type: "text", value: raw } : node
  }
  const only = node.type === "paragraph" && node.children?.length === 1 ? node.children[0]! : null
  if (only?.type === "inlineMath" && sourceOf(only, source)?.startsWith(DISPLAY_FENCE)) return displayMath(only.value ?? "")
  if (node.children) node.children = node.children.map((child) => guard(child, source))
  return node
}

/** A remark plugin, after remark-math, that keeps money out of maths and
 * shows a paragraph that is one `$$…$$` as a display equation. It reads the
 * delimiters from the source, since the tree no longer holds them. */
export function remarkMathGuards() {
  return (tree: MarkdownNode, file: { value: unknown }) => {
    guard(tree, String(file.value))
  }
}
