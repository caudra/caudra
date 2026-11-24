import { test, expect, type Locator, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"
import { EFFECTS_KEY } from "../src/components/effects"
import { startSession } from "./actions"
import { grabThumb, thumbStep } from "./thumb"

const FILE = "scroll.ts"
/** A file whose few changes sit far apart, so its diff is mostly folds of unchanged lines. */
const FOLDS_FILE = "folds.ts"
const FOLDS_LINES = 1500
const FOLD_EVERY = 130
/** A file that only gains lines. */
const ADDED_FILE = "added.ts"
const ADDED_BASE = 30
const ADDED_AT = 10
const ADDED_LINES = 212
const LINE_COUNT = 600
const LONG_EVERY = 9
const LONG_WORDS = 50
const MOVED_LINES = 10
/** Edits whose removed lines another edit adds back, by index. */
const MOVES = new Map([[6, 25], [30, 3]])
const WHEEL = 400
const MAX_STEPS = 60
const STEPS_DOWN = 6
/** Pixels the thumb moves per step of a drag, and how many steps' worth one step may move before
 * it counts as a jump. */
const DRAG_STEP = 2
const MAX_DRAG_STEPS = 400
const DRAG_FRAMES = 2
const JUMP = 2
/** Room below a reference line, so the whole of it is still in view after the wheel. */
const LAST_ROW = 40
/** Frames the scroller must hold still to count as settled, frames to wait at most, and frames
 * to wait for a wheel to start scrolling. */
const STILL_FRAMES = 3
const MAX_FRAMES = 60
const START_FRAMES = 10
const QUIET_FRAMES = 20
const TOLERANCE = 1
const SPLIT_KEY = "caudra-diff-split"
const WRAP_KEY = "caudra-editor-word-wrap"
const RESOURCE_ERROR = "Failed to load resource"
const exec = promisify(execFile)

const long = (label: string) => `export const ${label} = "${"word ".repeat(LONG_WORDS)}${label}"`
const SOURCE = Array.from({ length: LINE_COUNT }, (_, index) => index % LONG_EVERY === 4 ? long(`long${index}`) : `export const value${index} = ${index}`)
const FOLDS_SOURCE = Array.from({ length: FOLDS_LINES }, (_, index) => index % LONG_EVERY === 4 ? long(`far${index}`) : `export const far${index} = ${index}`)
const ADDED_SOURCE = Array.from({ length: ADDED_BASE }, (_, index) => `export const kept${index} = ${index}`)
const ADDED_EDITED = [...ADDED_SOURCE.slice(0, ADDED_AT), ...Array.from({ length: ADDED_LINES }, (_, index) => index % LONG_EVERY === 4 ? long(`gained${index}`) : `export const gained${index} = ${index}`), ...ADDED_SOURCE.slice(ADDED_AT)]
const FOLDS_EDITED = FOLDS_SOURCE.flatMap((line, index) => index % FOLD_EVERY !== FOLD_EVERY - 1 ? [line]
  : index % (2 * FOLD_EVERY) === FOLD_EVERY - 1 ? [`export const far${index}_changed = ${index}`, `export const far${index}_added = ${index}`] : [])

type Edit = { at: number; removed: number; added: string[] }

/** Edits with varied removed and added counts and gaps, so some runs fold and some join a hunk,
 * and two of them move a block. */
function edits(): Edit[] {
  const made: Edit[] = []
  for (let at = 8, index = 0; at < LINE_COUNT - 20; index++) {
    const removed = MOVES.has(index) ? MOVED_LINES : index % 4
    made.push({ at, removed, added: [] })
    at += removed + 4 + (index * 7) % 15
  }
  made.forEach((edit, index) => {
    const source = [...MOVES].find(([, target]) => target === index)?.[0]
    if (source !== undefined) edit.added = SOURCE.slice(made[source].at, made[source].at + MOVED_LINES)
    else if (!MOVES.has(index)) {
      const count = (index * 5) % 6 || (edit.removed ? 0 : 1)
      edit.added = Array.from({ length: count }, (_, line) => line === 0 && index % 3 === 0 ? long(`added${index}_${line}`) : `export const added${index}_${line} = "${index}"`)
    }
  })
  return made
}

function edited() {
  const byLine = new Map(edits().map(edit => [edit.at, edit]))
  const lines: string[] = []
  for (let index = 0; index < SOURCE.length; index++) {
    const edit = byLine.get(index)
    if (!edit) { lines.push(SOURCE[index]); continue }
    lines.push(...edit.added)
    if (edit.removed) index += edit.removed - 1
    else lines.push(SOURCE[index])
  }
  return lines
}

async function openSession(page: Page, name: string) {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const root = join(runtime.project, name)
  const git = (...args: string[]) => exec("git", args, { cwd: root, env: runtime.env })
  await mkdir(root, { recursive: true })
  await writeFile(join(root, FILE), `${SOURCE.join("\n")}\n`)
  await writeFile(join(root, FOLDS_FILE), `${FOLDS_SOURCE.join("\n")}\n`)
  await writeFile(join(root, ADDED_FILE), `${ADDED_SOURCE.join("\n")}\n`)
  await git("init", "-q", "-b", name)
  await git("config", "user.name", "Diff scroll test")
  await git("config", "user.email", "diff-scroll@example.invalid")
  await git("config", "commit.gpgsign", "false")
  await git("add", FILE, FOLDS_FILE, ADDED_FILE)
  await git("commit", "-q", "-m", "test: diff scroll fixture")
  await writeFile(join(root, FILE), `${edited().join("\n")}\n`)
  await writeFile(join(root, FOLDS_FILE), `${FOLDS_EDITED.join("\n")}\n`)
  await writeFile(join(root, ADDED_FILE), `${ADDED_EDITED.join("\n")}\n`)
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await startSession(page, root)
  return new URL(page.url()).pathname
}

/** Waits for a wheel to start moving the scroller, if it will, then for it to hold still. */
const settle = (body: Locator) => body.evaluate((element, [start, still, most]) => new Promise<void>(resolve => {
  const from = element.scrollTop
  let last = from
  let held = 0
  let frames = 0
  let started = false
  const tick = () => {
    frames++
    started ||= element.scrollTop !== from || frames >= start
    held = element.scrollTop === last ? held + 1 : 0
    last = element.scrollTop
    if ((started && held >= still) || frames >= most) resolve()
    else requestAnimationFrame(tick)
  }
  requestAnimationFrame(tick)
}), [START_FRAMES, STILL_FRAMES, MAX_FRAMES])

/** The scroller's position, where each new-side line in view starts, and the unchanged lines in
 * view whose two sides do not start level. */
const probe = (body: Locator) => body.evaluate((element, tolerance) => {
  const view = element.getBoundingClientRect()
  const editors = [...element.querySelectorAll<HTMLElement>(".cm-editor")]
  const visible = (editor: HTMLElement | undefined) => [...editor?.querySelectorAll<HTMLElement>(".cm-content > .cm-line") ?? []]
    .map(line => ({ line, top: line.getBoundingClientRect().top }))
    .filter(({ top }) => top >= view.top && top < view.bottom)
  const lines = Object.fromEntries(visible(editors.at(-1)).map(({ line, top }) => [line.textContent!, top]))
  const misaligned: string[] = []
  if (editors.length === 2) {
    const unchanged = (line: HTMLElement) => ![...line.classList].some(name => name.startsWith("dv-line-"))
    const old = new Map(visible(editors[0]).filter(({ line }) => unchanged(line)).map(({ line, top }) => [line.textContent!, top]))
    for (const { line, top } of visible(editors[1])) {
      const pair = old.get(line.textContent!)
      if (unchanged(line) && pair !== undefined && Math.abs(pair - top) > tolerance) misaligned.push(`${line.textContent!.slice(0, 32)} old ${pair.toFixed(1)} new ${top.toFixed(1)}`)
    }
  }
  const { scrollTop, scrollHeight, clientHeight } = element
  return { scrollTop, scrollHeight, clientHeight, bar: (element as HTMLElement).offsetWidth - element.clientWidth, max: scrollHeight - clientHeight, top: view.top, bottom: view.bottom, lines, misaligned }
}, TOLERANCE)

type Probe = Awaited<ReturnType<typeof probe>>

/** The new-side line nearest the scroller's middle of those a wheel of `delta` leaves in view. */
const reference = ({ lines, top, bottom }: Probe, delta: number) => Object.entries(lines)
  .filter(([, at]) => at - delta >= top && at - delta < bottom - LAST_ROW)
  .sort(([, a], [, b]) => Math.abs(a - (top + bottom) / 2) - Math.abs(b - (top + bottom) / 2))[0]

const toBottom = (body: Locator) => body.evaluate((element, most) => new Promise<void>(resolve => {
  let frames = 0
  let held = 0
  const tick = () => {
    const bottom = element.scrollHeight - element.clientHeight
    held = element.scrollTop >= bottom - 1 ? held + 1 : 0
    element.scrollTop = element.scrollHeight
    if (held >= 3 || ++frames >= most) resolve()
    else requestAnimationFrame(tick)
  }
  tick()
}), MAX_FRAMES)

const frames = (body: Locator, count: number) => body.evaluate((_, count) => new Promise<void>(resolve => {
  let left = count
  const tick = () => (--left <= 0 ? resolve() : requestAnimationFrame(tick))
  requestAnimationFrame(tick)
}), count)

/** Whether the scroller moves at all over `frames` frames with no input. */
const restless = (body: Locator) => body.evaluate((element, frames) => new Promise<number[]>(resolve => {
  const seen = [element.scrollTop]
  const tick = () => {
    seen.push(element.scrollTop)
    if (seen.length > frames) resolve([...new Set(seen)])
    else requestAnimationFrame(tick)
  }
  requestAnimationFrame(tick)
}), QUIET_FRAMES)

type Pointer = "new text" | "old text" | "gutter"
type Focus = "unfocused" | "focused"
/** Where a wheel reaches neither editor's text, reaches only the side it is over, and reaches the
 * side that has focus: each makes a different editor correct the scroll, or none. */
const POINTERS: Record<"unified" | "split", [Pointer, Focus][]> = {
  unified: [["gutter", "unfocused"], ["new text", "focused"]],
  split: [["gutter", "unfocused"], ["old text", "unfocused"], ["new text", "focused"]],
}
const LAYOUTS = (["unified", "split"] as const).flatMap(layout => [false, true].map(wrap => ({ layout, wrap })))
const FILES = [FILE, FOLDS_FILE, ADDED_FILE]
/** The other files need only one pointer: what they test is their folds, or lines only added. */
const CASES = [
  ...FILES.flatMap(file => LAYOUTS.flatMap(({ layout, wrap }) =>
    POINTERS[layout].slice(0, file === FILE ? undefined : 1).map(([pointer, focus]) => ({ file, layout, wrap, pointer, focus, reduced: false })))),
  /** Reduced effects once made every height CodeMirror sets transition, which moved the thumb on each frame. */
  { file: ADDED_FILE, layout: "unified" as const, wrap: true, pointer: "gutter" as const, focus: "unfocused" as const, reduced: true },
]
const DRAGS = FILES.flatMap(file => LAYOUTS.flatMap(shape => (["down", "up"] as const).map(direction => ({ file, ...shape, direction }))))

async function openDiff(page: Page, session: string, file: string, layout: "unified" | "split", wrap: boolean, reduced = false) {
  await page.evaluate(([splitKey, split, wrapKey, wrapped, effectsKey, effects]) => {
    localStorage.setItem(splitKey, split)
    localStorage.setItem(wrapKey, wrapped)
    localStorage.setItem(effectsKey, effects)
  }, [SPLIT_KEY, layout, WRAP_KEY, wrap ? "on" : "off", EFFECTS_KEY, reduced ? "reduced" : "full"])
  await page.goto(`${session}?diff=${file}`)
  const diff = page.getByRole("region", { name: `Diff for ${file}`, exact: true }).filter({ visible: true })
  await expect(diff).toHaveAttribute("data-layout", layout)
  const body = diff.locator(".dv-body")
  await expect(body.locator(".cm-editor")).toHaveCount(layout === "split" ? 2 : 1)
  await expect(body.locator(".cm-line").first()).toBeVisible()
  return body
}

async function pointAt(body: Locator, pointer: Pointer) {
  const editors = body.locator(".cm-editor")
  const editor = pointer === "old text" ? editors.first() : editors.last()
  const target = (await editor.locator(pointer === "gutter" ? ".cm-gutters" : ".cm-content").boundingBox())!
  const view = (await body.boundingBox())!
  const x = pointer === "gutter" ? target.x + target.width / 2 : target.x + Math.min(target.width / 2, 120)
  return { x, y: view.y + view.height / 2 }
}

/** Steps through the diff by wheel from its bottom, up to its top and back down a little, and
 * reports each step where the line in the middle moved by other than the wheel, the split sides
 * stood out of line, the scroller kept moving after the wheel stopped, or, with reduced effects,
 * anything in the diff ran a transition. */
async function scrollCase(page: Page, session: string, { file, layout, wrap, pointer, focus, reduced }: typeof CASES[number]) {
  const name = `${file}, ${layout}, wrap ${wrap ? "on" : "off"}, pointer over ${pointer}, ${focus === "focused" ? `${layout === "split" ? "old" : "new"} side focused` : focus}${reduced ? ", reduced effects" : ""}`
  const body = await openDiff(page, session, file, layout, wrap, reduced)
  if (reduced) await body.evaluate(element => {
    element.dataset.transitions = "0"
    element.addEventListener("transitionrun", () => { element.dataset.transitions = String(Number(element.dataset.transitions) + 1) })
  })
  if (focus === "focused") await body.locator(".cm-content").first().evaluate(content => content.focus({ preventScroll: true }))
  await toBottom(body)
  await settle(body)
  const { x, y } = await pointAt(body, pointer)
  await page.mouse.move(x, y)
  const failures: string[] = []
  const step = async (delta: number, index: number) => {
    const before = await probe(body)
    const [text, top] = reference(before, delta) ?? []
    await page.mouse.wheel(0, delta)
    await settle(body)
    const after = await probe(body)
    const at = `${name}, step ${index} (scrollTop ${before.scrollTop.toFixed(1)} -> ${after.scrollTop.toFixed(1)})`
    const clamped = after.scrollTop <= 0 || after.scrollTop >= after.max - 1
    if (text !== undefined && top !== undefined && !clamped) {
      const moved = text in after.lines ? top - after.lines[text] : null
      if (moved === null || Math.abs(moved - delta) > TOLERANCE) failures.push(`${at}: "${text.slice(0, 32)}" moved ${moved?.toFixed(1) ?? "out of view"} for a wheel of ${delta}`)
    }
    if (after.misaligned.length) failures.push(`${at}: ${after.misaligned.length} lines misaligned, as ${after.misaligned[0]}`)
    return after
  }
  let index = 0
  for (let shown = await probe(body); shown.scrollTop > 0 && index < MAX_STEPS; index++) shown = await step(-WHEEL, index)
  for (let down = 0; down < STEPS_DOWN; down++) await step(WHEEL, index++)
  const positions = await restless(body)
  if (positions.length > 1) failures.push(`${name}: kept scrolling with no input: ${positions.join(", ")}`)
  const transitions = await body.getAttribute("data-transitions")
  if (reduced && transitions !== "0") failures.push(`${name}: ran ${transitions} transitions while scrolling`)
  return failures
}

test.use({ launchOptions: { ignoreDefaultArgs: ["--hide-scrollbars"] } })

test("a diff scrolls by exactly the wheel, with its split sides level, wherever the pointer and focus are", async ({ page }, info) => {
  test.skip(info.project.name !== "desktop", "Split and the pointer cases need a desktop pane")
  test.setTimeout(CASES.length * 60_000)
  const errors: string[] = []
  page.on("pageerror", error => errors.push(error.message))
  page.on("console", message => { if (message.type() === "error" && !message.text().startsWith(RESOURCE_ERROR)) errors.push(message.text()) })
  const session = await openSession(page, `diff-scroll-${info.project.name}`)
  const failures: string[] = []
  for (const shape of CASES) failures.push(...await scrollCase(page, session, shape))
  expect(failures).toEqual([])
  expect(errors).toEqual([])
})

/** Drags the diff's thumb from one end and reports each step where the line in the middle moved
 * against the drag or by far more than the thumb moved it, or the split sides stood out of line. */
async function dragCase(page: Page, session: string, { file, layout, wrap, direction }: typeof DRAGS[number]) {
  const name = `${file}, ${layout}, wrap ${wrap ? "on" : "off"}, drag ${direction}`
  const body = await openDiff(page, session, file, layout, wrap)
  if (direction === "up") await toBottom(body)
  await settle(body)
  const thumb = await grabThumb(page, body)
  const sign = direction === "down" ? 1 : -1
  const failures: string[] = []
  for (let index = 1; index <= MAX_DRAG_STEPS; index++) {
    const before = await probe(body)
    if (direction === "down" ? before.scrollTop >= before.max - 1 : before.scrollTop <= 0) break
    const expected = thumbStep(DRAG_STEP, before)
    const [text] = reference(before, sign * expected) ?? []
    await thumb.move(sign * index * DRAG_STEP)
    await frames(body, DRAG_FRAMES)
    const after = await probe(body)
    const at = `${name}, step ${index} (scrollTop ${before.scrollTop.toFixed(1)} -> ${after.scrollTop.toFixed(1)})`
    if (index === 1 && after.scrollTop === before.scrollTop) {
      failures.push(`${name}: the drag did not move the scroller from ${before.scrollTop}`)
      break
    }
    if (after.misaligned.length) failures.push(`${at}: ${after.misaligned.length} lines misaligned, as ${after.misaligned[0]}`)
    if (text === undefined) continue
    const moved = text in after.lines ? sign * (before.lines[text] - after.lines[text]) : null
    if (moved === null) failures.push(`${at}: "${text.slice(0, 32)}" left the view for a step of ${expected.toFixed(0)}`)
    else if (moved < -TOLERANCE) failures.push(`${at}: "${text.slice(0, 32)}" moved ${moved.toFixed(1)} against the drag`)
    else if (moved > JUMP * expected) failures.push(`${at}: "${text.slice(0, 32)}" jumped ${moved.toFixed(1)} for a step of ${expected.toFixed(0)}`)
  }
  await thumb.release()
  await settle(body)
  const positions = await restless(body)
  if (positions.length > 1) failures.push(`${name}: kept scrolling after the drag: ${positions.join(", ")}`)
  return failures
}

test("a diff follows its thumb, with its split sides level, through changes and folds", async ({ page }, info) => {
  test.skip(info.project.name !== "desktop", "Split and the thumb need a desktop pane")
  test.setTimeout(DRAGS.length * 60_000)
  const errors: string[] = []
  page.on("pageerror", error => errors.push(error.message))
  page.on("console", message => { if (message.type() === "error" && !message.text().startsWith(RESOURCE_ERROR)) errors.push(message.text()) })
  const session = await openSession(page, `diff-drag-${info.project.name}`)
  const failures: string[] = []
  for (const shape of DRAGS) failures.push(...await dragCase(page, session, shape))
  expect(failures).toEqual([])
  expect(errors).toEqual([])
})
