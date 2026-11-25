import { test, expect, type Locator, type Page } from "@playwright/test"
import { execFile } from "node:child_process"
import { createHash } from "node:crypto"
import { readFileSync } from "node:fs"
import { mkdir, readFile, writeFile } from "node:fs/promises"
import { join } from "node:path"
import { promisify } from "node:util"

import { PLAY_NOTE, contained, frameName, frameTitle, markingPhrase, playbackChanged } from "../client/src/annotate/playback"
import { targetPhrase } from "../client/src/annotate/sidecar"
import { WITH_MARKS } from "../client/src/composer/draft"
import { startSession } from "./actions"
import { drawOnImage, recordPrompts, send } from "./annotate"
import { shot } from "./grab-page"
import { previewWav } from "./model"

const exec = promisify(execFile)
const WAV = "take.wav"
const VIDEO = "clip.webm"
const VIDEO_BYTES = readFileSync(new URL("./fixtures/integrations/octo-hello-greeting.webm", import.meta.url))
/** The fixture video: 96×64 pixels, eight frames a second for one second. */
const FRAME = { width: 96, height: 64 }
const VIDEO_SECONDS = 1
/** What `previewWav` holds: 65,536 samples at 8 kHz. */
const WAV_SECONDS = 8.192
const AUDIO_STRETCH = { start: 1.5, end: 3 }
const VIDEO_STRETCH = { start: 0.25, end: 0.75 }
/** Times outside each stretch, where the player waits before a note plays. */
const AUDIO_ASIDE = 6
const VIDEO_ASIDE = 0.875
/** A rectangle on the frame, corner to corner, in the frame's pixels. */
const DRAWN = { from: { x: 20, y: 12 }, to: { x: 76, y: 52 } }
const NOTE_BOX = { x: 20, y: 12, width: 56, height: 40 }
const UNIT_TOLERANCE = 2
/** How far past its box a drawn rectangle reaches, with its stroke and halo, in frame pixels. */
const MARK_REACH = 6
/** How far a channel must move for a pixel to count as drawn over. */
const DRAWN_CHANNEL = 64
const RED = [239, 68, 68]
const CHANNEL_TOLERANCE = 40
const AUDIO_TEXT = "The intro runs long"
const VIDEO_TEXT = "The logo flickers here"
const AUDIO_PROMPT = "Check the notes on the take."
const VIDEO_PROMPT = "Check the notes on the clip."
const PNG_TYPE = "image/png"
const PAGE_MEDIA = "media-src 'self' blob:"
const VERSIONED_PLAY = /\/play\?.*v=[0-9a-f]{32}&ticket=/
const WAV_ROW = /^take\.wav( |$)/
const NOTES_ROW = /\.caudra\.json/
/** A byte of the samples, which a rewrite changes. */
const REWRITTEN_BYTE = 100

type Box = { left: number; top: number; right: number; bottom: number }

function sha256(bytes: Buffer) {
  return createHash("sha256").update(bytes).digest("hex")
}

async function savedNotes(root: string, file: string) {
  return JSON.parse(await readFile(join(root, `${file}.caudra.json`), "utf8").catch(() => "null"))
}

async function serve(page: Page, name: string) {
  const runtime = JSON.parse(await readFile(process.env.E2E_RUNTIME!, "utf8"))
  const root = join(runtime.project, name)
  await mkdir(root, { recursive: true })
  await exec("git", ["init", "-q", "-b", "main"], { cwd: root, env: runtime.env })
  const { stdout } = await exec(runtime.binary, ["serve"], { env: runtime.env, cwd: runtime.project })
  await page.goto(`/${stdout.match(/#code=[A-Za-z0-9_-]+/)![0]}`)
  await expect(page.getByTestId("new-session-flow")).toBeVisible()
  return root
}

/** Moves `player` to `time` and waits until it shows it. */
function seek(player: Locator, time: number) {
  return player.evaluate((element: HTMLMediaElement, time) => new Promise<void>((resolve) => {
    element.addEventListener("seeked", () => resolve(), { once: true })
    element.currentTime = time
  }), time)
}

function position(player: Locator) {
  return player.evaluate((element: HTMLMediaElement) => ({ paused: element.paused, time: element.currentTime }))
}

/** The bounds of the pixels of the picture at `url` that show `color`, or that differ from the
 * picture at `before`, in its pixels, with its size. */
