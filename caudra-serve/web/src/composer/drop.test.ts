import { expect, test } from "bun:test"

import { EMPTY_DRAFT, MAX_ATTACHMENTS, MAX_IMAGE_BYTES, type Draft } from "@/composer/draft"
import { splitDrop } from "./drop"

const PNG = "image/png"
const PDF = "application/pdf"
const file = (path: string, type: string, bytes = 1) => ({ path, file: new File([new Uint8Array(bytes)], path.split("/").at(-1)!, { type }) })
const named = (split: ReturnType<typeof splitDrop>) => ({ attached: split.attached.map(file => file.name), uploaded: split.uploaded.map(file => file.path) })

test.each<[string, ReturnType<typeof file>[], boolean, { attached: string[]; uploaded: string[] }]>([
  ["images attach and other files upload", [file("a.png", PNG), file("notes.txt", "text/plain")], true, { attached: ["a.png"], uploaded: ["notes.txt"] }],
  ["a PDF attaches where the server reads PDFs", [file("a.pdf", PDF)], true, { attached: ["a.pdf"], uploaded: [] }],
  ["a PDF uploads where it does not", [file("a.pdf", PDF)], false, { attached: [], uploaded: ["a.pdf"] }],
  ["an image in a dropped folder uploads with its folder", [file("shots/a.png", PNG)], true, { attached: [], uploaded: ["shots/a.png"] }],
  ["an image too large to attach uploads", [file("big.png", PNG, MAX_IMAGE_BYTES + 1)], true, { attached: [], uploaded: ["big.png"] }],
  ["images past the draft's room upload", [file("a.png", PNG, MAX_IMAGE_BYTES - 1), file("b.png", PNG, 2)], true, { attached: ["a.png"], uploaded: ["b.png"] }],
])("%s", (_, files, pdf, expected) => {
  expect(named(splitDrop(files, EMPTY_DRAFT, pdf))).toEqual(expected)
})

test("images past the draft's count of attachments upload", () => {
  const image = { id: "i", kind: "image" as const, name: "x.png", size: 1, mimeType: PNG, data: "" }
  const full: Draft = { ...EMPTY_DRAFT, attachments: Array.from({ length: MAX_ATTACHMENTS }, (_, index) => ({ ...image, id: `${index}` })) }
  expect(named(splitDrop([file("a.png", PNG)], full, true))).toEqual({ attached: [], uploaded: ["a.png"] })
})
