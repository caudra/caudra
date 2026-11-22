import { test, expect, type Locator, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { mkdir, readFile, rm, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"
import { startSession } from "./actions"
import { grabThumb, thumbStep, type Direction } from "./thumb"

const SUMMARY = "Change many files"
const WRAP_KEY = "caudra-editor-word-wrap"
const LONG_EVERY = 7
const LONG_WORDS = 40
const WHEEL = 600
const MAX_STEPS = 200
/** Pixels the thumb moves per step of a drag. */
const DRAG_STEP = 2
const MAX_DRAG_STEPS = 400
/** How many steps' worth one step of a drag may move before it counts as a jump. */
const JUMP = 2
/** Room above a reference line for the sticky file row, and below it for the line itself. */
const FIRST_ROW = 48
const LAST_ROW = 40
const STILL_FRAMES = 5
const MAX_FRAMES = 90
const START_FRAMES = 10
const DRAG_FRAMES = 2
const QUIET_FRAMES = 20
const LONG_FRAME_MS = 32
const TOLERANCE = 1
/** How far a section may shrink before it grows for that to count as drawing twice. */
const DIP = 50
const RESOURCE_ERROR = "Failed to load resource"
/** The most elements showing the commit's tab again may restyle, once all its diffs drew: the
 * files in view and the graph beside them, not every line of every file, some 50,000. */
const MAX_RESTYLED = 8000
const TRACE_CATEGORY = "devtools.timeline"
const exec = promisify(execFile)

const line = (tag: string, index: number, changed = false) => {
  const name = `${tag}_${index}${changed ? "_changed" : ""}`
  return index % LONG_EVERY === 3 ? `export const ${name} = "${"word ".repeat(LONG_WORDS)}${name}"` : `export const ${name} = ${index}`
}
const lines = (tag: string, count: number, changed: (index: number) => boolean = () => false) =>
  `${Array.from({ length: count }, (_, index) => line(tag, index, changed(index))).join("\n")}\n`

type Change = { path: string; before?: string; after?: string; from?: string }

/** Files of every size a commit changes: a line or two, a few runs, hundreds of lines, a whole
 * new file, a deleted one, a rename, wrapped lines and a binary. */
function changes(): Change[] {
  const made: Change[] = []
  for (let index = 0; index < 8; index++) {
    const tag = `tiny${index}`
    made.push({ path: `${tag}.ts`, before: lines(tag, 40), after: lines(tag, 40, line => line === 5 + index || (index % 3 === 0 && line === 30)) })
  }
  for (let index = 0; index < 6; index++) {
    const tag = `medium${index}`
    made.push({ path: `${tag}.ts`, before: lines(tag, 200), after: lines(tag, 200, line => (line >= 20 + index && line < 40 + index) || (line >= 120 && line < 140)) })
  }
  for (const [index, every] of [[0, 4], [1, 2]]) {
    const tag = `large${index}`
    made.push({ path: `${tag}.ts`, before: lines(tag, 700), after: lines(tag, 700, line => line >= 40 && line < 640 && line % every === 0) })
  }
  for (let index = 0; index < 2; index++) {
    const tag = `wrapped${index}`
    const long = (changed: boolean) => `${Array.from({ length: 120 }, (_, line) => `export const ${tag}_${line}${changed && line % 4 === 0 ? "_changed" : ""} = "${"word ".repeat(LONG_WORDS)}"`).join("\n")}\n`
    made.push({ path: `${tag}.ts`, before: long(false), after: long(true) })
  }
  made.push({ path: "fresh.ts", after: lines("fresh", 800) })
  made.push({ path: "deleted.ts", before: lines("deleted", 150) })
  made.push({ path: "new-name.ts", from: "old-name.ts", before: lines("renamed", 100), after: lines("renamed", 100, line => line === 50) })
  made.push({ path: "image.bin", before: "\0\x01\x02before\0", after: "\0\x01\x02after\0\x03" })
  return made
}

async function openSession(page: Page, name: string) {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const root = join(runtime.project, name)
  const git = (...args: string[]) => exec("git", args, { cwd: root, env: runtime.env })
  await mkdir(root, { recursive: true })
  await git("init", "-q", "-b", "main")
  await git("config", "user.name", "Commit scroll test")
  await git("config", "user.email", "commit-scroll@example.invalid")
  await git("config", "commit.gpgsign", "false")
  for (const change of changes()) if (change.before !== undefined) await writeFile(join(root, change.from ?? change.path), change.before)
  await git("add", ".")
  await git("commit", "-q", "-m", "test: commit scroll base")
  for (const change of changes()) {
    if (change.from) await rm(join(root, change.from))
    if (change.after === undefined) await rm(join(root, change.path))
    else await writeFile(join(root, change.path), change.after)
  }
  await git("add", "-A")
  await git("commit", "-q", "-m", SUMMARY)
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await startSession(page, root)
  return new URL(page.url()).pathname
}

/** Opens the commit in its tab, freshly drawn, and returns its scroller. */
async function openCommit(page: Page, session: string, wrap: boolean) {
  await page.evaluate(([key, value]) => localStorage.setItem(key, value), [WRAP_KEY, wrap ? "on" : "off"])
  await page.goto(`${session}?panel=changes`)
  await page.getByRole("button", { name: "More Actions…", exact: true }).click()
  await page.getByRole("menuitem", { name: "Open Graph", exact: true }).click()
  const commits = page.getByRole("grid", { name: "Commits", exact: true })
  await commits.getByRole("row", { name: SUMMARY, exact: true }).click()
  await commits.focus()
  await page.keyboard.press("Enter")
  await expect(page.getByTestId("commit-tab").filter({ hasText: SUMMARY })).toHaveAttribute("aria-selected", "true")
  const header = page.locator('header[aria-label="Commit"]').filter({ visible: true })
  await expect(header).toContainText(SUMMARY)
  const scroller = header.locator("..")
  await expect(scroller.locator(".cm-line").first()).toBeVisible()
  await scroller.evaluate((element, longFrame) => {
    const record = { heights: {} as Record<string, number[]>, longFrames: 0 }
    Object.assign(window, { commitScroll: record })
    const observer = new ResizeObserver(entries => {
      for (const { target } of entries) {
        const label = target.getAttribute("aria-label")!
        const height = Math.round(target.getBoundingClientRect().height)
        const seen = (record.heights[label] ??= [])
        if (seen.at(-1) !== height) seen.push(height)
      }
    })
    for (const section of element.querySelectorAll(":scope > section")) observer.observe(section)
    let last = performance.now()
    const tick = (now: number) => {
      if (now - last > longFrame) record.longFrames++
      last = now
      requestAnimationFrame(tick)
    }
    requestAnimationFrame(tick)
  }, LONG_FRAME_MS)
  return scroller
}

/** Waits for input to start moving the scroller, if it will, then for its position and height to hold. */
const settle = (scroller: Locator) => scroller.evaluate((element, [start, still, most]) => new Promise<void>(resolve => {
  const from = element.scrollTop
  let last = `${from}/${element.scrollHeight}`
  let held = 0
  let frames = 0
  let started = false
  const tick = () => {
    frames++
    const now = `${element.scrollTop}/${element.scrollHeight}`
    started ||= element.scrollTop !== from || frames >= start
    held = now === last ? held + 1 : 0
    last = now
    if ((started && held >= still) || frames >= most) resolve()
    else requestAnimationFrame(tick)
  }
  requestAnimationFrame(tick)
}), [START_FRAMES, STILL_FRAMES, MAX_FRAMES])

const frames = (scroller: Locator, count: number) => scroller.evaluate((_, count) => new Promise<void>(resolve => {
  let left = count
  const tick = () => (--left <= 0 ? resolve() : requestAnimationFrame(tick))
  requestAnimationFrame(tick)
}), count)

/** The scroller's position and where each line in view starts, by its text, which the fixture
 * keeps unique. It reads them as the next frame paints, from a ResizeObserver made after the
 * page's own: the page puts what it shows back from its observers, so a read between a change
 * and the next frame sees a layout no frame paints. */
const probe = (scroller: Locator) => scroller.evaluate(element => new Promise<{ scrollTop: number; scrollHeight: number; clientHeight: number; bar: number; max: number; top: number; bottom: number; lines: Record<string, number> }>(resolve => {
  const observer = new ResizeObserver(() => {
    observer.disconnect()
    const view = element.getBoundingClientRect()
    const lines: Record<string, number> = {}
    const repeated = new Set<string>()
    for (const line of element.querySelectorAll<HTMLElement>(".cm-content > .cm-line")) {
      const top = line.getBoundingClientRect().top
      const text = line.textContent!
      if (top < view.top || top >= view.bottom || !text) continue
      if (text in lines) repeated.add(text)
      lines[text] = top
    }
    for (const text of repeated) delete lines[text]
    const { scrollTop, scrollHeight, clientHeight } = element
    resolve({ scrollTop, scrollHeight, clientHeight, bar: (element as HTMLElement).offsetWidth - element.clientWidth, max: scrollHeight - clientHeight, top: view.top, bottom: view.bottom, lines })
  })
  observer.observe(element)
}))

type Probe = Awaited<ReturnType<typeof probe>>

/** The line nearest the scroller's middle of those a move of `delta` leaves in view. */
const reference = ({ lines, top, bottom }: Probe, delta: number) => Object.entries(lines)
  .filter(([, at]) => at - delta >= top + FIRST_ROW && at - delta < bottom - LAST_ROW)
  .sort(([, a], [, b]) => Math.abs(a - (top + bottom) / 2) - Math.abs(b - (top + bottom) / 2))[0]?.[0]

/** Where the line nearest the scroller's middle draws over the coming frames, each read as its
 * frame paints, as `probe` reads; the scroller's own position, while no line shows. */
const restless = (scroller: Locator) => scroller.evaluate((element, frames) => new Promise<number[]>(resolve => {
  const seen: number[] = []
  let line: Element | undefined
  const observer = new ResizeObserver(() => {
    const view = element.getBoundingClientRect()
    const middle = (view.top + view.bottom) / 2
    line ??= [...element.querySelectorAll(".cm-content > .cm-line")]
      .filter(each => { const { top } = each.getBoundingClientRect(); return top >= view.top && top < view.bottom })
      .sort((a, b) => Math.abs(a.getBoundingClientRect().top - middle) - Math.abs(b.getBoundingClientRect().top - middle))[0]
    seen.push(line ? Math.round(line.getBoundingClientRect().top - view.top) : element.scrollTop)
    observer.unobserve(element)
    if (seen.length > frames) {
      observer.disconnect()
      resolve([...new Set(seen)])
    } else requestAnimationFrame(() => observer.observe(element))
  })
  observer.observe(element)
}), QUIET_FRAMES)

/** What the sections' heights and the frames tell about the run, for reading a failure. */
async function evidence(page: Page, name: string) {
  const { heights, longFrames } = await page.evaluate(() => (window as unknown as { commitScroll: { heights: Record<string, number[]>; longFrames: number } }).commitScroll)
  const twice = Object.entries(heights).filter(([, seen]) => seen.some((height, index) => index > 0 && height < seen[index - 1] - DIP && seen.slice(index + 1).some(later => later > height + DIP)))
  console.log(`${name}: ${longFrames} frames over ${LONG_FRAME_MS}ms; ${twice.length} sections shrank before they grew${twice.length ? `, as ${twice[0][0]}: ${twice[0][1].join(" -> ")}` : ""}`)
}

async function wheelCase(page: Page, scroller: Locator, name: string, direction: Direction) {
  const failures: string[] = []
  const delta = direction === "down" ? WHEEL : -WHEEL
  if (direction === "up") await scroller.evaluate(element => { element.scrollTop = element.scrollHeight })
  await settle(scroller)
  const opened = (await probe(scroller)).scrollTop
  if (direction === "down" && opened > 0) failures.push(`${name}: the page scrolled itself to ${opened} as it opened`)
  const box = (await scroller.boundingBox())!
  await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2)
  let resting: { text: string; top: number } | null = null
  for (let index = 0; index < MAX_STEPS; index++) {
    const before = await probe(scroller)
    if (resting && resting.text in before.lines && Math.abs(before.lines[resting.text] - resting.top) > TOLERANCE)
      failures.push(`${name}, before step ${index}: "${resting.text.slice(0, 32)}" moved ${(resting.top - before.lines[resting.text]).toFixed(1)} with no input`)
    if (direction === "down" ? before.scrollTop >= before.max - 1 : before.scrollTop <= 0) break
    const text = reference(before, delta)
    await page.mouse.wheel(0, delta)
    await settle(scroller)
    const after = await probe(scroller)
    const clamped = after.scrollTop <= 0 || after.scrollTop >= after.max - 1
    if (text !== undefined && !clamped) {
      const moved = text in after.lines ? before.lines[text] - after.lines[text] : null
      if (moved === null || Math.abs(moved - delta) > TOLERANCE)
        failures.push(`${name}, step ${index} (scrollTop ${before.scrollTop.toFixed(0)} -> ${after.scrollTop.toFixed(0)}, height ${before.scrollHeight} -> ${after.scrollHeight}): "${text.slice(0, 32)}" moved ${moved?.toFixed(1) ?? "out of view"} for a wheel of ${delta}`)
    }
    const kept = reference(after, 0)
    resting = kept === undefined ? null : { text: kept, top: after.lines[kept] }
  }
  return failures
}

/** Drags the scroller's thumb from one end and reports each step where the content moved against
 * the drag, or by far more than the thumb moved it. */
async function dragCase(page: Page, scroller: Locator, name: string, direction: Direction) {
  const failures: string[] = []
  await scroller.evaluate((element, down) => { element.scrollTop = down ? 0 : element.scrollHeight }, direction === "down")
  await settle(scroller)
  const thumb = await grabThumb(page, scroller)
  const sign = direction === "down" ? 1 : -1
  const origin = (await probe(scroller)).scrollTop
  const heights: number[] = []
  for (let index = 1; index <= MAX_DRAG_STEPS; index++) {
    const before = await probe(scroller)
    if (direction === "down" ? before.scrollTop >= before.max - 1 : before.scrollTop <= 0) break
    const expected = thumbStep(DRAG_STEP, before)
    const text = reference(before, sign * expected)
    await thumb.move(sign * index * DRAG_STEP)
    await frames(scroller, DRAG_FRAMES)
    const after = await probe(scroller)
    heights.push(after.scrollHeight)
    if (index === 1 && after.scrollTop === before.scrollTop) {
      failures.push(`${name}: the drag did not move the scroller from ${before.scrollTop}`)
      break
    }
    if (text === undefined) continue
    const moved = text in after.lines ? sign * (before.lines[text] - after.lines[text]) : null
    const at = `${name}, step ${index} (scrollTop ${before.scrollTop.toFixed(0)} -> ${after.scrollTop.toFixed(0)}, height ${before.scrollHeight} -> ${after.scrollHeight})`
    if (moved === null) failures.push(`${at}: "${text.slice(0, 32)}" left the view for a step of ${expected.toFixed(0)}`)
    else if (moved < -TOLERANCE) failures.push(`${at}: "${text.slice(0, 32)}" moved ${moved.toFixed(1)} against the drag`)
    else if (moved > JUMP * expected) failures.push(`${at}: "${text.slice(0, 32)}" jumped ${moved.toFixed(1)} for a step of ${expected.toFixed(0)}`)
  }
  await thumb.release()
  await settle(scroller)
  const end = (await probe(scroller)).scrollTop
  const positions = await restless(scroller)
  if (positions.length > 1) failures.push(`${name}: kept moving after the drag: ${positions.join(", ")}`)
  console.log(`${name}: the thumb moved scrollTop ${origin.toFixed(0)} -> ${end.toFixed(0)}, scrollHeight over the drag ${[...new Set(heights)].join(", ")}`)
  return failures
}

/** Scrolls the page to its end a view at a time, letting the diffs near each view draw. */
async function scrollThrough(scroller: Locator) {
  for (let step = 0; step < MAX_STEPS; step++) {
    const end = await scroller.evaluate(element => {
      element.scrollTop += element.clientHeight
      return element.scrollTop >= element.scrollHeight - element.clientHeight - 1
    })
    await settle(scroller)
    if (end) return
  }
}

/** How many elements Chrome restyles while `run` runs. */
async function restyled(page: Page, run: () => Promise<void>) {
  const browser = page.context().browser()!
  await browser.startTracing(page, { categories: [TRACE_CATEGORY] })
  await run()
  const { traceEvents } = JSON.parse((await browser.stopTracing()).toString()) as { traceEvents: { name: string; args?: { elementCount?: number } }[] }
  return traceEvents.filter(event => event.name === "UpdateLayoutTree").reduce((sum, event) => sum + (event.args?.elementCount ?? 0), 0)
}

test("a commit's page shown again restyles only the files in view", async ({ page }, info) => {
  test.skip(info.project.name !== "desktop", "The commit and graph tabs share a desktop pane")
  test.setTimeout(CASE_TIMEOUT)
  const session = await openSession(page, `commit-reveal-${info.project.name}`)
  const scroller = await openCommit(page, session, false)
  await scrollThrough(scroller)
  const tab = page.getByTestId("commit-tab").filter({ hasText: SUMMARY })
  await page.getByTestId("graph-tab").click()
  await expect(tab).toHaveAttribute("aria-selected", "false")
  const count = await restyled(page, async () => {
    await tab.click()
    await expect(tab).toHaveAttribute("aria-selected", "true")
    await frames(scroller, QUIET_FRAMES)
  })
  console.log(`showing the commit again restyled ${count} elements`)
  expect(count).toBeLessThan(MAX_RESTYLED)
})

const CASES = [false, true].flatMap(wrap => (["wheel", "drag"] as const).flatMap(input => (["down", "up"] as const).map(direction => ({ wrap, input, direction }))))

const CASE_TIMEOUT = 300_000

/** Playwright's trace snapshots read the style of every element on the page, which the restyle
 * count would include. */
test.use({ launchOptions: { ignoreDefaultArgs: ["--hide-scrollbars"] }, trace: "off" })

for (const { wrap, input, direction } of CASES) {
  const name = `${input} ${direction}, wrap ${wrap ? "on" : "off"}`
  test(`a commit's page holds still under a ${name} while its diffs load`, async ({ page }, info) => {
    test.skip(info.project.name !== "desktop", "The wheel and thumb cases need a desktop pane")
    test.setTimeout(CASE_TIMEOUT)
    const errors: string[] = []
    page.on("pageerror", error => errors.push(error.message))
    page.on("console", message => { if (message.type() === "error" && !message.text().startsWith(RESOURCE_ERROR)) errors.push(message.text()) })
    const session = await openSession(page, `commit-scroll-${info.project.name}-${input}-${direction}-${wrap ? "wrap" : "nowrap"}`)
    const scroller = await openCommit(page, session, wrap)
    const failures = await (input === "wheel" ? wheelCase : dragCase)(page, scroller, name, direction)
    await evidence(page, name)
    expect(failures).toEqual([])
    expect(errors).toEqual([])
  })
}
