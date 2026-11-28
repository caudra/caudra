/** A page of a test PDF: its lines of text, the first a heading, and how it is turned and
 * cropped, if it is. A crop box is [left, bottom, right, top] in PDF units. */
export type PdfPage = { lines: string[]; rotate?: number; cropBox?: readonly [number, number, number, number] }

/** Every page's media box, US Letter in PDF units. */
const MEDIA_BOX = [0, 0, 612, 792] as const

/** A comment of bytes past ASCII, which most PDFs put after the header so that they read as binary. */
const BINARY_COMMENT = "%\u00e2\u00e3\u00cf\u00d3\n"

/** A PDF of `pages`, each heading 50 units from the left of its media box and 72 below its top, at
 * least `bytes` long. An unreferenced stream follows each page's contents, so the pages after the
 * first, and the cross-reference table, lie a share of `bytes` apart, and a viewer reads each in a
 * range of its own. Without `binary`, the file is ASCII, which Files reads as text. */
export function pdfFile(pages: PdfPage[], { bytes = 0, binary = false }: { bytes?: number; binary?: boolean } = {}): Buffer {
  const font = 3 + pages.length * 2
  const filler = " ".repeat(Math.ceil(bytes / pages.length))
  const offsets: number[] = []
  let pdf = `%PDF-1.4\n${binary ? BINARY_COMMENT : ""}`
  const add = (id: number, body: string) => {
    offsets[id] = pdf.length
    pdf += `${id} 0 obj\n${body}\nendobj\n`
  }
  const stream = (data: string) => `<< /Length ${data.length} >>\nstream\n${data}\nendstream`
  add(1, "<< /Type /Catalog /Pages 2 0 R >>")
  add(2, `<< /Type /Pages /Kids [${pages.map((_, index) => `${3 + index * 2} 0 R`).join(" ")}] /Count ${pages.length} >>`)
  add(font, "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>")
  for (const [index, { rotate, cropBox }] of pages.entries()) {
    const turned = rotate === undefined ? "" : ` /Rotate ${rotate}`
    const cropped = cropBox === undefined ? "" : ` /CropBox [${cropBox.join(" ")}]`
    add(3 + index * 2, `<< /Type /Page /Parent 2 0 R /MediaBox [${MEDIA_BOX.join(" ")}]${cropped}${turned} /Resources << /Font << /F1 ${font} 0 R >> >> /Contents ${4 + index * 2} 0 R >>`)
  }
  for (const [index, { lines: [heading, ...rest] }] of pages.entries()) {
    add(4 + index * 2, stream(`BT /F1 26 Tf 50 720 Td (${heading}) Tj${rest.map((line) => ` 0 -48 Td /F1 14 Tf (${line}) Tj`).join("")} ET`))
    add(font + 1 + index, stream(filler))
  }
  const xref = pdf.length
  pdf += `xref\n0 ${offsets.length}\n0000000000 65535 f \n${offsets
    .slice(1)
    .map((offset) => `${String(offset).padStart(10, "0")} 00000 n \n`)
    .join("")}trailer\n<< /Size ${offsets.length} /Root 1 0 R >>\nstartxref\n${xref}\n%%EOF\n`
  return Buffer.from(pdf, "latin1")
}
