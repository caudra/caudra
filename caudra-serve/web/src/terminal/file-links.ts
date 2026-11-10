/** A file a terminal's output names, at a line and column counted from one. */
export interface FileRef {
  path: string
  line?: number
  column?: number
}

/** A file named in a line of output, between `start` and `end`, string
 * offsets with `end` past the last character. */
export interface FoundFile extends FileRef {
  start: number
  end: number
}

/** A path that starts the line or follows a space, a quote, a bracket or
 * `=`, then `:line[:column]` or `(line,column)` as compilers print them. */
const PATH_PATTERN =
  /(?<=^|[\s'"`([<=])(\.{0,2}\/?(?:[\w@+.-]+\/)*[\w@+.-]*[\w@+-])(?::(\d+)(?::(\d+))?|\((\d+),\s?(\d+)\))?/g
/** A path that names a file rather than a word: it holds a `/` or ends in an extension. */
const FILE_PATTERN = /\/|\.[A-Za-z]\w*$/
const URL_PATTERN = /\b[a-z][a-z\d+.-]*:\/\/\S+/gi

/** The files `text` names, leaving out paths inside a URL. */
export function fileLinks(text: string): FoundFile[] {
  const urls = [...text.matchAll(URL_PATTERN)].map((url) => [url.index, url.index + url[0].length] as const)
  return [...text.matchAll(PATH_PATTERN)].flatMap((match) => {
    const path = match[1]!
    const start = match.index
    if (!FILE_PATTERN.test(path) || urls.some(([from, to]) => start >= from && start < to)) return []
    return [{ start, end: start + match[0].length, path, ...position("line", match[2] ?? match[4]), ...position("column", match[3] ?? match[5]) }]
  })
}

/** A row of a terminal's cells, as xterm's buffer lines are. */
export interface CellLine {
  getCell: (x: number) => { getChars: () => string; getWidth: () => number } | undefined
}

/** The text of the first `cols` cells of `line`, and the cell each of its
 * characters is in, counted from zero. */
export function lineText(line: CellLine, cols: number): { text: string; cells: number[] } {
  let text = ""
  const cells: number[] = []
  for (let x = 0; x < cols; x++) {
    const cell = line.getCell(x)
    if (cell === undefined || cell.getWidth() === 0) continue
    const chars = cell.getChars() || " "
    text += chars
    for (let unit = 0; unit < chars.length; unit++) cells.push(x)
  }
  return { text, cells }
}

function position(field: "line" | "column", text: string | undefined): Partial<FileRef> {
  const value = Number(text)
  return text !== undefined && value > 0 ? { [field]: value } : {}
}
