import { afterEach, expect, jest, mock, spyOn, test } from "bun:test"
import { act } from "react"
import { createRoot } from "react-dom/client"

import { signedIn } from "@/lib/api"
import { framePath, nodeIdSchema } from "@/lib/node"
import { DEVICE_TOKEN } from "@/store/shell"
import { frameTicket, playTicket, svgFrameTicket } from "./client"
import type { FileMedia, MediaSource } from "@/media/model"
import PlaybackPreview, { playbackSession } from "./playback-preview"
import SvgPreview from "./svg-preview"

const HASH = "a".repeat(64)
const TOKEN = "private-device-token"
const TICKET = "t".repeat(43)
const NODE = nodeIdSchema.parse("a".repeat(43))
const INSTANCE = "first-instance"
const LIFETIME = 600_000
const STORED: MediaSource = { type: "media", sha256: HASH, bytes: 44 }
const FILE: MediaSource = {
  type: "file", path: "clip #1.wav", worktreeId: "tree", includeIgnored: true
}
const VERSION = "c".repeat(32)
const FILE_PLAY = "/f/self/worktrees/tree/play?path=clip+%231.wav&include_ignored=true&"
const REFUSAL = "The file changed after this version of it was read"
const CLEANUP: (() => void)[] = []

globalThis.IS_REACT_ACT_ENVIRONMENT = true

afterEach(() => {
  for (const cleanup of CLEANUP.splice(0).reverse()) cleanup()
  mock.restore()
  jest.useRealTimers()
  localStorage.clear()
})

test.each(["play", "svg-frame"] as const)("%s tickets bind stored and worktree sources without exposing the token", async (kind) => {
  for (const source of [STORED, FILE]) {
    const path = source === FILE
      ? `/f/self/worktrees/tree/${kind}?path=clip+%231.wav&include_ignored=true&`
      : `/f/self/media/${HASH}/${kind}?`
    const url = `${path}ticket=${TICKET}`
    const fetch = mock(async (_input: string | URL | Request, _init?: RequestInit) => Response.json({
      url,
      ...(kind === "play" && { expiresAt: new Date(Date.now() + LIFETIME).toISOString() })
    }))
    const send = signedIn(fetch, { getItem: () => TOKEN, setItem() {}, removeItem() {} })
    const result = await (kind === "play" ? playTicket : svgFrameTicket)(
      source, new AbortController().signal, null, send
    )
    expect(typeof result === "string" ? result : result.url).toBe(url)
    const [requested, init] = fetch.mock.calls[0]
    expect(requested).toBe(
      `${source === FILE ? "/api/n/self/worktrees/tree" : `/api/n/self/media/${HASH}`}/${kind}-ticket`
    )
    expect(new Headers(init?.headers).get("Authorization")).toBe(`Bearer ${TOKEN}`)
    expect(init?.method).toBe("POST")
    if (source === FILE)
      expect(JSON.parse(init!.body as string)).toEqual({ path: FILE.path, include_ignored: true })
    expect(`${requested} ${url} ${init?.body ?? ""}`).not.toContain(TOKEN)
  }
})

test.each([
  `/f/self/media/${"b".repeat(64)}/play?ticket=${TICKET}`,
  `/f/self/media/${HASH}/play?ticket=${TICKET}&token=${TOKEN}`,
  `https://external.invalid/f/self/media/${HASH}/play?ticket=${TICKET}`,
  `/f/self/worktrees/tree/play?path=other.wav&include_ignored=true&ticket=${TICKET}`,
  `/f/self/worktrees/tree/play?path=clip+%231.wav&ticket=${TICKET}`,
  `${FILE_PLAY}v=${VERSION}&ticket=${TICKET}`
])("rejects a ticket for another resource or with credentials: %s", async (url) => {
  const source = url.includes("worktrees") ? FILE : STORED
  await expect(playTicket(source, new AbortController().signal, null,
    async () => Response.json({ url, expiresAt: new Date().toISOString() })
  )).rejects.toThrow()
})