function pixelBox(page: Page, url: string, { color = null, before = null }: { color?: number[] | null; before?: string | null }) {
  return page.evaluate(async ({ url, color, before, tolerance, drawn }) => {
    const read = async (source: string) => {
      const image = new Image()
      image.src = source
      await image.decode()
      const canvas = document.createElement("canvas")
      canvas.width = image.naturalWidth
      canvas.height = image.naturalHeight
      const context = canvas.getContext("2d")!
      context.drawImage(image, 0, 0)
      return context.getImageData(0, 0, canvas.width, canvas.height)
    }
    const { width, height, data } = await read(url)
    const base = before === null ? null : (await read(before)).data
    let box: Box | null = null
    for (let index = 0; index < data.length; index += 4) {
      const hit = base
        ? [0, 1, 2].some((offset) => Math.abs(data[index + offset] - base[index + offset]) > drawn)
        : data[index + 3] > 0 && color!.every((channel, offset) => Math.abs(data[index + offset] - channel) <= tolerance)
      if (!hit) continue
      const [x, y] = [(index / 4) % width, Math.floor(index / 4 / width)]
      box = box
        ? { left: Math.min(box.left, x), top: Math.min(box.top, y), right: Math.max(box.right, x + 1), bottom: Math.max(box.bottom, y + 1) }
        : { left: x, top: y, right: x + 1, bottom: y + 1 }
    }
    return { width, height, box }
  }, { url, color, before, tolerance: CHANNEL_TOLERANCE, drawn: DRAWN_CHANNEL })
}

/** Checks that `box`, in frame pixels, holds `NOTE_BOX` and reaches at most `MARK_REACH` past it. */
function expectAroundNote(box: Box | null) {
  expect(box, "the marks were drawn").not.toBeNull()
  const note = { left: NOTE_BOX.x, top: NOTE_BOX.y, right: NOTE_BOX.x + NOTE_BOX.width, bottom: NOTE_BOX.y + NOTE_BOX.height }
  for (const side of ["left", "top", "right", "bottom"] as const) expect(Math.abs(box![side] - note[side]), side).toBeLessThanOrEqual(MARK_REACH)
}

/** The picture `element` shows, a canvas or a video's frame drawn on one, as a data URL, once it is
 * checked to export through both `toBlob` and `toDataURL`, which a canvas a cross-origin frame
 * tainted refuses. */
async function exported(element: Locator): Promise<string> {
  const { url, bytes } = await element.evaluate(async (shown: HTMLCanvasElement | HTMLVideoElement) => {
    const canvas = shown instanceof HTMLCanvasElement ? shown : document.createElement("canvas")
    if (shown instanceof HTMLVideoElement) {
      canvas.width = shown.videoWidth
      canvas.height = shown.videoHeight
      canvas.getContext("2d")!.drawImage(shown, 0, 0)
    }
    const blob = await new Promise<Blob | null>((resolve) => canvas.toBlob(resolve))
    return { url: canvas.toDataURL(), bytes: blob?.size ?? 0 }
  })
  expect(bytes, "toBlob exports the picture").toBeGreaterThan(0)
  return url
}

