import { html } from "@codemirror/lang-html"
import { tsxLanguage, typescriptLanguage } from "@codemirror/lang-javascript"
import { defineLanguageFacet, foldNodeProp, Language, languageDataProp, LanguageSupport, type LRLanguage } from "@codemirror/language"
import { NodeSet, NodeType, parseMixed, Parser, Tree, type Input, type NestedParse, type PartialParse, type SyntaxNodeRef, type TreeFragment } from "@lezer/common"
import { styleTags, tags } from "@lezer/highlight"

const FENCE = "---"
const QUOTES = new Set(["'", "\"", "`"])
const EXPRESSION_HOSTS = new Set(["Text", "UnquotedAttributeValue"])

const data = defineLanguageFacet({ commentTokens: { block: { open: "<!--", close: "-->" } } })

const nodes = new NodeSet(["AstroDocument", "Frontmatter", "FrontmatterMark", "FrontmatterScript", "Template"]
  .map((name, id) => NodeType.define({ id, name, top: id === 0, props: id === 0 ? [[languageDataProp, data]] : [] }))).extend(
  styleTags({ FrontmatterMark: tags.meta }),
  foldNodeProp.add({
    Frontmatter: node => {
      const open = node.firstChild
      const close = node.lastChild
      if (!open) return null
      const to = close && close !== open && close.name === "FrontmatterMark" ? close.from : node.to
      return to > open.to ? { from: open.to, to } : null
    },
  }),
)
const [root, frontmatter, mark, script, template] = nodes.types

const markup = html({
  selfClosingTags: true,
  nestedLanguages: [{ tag: "script", attrs: attributes => !attributes.type && !attributes.lang, parser: typescriptLanguage.parser }],
})

/** The `{ … }` blocks in `text`, braces included, at document offset `from`; none when a brace
 * is left open or closes nothing, as when an expression wraps tags. */
function expressionRanges(text: string, from: number): { from: number; to: number }[] | null {
  const ranges: { from: number; to: number }[] = []
  let depth = 0
  let start = 0
  for (let at = 0; at < text.length; at++) {
    const char = text[at]
    if (depth > 0 && QUOTES.has(char)) {
      const end = text.indexOf(char, at + 1)
      if (end < 0) return null
      at = end
    } else if (char === "{") {
      if (depth++ === 0) start = at
    } else if (char === "}") {
      if (depth === 0) return null
      if (--depth === 0) ranges.push({ from: from + start, to: from + at + 1 })
    }
  }
  return depth === 0 && ranges.length ? ranges : null
}

const expressions = parseMixed((node: SyntaxNodeRef, input: Input): NestedParse | null => {
  if (!EXPRESSION_HOSTS.has(node.name)) return null
  const overlay = expressionRanges(input.read(node.from, node.to), node.from)
  return overlay && { parser: tsxLanguage.parser, overlay }
})

const templateParser = (markup.language as LRLanguage).parser.configure({ wrap: expressions })

const nesting = parseMixed((node: SyntaxNodeRef): NestedParse | null =>
  node.type === script ? { parser: typescriptLanguage.parser } : node.type === template ? { parser: templateParser } : null)

/** Where the frontmatter's fences sit in `text`: the opening one is the first line, the closing
 * one the next line that is only `---`. Line ends are the offsets before their newlines. */
function fences(text: string): { openEnd: number; close?: { from: number; to: number } } | null {
  const lineEnd = (from: number) => {
    const end = text.indexOf("\n", from)
    return end < 0 ? text.length : end
  }
  const openEnd = lineEnd(0)
  if (text.slice(0, openEnd).trimEnd() !== FENCE) return null
  for (let from = openEnd + 1; from < text.length;) {
    const to = lineEnd(from)
    if (text.slice(from, to).trimEnd() === FENCE) return { openEnd, close: { from, to } }
    from = to + 1
  }
  return { openEnd }
}

const leaf = (type: NodeType, length: number) => new Tree(type, [], [], length)

function structure(text: string): Tree {
  const length = text.length
  const found = fences(text)
  if (!found) return new Tree(root, [leaf(template, length)], [0], length)
  const { openEnd, close } = found
  const scriptEnd = close?.from ?? length
  const children = [leaf(mark, openEnd)]
  const positions = [0]
  if (scriptEnd > openEnd) {
    children.push(leaf(script, scriptEnd - openEnd))
    positions.push(openEnd)
  }
  if (close) {
    children.push(leaf(mark, close.to - close.from))
    positions.push(close.from)
  }
  const frontmatterEnd = close?.to ?? length
  const top = [new Tree(frontmatter, children, positions, frontmatterEnd)]
  if (frontmatterEnd < length) top.push(leaf(template, length - frontmatterEnd))
  return new Tree(root, top, [0, frontmatterEnd].slice(0, top.length), length)
}

/** A parse whose tree is built in one step. */
class BuiltParse implements PartialParse {
  readonly tree: Tree
  parsedPos: number
  stoppedAt: number | null = null

  constructor(tree: Tree) {
    this.tree = tree
    this.parsedPos = tree.length
  }

  advance(): Tree {
    return this.tree
  }

  stopAt(pos: number) {
    this.stoppedAt = pos
  }
}

/** Splits an Astro file into its TypeScript frontmatter and its template, then parses the
 * template as HTML whose `{ … }` expressions in text and unquoted attribute values are TSX.
 * Tags are not masked out of expressions, so in `{items.map(item => <li>{item}</li>)}` the tags
 * read as HTML and the code around them as text, and an unquoted `class={a ? b : c}` ends at
 * its first space. */
class AstroParser extends Parser {
  createParse(input: Input, fragments: readonly TreeFragment[], ranges: readonly { from: number; to: number }[]): PartialParse {
    const from = ranges[0].from
    const to = ranges[ranges.length - 1].to
    return nesting(new BuiltParse(structure(input.read(from, to))), input, fragments, ranges)
  }
}

const astroLanguage = new Language(data, new AstroParser(), [], "astro")

export function astro(): LanguageSupport {
  return new LanguageSupport(astroLanguage, markup.support)
}