test.each<[string, string, boolean]>([
  ["one that plays it is accepted", `${FILE_PLAY}v=${VERSION}&ticket=${TICKET}`, true],
  ["one that plays the file as it is is refused", `${FILE_PLAY}ticket=${TICKET}`, false],
  ["one that plays another version is refused", `${FILE_PLAY}v=${"d".repeat(32)}&ticket=${TICKET}`, false],
])("a play ticket for a file at a version asks for that version, and %s", async (_, url, accepted) => {
  const send = mock(async (_path: string, _init?: RequestInit) => Response.json({ url, expiresAt: new Date().toISOString() }))
  const ticket = playTicket({ ...FILE, version: VERSION }, new AbortController().signal, null, send)
  if (accepted) expect((await ticket).url).toBe(url)
  else await expect(ticket).rejects.toThrow()
  expect(JSON.parse(send.mock.calls[0][1]?.body as string)).toEqual({ path: FILE.path, include_ignored: true, v: VERSION })
})

test.each(["play", "svg-frame"] as const)("%s ticket requests and returned URLs keep the source instance", async (kind) => {
  for (const source of [STORED, FILE]) {
    const base = source.type === "file" ? `/api/n/${NODE}/worktrees/tree` : `/api/n/${NODE}/media/${HASH}`
    const query = source.type === "file" ? "path=clip+%231.wav&include_ignored=true&" : ""
    const url = `${framePath(base)}/${kind}?${query}ticket=${TICKET}&instance=${INSTANCE}`
    const send = mock(async (_path: string, _init?: RequestInit) => Response.json({ url, ...(kind === "play" && { expiresAt: new Date().toISOString() }) }))
    const result = await (kind === "play" ? playTicket : svgFrameTicket)({ ...source, node: NODE, instance: INSTANCE }, new AbortController().signal, null, send)
    expect(typeof result === "string" ? result : result.url).toBe(url)
    expect(send.mock.calls[0][0]).toBe(`${base}/${kind}-ticket?instance=${INSTANCE}`)
    expect(send.mock.calls[0][1]?.method).toBe("POST")
    if (source.type === "file") expect(JSON.parse(send.mock.calls[0][1]?.body as string)).toEqual({ path: source.path, include_ignored: true })
  }
})

test("HTML frame tickets retain the selected instance", async () => {
  const base = `/api/n/${NODE}/media/${HASH}`
  const url = `${framePath(base)}/frame?ticket=${TICKET}&instance=${INSTANCE}`
  const send = mock(async (_path: string, _init?: RequestInit) => Response.json({ url }))
  expect(await frameTicket(HASH, new AbortController().signal, send, NODE, INSTANCE)).toBe(url)
  expect(send.mock.calls[0][0]).toBe(`${base}/frame-ticket?instance=${INSTANCE}`)
})

test.each([undefined, "another-instance"])("rejects a ticket returned from instance %s", async (instance) => {
  const url = `/f/${NODE}/media/${HASH}/play?ticket=${TICKET}${instance ? `&instance=${instance}` : ""}`
  await expect(playTicket({ ...STORED, node: NODE, instance: INSTANCE }, new AbortController().signal, null,
    async () => Response.json({ url, expiresAt: new Date().toISOString() })
  )).rejects.toThrow()
})

async function playback() {
  jest.useFakeTimers()
  const player = document.createElement("audio")
  player.preload = "none"
  const load = spyOn(player, "load").mockImplementation(() => {
    player.currentTime = 0
    player.dispatchEvent(new Event("pause"))
  })
  const play = spyOn(player, "play").mockImplementation(async () => {
    player.dispatchEvent(new Event("play"))
  })
  const issue = mock(async (_signal: AbortSignal) => ({
    url: `/f/self/media/${HASH}/play?ticket=${String(issue.mock.calls.length).padStart(43, "t")}`,
    expiresAt: new Date(Date.now() + LIFETIME).toISOString()
  }))
  const report = mock((_message: string) => {})
  const session = playbackSession(player, issue, report)
  CLEANUP.push(session.dispose)
  await Promise.resolve()
  return { player, load, play, issue, report, session }
}