test("audio notes take their stretch from I, O and N, play it and stop at its end, reach the chat in words alone, and say when the file changed", async ({ page }, info) => {
  test.setTimeout(120_000)
  const errors: string[] = []
  page.on("pageerror", (error) => errors.push(error.message))
  const prompts = recordPrompts(page)
  const root = await serve(page, `playback-notes-audio-${info.project.name}`)
  const wav = previewWav()
  await writeFile(join(root, WAV), wav)
  await startSession(page, root)
  const session = new URL(page.url()).pathname
  const tree = page.getByRole("tree", { name: "Worktree files" })
  const wavRow = tree.getByRole("treeitem", { name: WAV_ROW })
  const audio = page.getByTestId("center-pane").locator("audio")
  const addNote = page.getByRole("button", { name: "Add note", exact: true })
  const note = page.getByRole("textbox", { name: "Note 1", exact: true })
  const play = page.getByRole("button", { name: `${PLAY_NOTE} note 1`, exact: true })
  const stale = page.getByRole("status").filter({ hasText: playbackChanged("audio") })

  await page.goto(`${session}?panel=files`)
  await wavRow.click()
  await expect(addNote).toBeEnabled()
  await expect(audio).toHaveAttribute("preload", "metadata")
  await expect(audio).toHaveAttribute("src", VERSIONED_PLAY)
  await seek(audio, AUDIO_STRETCH.start)
  await audio.focus()
  await page.keyboard.press("i")
  await seek(audio, AUDIO_STRETCH.end)
  await page.keyboard.press("o")
  await expect(page.getByText(markingPhrase(AUDIO_STRETCH)!, { exact: true })).toBeVisible()
  await page.keyboard.press("n")
  await expect(note).toHaveAccessibleDescription(targetPhrase({ type: "audio", ...AUDIO_STRETCH }))
  await note.fill(AUDIO_TEXT)
  await note.press("Tab")
  await expect.poll(async () => (await savedNotes(root, WAV))?.notes[0]?.text).toBe(AUDIO_TEXT)
  const { source, notes } = await savedNotes(root, WAV)
  expect(source).toMatchObject({ name: WAV, media: "audio", sha256: sha256(wav) })
  expect(source.duration).toBeCloseTo(WAV_SECONDS, 2)
  expect(notes).toMatchObject([{ id: "n1", target: { type: "audio", ...AUDIO_STRETCH }, marks: [] }])
  await shot(page, `${info.project.name}-playback-notes-audio`)

  await seek(audio, AUDIO_ASIDE)
  await play.hover()
  await play.focus()
  expect(await position(audio)).toEqual({ paused: true, time: AUDIO_ASIDE })
  await play.click()
  await expect.poll(() => position(audio)).toEqual({ paused: true, time: AUDIO_STRETCH.end })

  await page.goto(`${session}?panel=files`)
  await expect(wavRow.getByRole("img", { name: "Has notes", exact: true })).toBeVisible()
  await expect(tree.getByRole("treeitem", { name: NOTES_ROW })).toHaveCount(0)
  await wavRow.click()
  await expect(note).toHaveValue(AUDIO_TEXT)
  await page.getByRole("button", { name: "Attach to chat", exact: true }).click()
  const added = page.locator("[data-sonner-toast]").filter({ hasText: `Added Notes on ${WAV} to the chat` })
  await added.getByRole("button", { name: "Open chat", exact: true }).click()
  const chips = page.getByTestId("attachment-chip").filter({ visible: true })
  await expect(chips).toHaveCount(1)
  await expect(chips.filter({ hasText: `Notes on ${WAV}` })).toHaveCount(1)
  const prompt = await send(page, prompts, AUDIO_PROMPT)
  expect(prompt.filter((block) => block.type === "image" || block.resource?.blob !== undefined)).toEqual([])
  const words = prompt.map((block) => block.resource?.text ?? "").find((text) => text.startsWith(`Notes on audio ${JSON.stringify(WAV)}`))
  expect(words).toContain(`- Note 1 at ${targetPhrase({ type: "audio", ...AUDIO_STRETCH })}: ${JSON.stringify(AUDIO_TEXT)}`)

  await page.goto(`${session}?file=${WAV}`)
  await expect(note).toHaveValue(AUDIO_TEXT)
  await expect(stale).toHaveCount(0)
  const rewritten = Buffer.from(wav)
  rewritten[REWRITTEN_BYTE] = 0
  await writeFile(join(root, WAV), rewritten)
  await expect(stale).toBeVisible()
  await expect(note).toHaveValue(AUDIO_TEXT)
  expect(errors).toEqual([])
})

