/** Reads the drawing text metrics tables and sizes text with them, as caudra-agent's drawing module does. */

const SANS_SERIF_PROXY = "Liberation Sans"
/** CJK, kana, Hangul, fullwidth forms, and emoji: the system fonts that draw them use full-width (1 em) glyphs. */
const WIDE_RANGES: [number, number][] = [
  [0x1100, 0x115f], [0x2e80, 0x303e], [0x3041, 0x33ff], [0x3400, 0x4dbf], [0x4e00, 0x9fff], [0xa000, 0xa4cf],
  [0xac00, 0xd7a3], [0xf900, 0xfaff], [0xfe30, 0xfe4f], [0xff00, 0xff60], [0xffe0, 0xffe6], [0x1f300, 0x1f64f],
  [0x1f900, 0x1f9ff], [0x20000, 0x2fffd], [0x30000, 0x3fffd],
]

export interface MetricsFamily {
  name: string
  fontFamily: number
  unitsPerEm: number
  fonts: { file: string; sha256: string }[]
  /** Runs of consecutive codepoints: the first codepoint, then each one's advance in font units. */
  advances: number[][]
  /** The codepoints of each class that adjusts the advance of the character before the next one. */
  leftClasses: number[][]
  /** The codepoints of each class adjusted against a left class. */
  rightClasses: number[][]
  /** One row per left class: pairs of a right class and the adjustment in font units. */
  kerning: number[][]
}

export interface Metrics {
  package: string
  chromium: string
  families: MetricsFamily[]
}

interface Table {
  unitsPerEm: number
  advances: Map<number, number>
  leftClass: Map<number, number>
  rightClass: Map<number, number>
  kerning: Map<number, number>[]
}

const classOf = (classes: number[][]) =>
  new Map(classes.flatMap((members, index) => members.map(codepoint => [codepoint, index] as const)))

function table(family: MetricsFamily): Table {
  const advances = new Map<number, number>()
  for (const [first, ...run] of family.advances) run.forEach((advance, index) => advances.set(first + index, advance))
  const kerning = family.kerning.map(row => {
    const cells = new Map<number, number>()
    for (let index = 0; index < row.length; index += 2) cells.set(row[index], row[index + 1])
    return cells
  })
  return { unitsPerEm: family.unitsPerEm, advances, leftClass: classOf(family.leftClasses), rightClass: classOf(family.rightClasses), kerning }
}

function adjustment(table: Table, left: number, right: number): number {
  const leftClass = table.leftClass.get(left)
  const rightClass = table.rightClass.get(right)
  return leftClass === undefined || rightClass === undefined ? 0 : table.kerning[leftClass].get(rightClass) ?? 0
}

export class TextMeasurer {
  private readonly tables = new Map<string, Table>()
  private readonly sansSerif: Table

  constructor(metrics: Metrics) {
    for (const family of metrics.families) this.tables.set(family.name, table(family))
    const sansSerif = this.tables.get(SANS_SERIF_PROXY)
    if (!sansSerif) throw new Error(`The metrics have no ${SANS_SERIF_PROXY} table`)
    this.sansSerif = sansSerif
  }

  /** Whether the family's own fonts draw every character, so no system font decides the width. */
  covers(text: string, family: string): boolean {
    const own = this.tables.get(family)
    return own !== undefined && [...text].every(character => own.advances.has(character.codePointAt(0)!))
  }

  /**
   * The width of one line in pixels, the way canvas measureText reports it. A family without a table, such as
   * Helvetica, is sized as the sans-serif proxy, which is metric-compatible with it.
   */
  lineWidth(text: string, family: string, fontSize: number): number {
    const own = this.tables.get(family) ?? this.sansSerif
    let width = 0
    let previous: number | undefined
    for (const character of text) {
      const codepoint = character.codePointAt(0)!
      const advance = own.advances.get(codepoint)
      if (advance !== undefined) {
        const kerning = previous === undefined ? 0 : adjustment(own, previous, codepoint)
        width += ((advance + kerning) * fontSize) / own.unitsPerEm
        previous = codepoint
        continue
      }
      previous = undefined
      const fallback = this.sansSerif.advances.get(codepoint)
      width += isWide(codepoint) || fallback === undefined ? fontSize : (fallback * fontSize) / this.sansSerif.unitsPerEm
    }
    return width
  }
}

function isWide(codepoint: number): boolean {
  return WIDE_RANGES.some(([first, last]) => codepoint >= first && codepoint <= last)
}