test("expiry renews once and restores playback at the latest time", async () => {
  const { player, load, play, issue } = await playback()
  expect(player.preload).toBe("none")
  expect(load).not.toHaveBeenCalled()
  await player.play()
  player.dispatchEvent(new Event("loadedmetadata"))
  play.mockClear()
  player.currentTime = 27
  jest.advanceTimersByTime(LIFETIME)
  await Promise.resolve()
  expect(issue).toHaveBeenCalledTimes(2)
  expect(player.currentTime).toBe(0)
  player.dispatchEvent(new Event("loadedmetadata"))
  expect(player.currentTime).toBe(27)
  expect(play).toHaveBeenCalledTimes(1)
})

test("renewing a paused player preserves its position without starting it", async () => {
  const { player, play, session } = await playback()
  player.dispatchEvent(new Event("loadedmetadata"))
  await player.play()
  player.currentTime = 12
  player.dispatchEvent(new Event("pause"))
  play.mockClear()
  await session.refresh()
  player.dispatchEvent(new Event("loadedmetadata"))
  expect(player.currentTime).toBe(12)
  expect(play).not.toHaveBeenCalled()
})

test("a failed first play resumes even before the original metadata arrived", async () => {
  const { player, play, issue } = await playback()
  await player.play()
  Object.defineProperty(player, "error", { configurable: true, value: { code: 4 } })
  player.dispatchEvent(new Event("error"))
  await Promise.resolve()
  player.dispatchEvent(new Event("loadedmetadata"))
  expect(issue).toHaveBeenCalledTimes(2)
  expect(play).toHaveBeenCalledTimes(2)
})

test.each([2, 4])("a network or forbidden source error (%i) refreshes and resumes without a retry loop", async (code) => {
  const { player, play, issue, report } = await playback()
  await player.play()
  player.dispatchEvent(new Event("loadedmetadata"))
  player.currentTime = 8
  Object.defineProperty(player, "error", { configurable: true, value: { code } })
  player.dispatchEvent(new Event("pause"))
  player.dispatchEvent(new Event("error"))
  await Promise.resolve()
  player.dispatchEvent(new Event("loadedmetadata"))
  expect(issue).toHaveBeenCalledTimes(2)
  expect(player.currentTime).toBe(8)
  expect(play).toHaveBeenCalledTimes(2)
  player.dispatchEvent(new Event("error"))
  expect(issue).toHaveBeenCalledTimes(2)
  expect(report.mock.calls.at(-1)?.[0]).toContain("Retry or download")
})

test("unmount aborts issuance, removes the source and stops refresh timers", async () => {
  const { player, issue, session } = await playback()
  const pending = Promise.withResolvers<{ url: string; expiresAt: string }>()
  issue.mockImplementationOnce(() => pending.promise)
  const refresh = session.refresh()
  session.dispose()
  pending.resolve({ url: "/late", expiresAt: new Date(Date.now() + LIFETIME).toISOString() })
  await refresh
  jest.advanceTimersByTime(LIFETIME)
  expect(issue.mock.calls[0][0].aborted).toBe(true)
  expect(player.hasAttribute("src")).toBe(false)
  expect(issue).toHaveBeenCalledTimes(2)
})

function mount(item: FileMedia, changed?: () => void) {
  const container = document.createElement("div")
  const root = createRoot(container)
  const render = (next: FileMedia) => act(() => root.render(
    next.kind === "svg" ? <SvgPreview item={next} /> : <PlaybackPreview item={next} changed={changed} />
  ))
  render(item)
  CLEANUP.push(() => { act(() => root.unmount()); container.remove() })
  return { container, render }
}