test("video notes mark the paused frame in its own pixels, show the marks over the picture, and attach the marked frame", async ({ page }, info) => {
  test.setTimeout(120_000)
  const errors: string[] = []
  page.on("pageerror", (error) => errors.push(error.message))
  const prompts = recordPrompts(page)
  const root = await serve(page, `playback-notes-video-${info.project.name}`)
  await writeFile(join(root, VIDEO), VIDEO_BYTES)
  await startSession(page, root)
  const session = new URL(page.url()).pathname
  const video = page.getByTestId("center-pane").locator("video")
  const markFrame = page.getByRole("button", { name: "Mark frame", exact: true })
  const editor = page.getByRole("dialog").filter({ has: page.getByTestId("annotate-canvas") })
  const canvas = page.getByTestId("annotate-canvas")
  const overlay = page.getByTestId("frame-marks")
  const note = page.getByRole("textbox", { name: "Note 1", exact: true })
  const play = page.getByRole("button", { name: `${PLAY_NOTE} note 1`, exact: true })

  const opened = await page.goto(`${session}?file=${VIDEO}`)
  expect(opened?.headers()["content-security-policy"]).toContain(PAGE_MEDIA)
  expect((await fetch(process.env.CAUDRA_SERVE_URL!)).headers.get("content-security-policy")).toContain(PAGE_MEDIA)
  await expect(markFrame).toBeEnabled()
  await expect(video).toHaveAttribute("src", VERSIONED_PLAY)
  expect(await video.evaluate((element: HTMLVideoElement) => new URL(element.currentSrc).origin === location.origin)).toBe(true)
  await seek(video, VIDEO_STRETCH.start)
  await page.getByRole("button", { name: "Set start", exact: true }).click()
  await seek(video, VIDEO_STRETCH.end)
  await page.getByRole("button", { name: "Set end", exact: true }).click()
  await expect(page.getByText(markingPhrase(VIDEO_STRETCH)!, { exact: true })).toBeVisible()
  await seek(video, VIDEO_ASIDE)
  await markFrame.click()
  await expect(editor).toContainText(frameTitle(VIDEO, VIDEO_STRETCH))
  await expect(canvas).toHaveAttribute("data-placed", "")
  await expect(canvas).toHaveAttribute("width", String(FRAME.width))
  await expect(canvas).toHaveAttribute("height", String(FRAME.height))
  expect(await position(video)).toEqual({ paused: true, time: VIDEO_STRETCH.start })
  const bare = await exported(canvas)
  expect((await pixelBox(page, await exported(video), { before: bare })).box, "the editor holds the paused frame as the player shows it").toBeNull()
  await editor.getByRole("button", { name: "Rectangle", exact: true }).click()
  await drawOnImage(page, DRAWN.from, DRAWN.to)
  await editor.getByRole("button", { name: "Save notes", exact: true }).click()
  await expect(editor).toHaveCount(0)

  await expect.poll(async () => (await savedNotes(root, VIDEO))?.notes.length).toBe(1)
  const { source, notes } = await savedNotes(root, VIDEO)
  expect(source).toMatchObject({ name: VIDEO, media: "video", sha256: sha256(VIDEO_BYTES), ...FRAME })
  expect(source.duration).toBeCloseTo(VIDEO_SECONDS, 1)
  expect(notes[0]).toMatchObject({ target: { type: "video", ...VIDEO_STRETCH }, marks: [{ kind: "rect", color: "red" }] })
  for (const key of ["x", "y", "width", "height"] as const)
    expect(Math.abs(notes[0].target.box[key] - NOTE_BOX[key]), key).toBeLessThanOrEqual(UNIT_TOLERANCE)

  await expect.poll(async () => (await pixelBox(page, await exported(overlay), { color: RED })).box).not.toBeNull()
  const marked = await pixelBox(page, await exported(overlay), { color: RED })
  const shown = await overlay.evaluate((element: HTMLCanvasElement) => ({ width: element.clientWidth, height: element.clientHeight }))
  const picture = contained(shown, FRAME)
  const scale = picture.width / FRAME.width
  const across = (at: number) => ((at * shown.width) / marked.width - picture.x) / scale
  const down = (at: number) => ((at * shown.height) / marked.height - picture.y) / scale
  const { left, top, right, bottom } = marked.box!
  expectAroundNote({ left: across(left), top: down(top), right: across(right), bottom: down(bottom) })
  await shot(page, `${info.project.name}-playback-notes-video`)
  await note.fill(VIDEO_TEXT)
  await note.press("Tab")
  await expect.poll(async () => (await savedNotes(root, VIDEO))?.notes[0]?.text).toBe(VIDEO_TEXT)

  await seek(video, VIDEO_ASIDE)
  await expect.poll(async () => (await pixelBox(page, await exported(overlay), { color: RED })).box).toBeNull()
  await play.hover()
  await play.focus()
  expect(await position(video)).toEqual({ paused: true, time: VIDEO_ASIDE })
  await play.click()
  await expect.poll(() => position(video)).toEqual({ paused: true, time: VIDEO_STRETCH.end })

  await page.getByRole("button", { name: "Attach to chat", exact: true }).click()
  const added = page.locator("[data-sonner-toast]").filter({ hasText: "Added 2 files to the chat" })
  await added.getByRole("button", { name: "Open chat", exact: true }).click()
  const chips = page.getByTestId("attachment-chip").filter({ visible: true })
  await expect(chips).toHaveCount(2)
  await expect(chips.filter({ hasText: `${frameName(VIDEO, 1)}${WITH_MARKS}` })).toHaveCount(1)
  await expect(chips.filter({ hasText: `Notes on ${VIDEO}` })).toHaveCount(1)
  const prompt = await send(page, prompts, VIDEO_PROMPT)
  expect(prompt.filter((block) => block.resource?.blob !== undefined), "no block carries the video").toEqual([])
  const images = prompt.filter((block) => block.type === "image")
  expect(images.map((block) => block.mimeType)).toEqual([PNG_TYPE])
  const attached = Buffer.from(images[0].data!, "base64")
  expect({ width: attached.readUInt32BE(16), height: attached.readUInt32BE(20) }).toEqual(FRAME)
  expectAroundNote((await pixelBox(page, `data:${PNG_TYPE};base64,${images[0].data}`, { before: bare })).box)
  const words = prompt.map((block) => block.resource?.text ?? "").find((text) => text.startsWith(`Notes on video ${JSON.stringify(VIDEO)}`))
  expect(words).toContain(`- Note 1 at ${targetPhrase(notes[0].target)}: ${JSON.stringify(VIDEO_TEXT)}`)
  expect(errors).toEqual([])
})
