export const TABLE_ROWS = 10_000
export const TABLE_COLUMNS = 128
export const TABLE_BYTES = 2 * 1024 * 1024

export function parseDelimited(input: string, delimiter: "," | "\t", incomplete = false) {
  const bytes = new TextEncoder().encode(input.slice(0, TABLE_BYTES))
  const clipped = incomplete || input.length > TABLE_BYTES || bytes.length > TABLE_BYTES
  const text = new TextDecoder().decode(bytes.subarray(0, TABLE_BYTES)).replace(/^\uFEFF/, "")
  const records: string[][] = []
  let row: string[] = []
  let field = ""
  let quoted = false
  let closed = false
  let columnsCapped = false
  let rowsCapped = false
  const finishField = () => {
    if (row.length < TABLE_COLUMNS) row.push(field)
    else columnsCapped = true
    field = ""
    closed = false
  }
  for (let index = 0; index < text.length; index++) {
    const char = text[index]
    if (quoted) {
      if (char !== '"') field += char
      else if (text[index + 1] === '"') {
        field += '"'
        index++
      } else {
        quoted = false
        closed = true
      }
    } else if (char === delimiter) finishField()
    else if (char === "\r" || char === "\n") {
      finishField()
      records.push(row)
      row = []
      if (char === "\r" && text[index + 1] === "\n") index++
      if (records.length === TABLE_ROWS + 1 && index + 1 < text.length) {
        rowsCapped = true
        break
      }
    } else if (char === '"' && !field && !closed) quoted = true
    else if (closed || char === '"')
      throw new Error("Invalid quoted field. Download to inspect this table.")
    else field += char
  }
  if (quoted && !clipped) throw new Error("Unclosed quoted field. Download to inspect this table.")
  if (!clipped && !rowsCapped && (field || row.length || closed)) {
    finishField()
    records.push(row)
  }
  const headers = records.shift() ?? []
  const columns = Math.max(headers.length, ...records.map((row) => row.length), 0)
  return {
    headers: Array.from({ length: columns }, (_, index) => headers[index] || `Column ${index + 1}`),
    rows: records,
    truncated: clipped || rowsCapped,
    columnsCapped
  }
}
