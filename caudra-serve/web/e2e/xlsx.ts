import { crc32 } from "node:zlib"

const MAIN = "http://schemas.openxmlformats.org/spreadsheetml/2006/main"
const PACKAGE = "http://schemas.openxmlformats.org/package/2006/relationships"
const OFFICE = "http://schemas.openxmlformats.org/officeDocument/2006/relationships"
const SPREADSHEET = "application/vnd.openxmlformats-officedocument.spreadsheetml"
const STYLES = `<styleSheet xmlns="${MAIN}"><fonts count="1"><font><sz val="11"/><name val="Calibri"/></font></fonts><fills count="2"><fill><patternFill patternType="none"/></fill><fill><patternFill patternType="gray125"/></fill></fills><borders count="1"><border><left/><right/><top/><bottom/><diagonal/></border></borders><cellStyleXfs count="1"><xf numFmtId="0" fontId="0" fillId="0" borderId="0"/></cellStyleXfs><cellXfs count="1"><xf numFmtId="0" fontId="0" fillId="0" borderId="0" xfId="0"/></cellXfs><cellStyles count="1"><cellStyle name="Normal" xfId="0" builtinId="0"/></cellStyles><dxfs count="1"><dxf><font><b/></font></dxf></dxfs></styleSheet>`
const LOCAL_HEADER = 0x04034b50
const CENTRAL_HEADER = 0x02014b50
const END_OF_DIRECTORY = 0x06054b50
const ZIP_VERSION = 20
const LOCAL_HEADER_BYTES = 30
const CENTRAL_HEADER_BYTES = 46
const END_OF_DIRECTORY_BYTES = 22

/** A cell of the sheet: a number, or a formula without its `=`. */
export type Cell = { at: string; value: number } | { at: string; formula: string }

/** What a one-sheet workbook holds besides its cells: defined names, and conditional formats by
 * range, each a formula without its `=`. */
export interface Extras {
  names?: Record<string, string>
  formats?: Record<string, string>
}

const escaped = (text: string) => text.replaceAll("&", "&amp;").replaceAll("<", "&lt;").replaceAll(">", "&gt;").replaceAll('"', "&quot;")
const rowOf = (at: string) => Number(at.replace(/^[A-Z]+/, ""))

/** An .xlsx file of one sheet named `sheet`, as Excel writes the parts IronCalc reads. */
export function workbook(sheet: string, cells: Cell[], { names = {}, formats = {} }: Extras = {}): Buffer {
  const rows = [...new Set(cells.map(({ at }) => rowOf(at)))].sort((a, b) => a - b)
  const data = rows
    .map((row) => {
      const inRow = cells.filter(({ at }) => rowOf(at) === row)
      return `<row r="${row}">${inRow.map((cell) => `<c r="${cell.at}">${"formula" in cell ? `<f>${escaped(cell.formula)}</f>` : `<v>${cell.value}</v>`}</c>`).join("")}</row>`
    })
    .join("")
  const conditional = Object.entries(formats)
    .map(([range, formula], index) => `<conditionalFormatting sqref="${range}"><cfRule type="expression" dxfId="0" priority="${index + 1}"><formula>${escaped(formula)}</formula></cfRule></conditionalFormatting>`)
    .join("")
  const defined = Object.entries(names)
    .map(([name, formula]) => `<definedName name="${name}">${escaped(formula)}</definedName>`)
    .join("")
  return zipped({
    "[Content_Types].xml": `<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/xl/workbook.xml" ContentType="${SPREADSHEET}.sheet.main+xml"/><Override PartName="/xl/worksheets/sheet1.xml" ContentType="${SPREADSHEET}.worksheet+xml"/><Override PartName="/xl/styles.xml" ContentType="${SPREADSHEET}.styles+xml"/></Types>`,
    "_rels/.rels": `<Relationships xmlns="${PACKAGE}"><Relationship Id="rId1" Type="${OFFICE}/officeDocument" Target="xl/workbook.xml"/></Relationships>`,
    "xl/workbook.xml": `<workbook xmlns="${MAIN}" xmlns:r="${OFFICE}"><sheets><sheet name="${escaped(sheet)}" sheetId="1" r:id="rId1"/></sheets>${defined ? `<definedNames>${defined}</definedNames>` : ""}</workbook>`,
    "xl/_rels/workbook.xml.rels": `<Relationships xmlns="${PACKAGE}"><Relationship Id="rId1" Type="${OFFICE}/worksheet" Target="worksheets/sheet1.xml"/><Relationship Id="rId2" Type="${OFFICE}/styles" Target="styles.xml"/></Relationships>`,
    "xl/styles.xml": STYLES,
    "xl/worksheets/sheet1.xml": `<worksheet xmlns="${MAIN}"><sheetData>${data}</sheetData>${conditional}</worksheet>`,
  })
}

/** A zip archive of `parts`, stored without compression. */
function zipped(parts: Record<string, string>): Buffer {
  const locals: Buffer[] = []
  const centrals: Buffer[] = []
  let offset = 0
  for (const [name, text] of Object.entries(parts)) {
    const path = Buffer.from(name)
    const body = Buffer.from(text)
    const checksum = crc32(body)
    const local = Buffer.alloc(LOCAL_HEADER_BYTES)
    local.writeUInt32LE(LOCAL_HEADER, 0)
    local.writeUInt16LE(ZIP_VERSION, 4)
    local.writeUInt32LE(checksum, 14)
    local.writeUInt32LE(body.length, 18)
    local.writeUInt32LE(body.length, 22)
    local.writeUInt16LE(path.length, 26)
    const central = Buffer.alloc(CENTRAL_HEADER_BYTES)
    central.writeUInt32LE(CENTRAL_HEADER, 0)
    central.writeUInt16LE(ZIP_VERSION, 4)
    central.writeUInt16LE(ZIP_VERSION, 6)
    central.writeUInt32LE(checksum, 16)
    central.writeUInt32LE(body.length, 20)
    central.writeUInt32LE(body.length, 24)
    central.writeUInt16LE(path.length, 28)
    central.writeUInt32LE(offset, 42)
    locals.push(local, path, body)
    centrals.push(central, path)
    offset += local.length + path.length + body.length
  }
  const directory = Buffer.concat(centrals)
  const end = Buffer.alloc(END_OF_DIRECTORY_BYTES)
  end.writeUInt32LE(END_OF_DIRECTORY, 0)
  end.writeUInt16LE(Object.keys(parts).length, 8)
  end.writeUInt16LE(Object.keys(parts).length, 10)
  end.writeUInt32LE(directory.length, 12)
  end.writeUInt32LE(offset, 16)
  return Buffer.concat([...locals, directory, end])
}
