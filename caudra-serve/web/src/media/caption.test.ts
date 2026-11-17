import { expect, test } from "bun:test"

import { captionLine, imageSize, parseImageCaption, savedImageNote } from "./caption"

const HASH = "a".repeat(64)
const SPACED = "/tmp/test results/run 1/test-failed-1.png"

test.each([
  ["[image: /tmp/shot.png 66KB 1440x420]", { path: "/tmp/shot.png", size: "66 KB", width: 1440, height: 420, note: "" }],
  [`[image: ${SPACED} 1.2MB 2880x840]`, { path: SPACED, size: "1.2 MB", width: 2880, height: 840, note: "" }],
  ["[image: a.png 66KB 1440x420, downscaled from 2880x840]", { path: "a.png", size: "66 KB", width: 1440, height: 420, note: ", downscaled from 2880x840" }],
  ["[image: a.gif 3KB 10x10, re-encoded, first frame only]", { path: "a.gif", size: "3 KB", width: 10, height: 10, note: ", re-encoded, first frame only" }]
])("%s parses from its end", (text, parsed) => {
  expect(parseImageCaption(text)).toEqual(parsed)
})

test.each([
  ["Generated image saved to /tmp/art.png. Call view_image on it to see the result.", null],
  ["Generated image saved to /tmp/my art.png. Not honoured: size 4096x4096. Call view_image on it to see the result.", "Not honoured: size 4096x4096."],
  ["Generated image saved to /tmp/art.png.", null]
])("a saved image's text %s leaves its note", (text, note) => {
  expect(savedImageNote(text)).toBe(note)
})

test.each(["Image", "[image: a.png 1440x420]", "[image: a.png 66KB 1440x420", "screenshot.png · 1×1"])("%s is no image caption", (text) => {
  expect(parseImageCaption(text)).toBeNull()
})

test.each([
  ["a view_image caption", { text: `[image: ${SPACED} 66KB 1440x420]` }, { line: "test-failed-1.png · 1440×420 · 66 KB", path: SPACED }],
  ["the path the call named", { text: "[image: shot.png 66KB 1440x420]", path: "/work/shot.png" }, { line: "shot.png · 1440×420 · 66 KB", path: "/work/shot.png" }],
  ["a downscaled image", { text: "[image: a.png 66KB 1440x420, downscaled from 2880x840]" }, { line: "a.png · 1440×420 · 66 KB, downscaled from 2880×840", path: "a.png" }],
  ["a re-encoded first frame", { text: "[image: a.gif 3KB 10x10, re-encoded, first frame only]" }, { line: "a.gif · 10×10 · 3 KB, re-encoded, first frame only", path: "a.gif" }],
  ["a stored image the store measured", { text: "Generated image saved to art.png.", stored: { sha256: HASH, bytes: 2 * 1024 * 1024, width: 1024, height: 768 }, path: "out/art.png" }, { line: "art.png · 1024×768 · 2.0 MB", path: "out/art.png" }],
  ["a stored image with only a description", { text: "Screenshot", stored: { sha256: HASH, bytes: 1000 } }, { line: "Screenshot · 1 KB", path: null }]
])("%s reads as one line", (_, input, line) => {
  expect(captionLine(input)).toEqual(line)
})

test.each([
  ["inline bytes without a size", { text: "screenshot.png · 1×1" }],
  ["garbage", { text: "[image: ]" }],
  ["a saved file nothing measured", { text: "Generated image saved to art.png.", path: "art.png" }]
])("%s keeps its own text", (_, input) => {
  expect(captionLine(input)).toBeNull()
})

test.each([
  [0, "0 KB"],
  [1, "1 KB"],
  [66 * 1024, "66 KB"],
  [1024 * 1024, "1.0 MB"]
])("%d bytes read as %s", (bytes, size) => {
  expect(imageSize(bytes)).toBe(size)
})
