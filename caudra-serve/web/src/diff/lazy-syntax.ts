import { TreeFragment, type Parser, type Tree } from "@lezer/common"

/** The syntax of a text no editor holds, such as the old side of a unified
 * diff, parsed only as far as a reader asks. Each parse goes on from the
 * last, at least doubling what it covers, so reading down a long file costs
 * about one full parse. */
export class LazySyntax {
  private readonly parser: Parser
  private readonly text: string
  private tree: Tree | null = null
  private fragments: readonly TreeFragment[] = []
  private parsed = 0

  constructor(parser: Parser, text: string) {
    this.parser = parser
    this.text = text
  }

  /** A tree that holds the text's syntax up to `to` at least. */
  upTo(to: number): Tree {
    if (this.tree && this.parsed >= to) return this.tree
    const stop = Math.min(this.text.length, Math.max(to, this.parsed * 2))
    const parse = this.parser.startParse(this.text, this.fragments)
    parse.stopAt(stop)
    let tree = parse.advance()
    while (!tree) tree = parse.advance()
    this.tree = tree
    this.parsed = stop
    this.fragments = TreeFragment.addTree(tree, this.fragments, true)
    return tree
  }
}
