import { expect, test } from "bun:test"

import { openDrawing } from "@/drawing/scene"
import { EMPTY_DRAWING } from "./new-file"

test("an empty drawing opens in the drawing editor", () => {
  expect("refused" in openDrawing(EMPTY_DRAWING, EMPTY_DRAWING.length)).toBe(false)
})

