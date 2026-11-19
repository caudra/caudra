import { expect, test } from "bun:test"
import { readFileSync } from "node:fs"
import { join } from "node:path"
import { notificationResources } from "./with-notification-icon"

const FAVICON = readFileSync(join(import.meta.dirname, "../../caudra-serve/web/public/favicon.svg"), "utf8")
const LIT_CELLS = 12
const CURSOR_CELLS = 1

test("the status bar glyph is the favicon's lit cells and cursor, white on a transparent 24dp canvas", () => {
  const { icon } = notificationResources(FAVICON)

  expect(icon).toContain('android:width="24dp"')
  expect(icon).toContain('android:viewportWidth="16"')
  expect(icon.match(/android:fillColor="([^"]+)"/g)).toEqual(['android:fillColor="#FFFFFFFF"'])
  expect(icon.match(/M\d+ \d+h2v2h-2z/g)).toHaveLength(LIT_CELLS + CURSOR_CELLS)
  expect(icon).not.toContain("<rect")
})

test("the progress tracker is the whole favicon in color, background first so the cells draw over it", () => {
  const fills = notificationResources(FAVICON).tracker.match(/android:fillColor="([^"]+)"/g)

  expect(fills).toEqual(['android:fillColor="#14151a"', 'android:fillColor="#212329"', 'android:fillColor="#f5f5f2"', 'android:fillColor="#315bff"'])
})

test("the accent is the favicon's cursor color", () => {
  expect(notificationResources(FAVICON).colors).toContain('<color name="caudra_accent">#315bff</color>')
})

test("a favicon without the lit cells fails the prebuild", () => {
  expect(() => notificationResources('<svg viewBox="0 0 16 16"><rect width="16" height="16" fill="#14151a"/></svg>')).toThrow("favicon.svg has no #f5f5f2 cells")
})
