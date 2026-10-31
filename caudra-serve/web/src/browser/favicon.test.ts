import { expect, test } from "bun:test"
import { faviconBlob } from "./favicon"

test.each(["png", "x-icon", "vnd.microsoft.icon", "gif", "jpeg", "webp"])(
  "accepts bounded %s bytes without fetching a URL",
  async (type) => {
    const blob = faviconBlob(`data:image/${type};base64,AQID`)
    expect(blob?.type).toBe(`image/${type}`)
    expect(new Uint8Array(await blob!.arrayBuffer())).toEqual(new Uint8Array([1, 2, 3]))
  }
)

test.each([
  null,
  "https://example.test/favicon.png",
  "data:image/svg+xml;base64,PHN2Zz48L3N2Zz4=",
  "data:image/png;base64,",
  "data:image/png;base64,broken!",
  `data:image/png;base64,${btoa("x".repeat(65_537))}`,
  `data:image/png;base64,${"A".repeat(90_000)}`
])("falls back to the globe for unsafe or oversized icon input %#", (source) => {
  expect(faviconBlob(source)).toBeNull()
})
