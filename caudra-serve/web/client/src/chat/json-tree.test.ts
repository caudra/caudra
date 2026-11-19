import { expect, test } from "bun:test"

import { jsonTree, printedPieces } from "@/chat/json-tree"

test("only whole nonempty containers read as trees", () => {
  expect(jsonTree(' {"a": 1}\n')).toEqual({ a: 1 })
  for (const text of ["42", "[]", "{}", "[1] more", "[1,]", "text"]) expect(jsonTree(text)).toBeNull()
})

test("a pretty print stays whole, while a loop's prints keep the text runs between them", () => {
  const pretty = "[\n  1\n]\n"
  expect(printedPieces(pretty)).toEqual([{ text: pretty, value: [1] }])
  const mixed = 'hi\n\n[1]\n42\r\n{"b":false}\nend\n'
  const pieces = printedPieces(mixed)
  expect(pieces.map((piece) => piece.text).join("")).toBe(mixed)
  expect(pieces.map((piece) => piece.value)).toEqual([null, [1], null, { b: false }, null])
})