test("SVG frames have an empty sandbox, no srcdoc or permissions, and a fresh ticket on reload", async () => {
  localStorage.setItem(DEVICE_TOKEN, TOKEN)
  const fetch = spyOn(globalThis, "fetch")
    .mockResolvedValueOnce(Response.json({ url: `/f/self/media/${HASH}/svg-frame?ticket=${TICKET}` }))
    .mockResolvedValueOnce(Response.json({
      url: `/f/self/media/${HASH}/svg-frame?ticket=${"u".repeat(43)}`
    }))
  const { container } = mount({ kind: "svg", title: "chart.svg", source: STORED })
  await act(async () => {})
  const frame = container.querySelector("iframe")!
  expect(frame.getAttribute("sandbox")).toBe("")
  expect(frame.hasAttribute("allow")).toBe(false)
  expect(frame.hasAttribute("srcdoc")).toBe(false)
  expect(frame.referrerPolicy).toBe("no-referrer")
  const first = frame.getAttribute("src")
  await act(async () => { container.querySelector<HTMLButtonElement>('[aria-label="Zoom in"]')!.click() })
  expect(frame.style.transform).toBe("scale(1.25)")
  expect(fetch).toHaveBeenCalledTimes(1)
  await act(async () => { container.querySelector<HTMLButtonElement>('[aria-label="Reload preview"]')!.click() })
  expect(container.querySelector("iframe")!.getAttribute("src")).not.toBe(first)
  expect(container.innerHTML).not.toContain(TOKEN)
  expect(fetch).toHaveBeenCalledTimes(2)
})

test.each(["audio", "video"] as const)("%s mounts a ticket source with native controls and no preload", async (kind) => {
  localStorage.setItem(DEVICE_TOKEN, TOKEN)
  spyOn(globalThis, "fetch").mockResolvedValue(Response.json({
    url: `/f/self/media/${HASH}/play?ticket=${TICKET}`,
    expiresAt: new Date(Date.now() + LIFETIME).toISOString()
  }))
  const { container } = mount({ kind, title: "clip", source: STORED })
  await act(async () => {})
  const player = container.querySelector(kind)!
  expect(player.getAttribute("src")).toBe(`/f/self/media/${HASH}/play?ticket=${TICKET}`)
  expect(player.hasAttribute("controls")).toBe(true)
  expect(player.getAttribute("preload")).toBe("none")
  expect(container.innerHTML).not.toContain(TOKEN)
})

test.each<[string, number, number]>([
  ["a play ticket refused because the file left its version tells the tab", 412, 1],
  ["a play ticket refused for another reason does not", 404, 0],
])("%s", async (_, status, told) => {
  spyOn(globalThis, "fetch").mockResolvedValue(Response.json({ error: REFUSAL }, { status }))
  const changed = mock(() => {})
  const { container } = mount({ kind: "audio", title: "clip", source: { ...FILE, version: VERSION } }, changed)
  await act(async () => {})
  expect(changed).toHaveBeenCalledTimes(told)
  expect(container.querySelector("audio")!.hasAttribute("src")).toBe(false)
})

test.each(["audio", "video", "svg"] as const)("equivalent %s sources survive parent rerenders without reloading", async (kind) => {
  const fetch = spyOn(globalThis, "fetch").mockResolvedValue(Response.json({
    url: `/api/n/self/media/${HASH}/${kind === "svg" ? "svg-frame" : "play"}?ticket=${TICKET}`,
    ...(kind !== "svg" && { expiresAt: new Date(Date.now() + LIFETIME).toISOString() })
  }))
  const { container, render } = mount({ kind, title: "clip", source: STORED })
  await act(async () => {})
  const player = container.querySelector("audio,video") as HTMLMediaElement | null
  const pause = player && spyOn(player, "pause")
  if (player) player.currentTime = 4
  await act(async () => { render({ kind, title: "clip", source: { ...STORED } }) })
  expect(fetch).toHaveBeenCalledTimes(1)
  if (player) {
    expect(pause).not.toHaveBeenCalled()
    expect(player.currentTime).toBe(4)
  }
})
