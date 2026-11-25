import { describe, expect, test } from "bun:test"

import type { ToolOutput } from "@/acp/structured"
import { NO_USAGE, type Turn } from "@/chat/turns"
import type { ChatItem } from "@/chat/types"
import {
  artifactFileName,
  autoOpens,
  selectArtifact,
  sessionArtifacts,
  watchArtifacts,
  type ArtifactWatch,
  type AutoOpen
} from "./artifacts"
import type { MediaItem } from "./model"

const SESSION = "session"
const OTHER_SESSION = "other"
const TURN = "turn:1"
const NEXT_TURN = "turn:2"
const REPORT = "Build report"
const NOTES = "Release notes"
const [FIRST, SECOND, THIRD, FOURTH] = ["a", "b", "c", "d"].map((digit) => digit.repeat(64))
const TABLE_PATH = "/project/chart.csv"
const BOOK_PATH = "/project/budget.xlsx"
const OTHER_BOOK_PATH = "/project/forecast.xlsx"
const FLOW_PATH = "/project/flow.excalidraw"
const MAP_PATH = "/project/map.excalidraw"
const OPEN: AutoOpen = { enabled: true, phone: false, panel: "chat", busy: false, dismissed: false }

function tool(key: string, output: ToolOutput): ChatItem {
  return { type: "tool", key, id: key, early: null, call: { structured: { output } } } as unknown as ChatItem
}

function page(key: string, sha256: string, title: string | null = REPORT): ChatItem {
  return tool(key, { HtmlRender: { title, media: { sha256, bytes: 1 }, bytes: 1 } })
}

function image(key: string, sha256: string): ChatItem {
  return tool(key, { Image: { source: { type: "media", media_type: "image/png", sha256, bytes: 1 }, text: "Chart" } })
}

function sheet(key: string, sha256: string, path = BOOK_PATH): ChatItem {
  return tool(key, { Sheet: { action: "set", path, media: { sha256, bytes: 1 }, sheets: ["Q1"], text: "" } })
}

function drawing(key: string, sha256: string, path = FLOW_PATH, action: "add" | "read" = "add"): ChatItem {
  return tool(key, { Drawing: { action, path, media: { sha256, bytes: 1 }, text: "" } })
}

function turn(id: string, items: string[]): Turn {
  return { id, prompt: null, items, state: "running", startedAt: null, endedAt: null, usage: NO_USAGE }
}

function entities(...items: ChatItem[]): Record<string, ChatItem> {
  return Object.fromEntries(items.map((item) => [item.key, item]))
}

describe("sessionArtifacts", () => {
  test("pages titled alike are versions of one page, oldest first", () => {
    const artifacts = sessionArtifacts([page("1", FIRST), page("2", SECOND, NOTES), page("3", THIRD)])
    expect(artifacts.map((artifact) => [artifact.title, artifact.versions.map((version) => version.hash)])).toEqual([
      [REPORT, [FIRST, THIRD]],
      [NOTES, [SECOND]]
    ])
  })

  test("a page rendered again unchanged adds no version", () => {
    expect(sessionArtifacts([page("1", FIRST), page("2", FIRST)])[0].versions.map((version) => version.origin)).toEqual(["1"])
  })

  test("untitled pages and stored images each stand alone", () => {
    const artifacts = sessionArtifacts([page("1", FIRST, null), page("2", SECOND, null), image("3", THIRD), image("4", FOURTH)])
    expect(artifacts.map((artifact) => artifact.versions.length)).toEqual([1, 1, 1, 1])
    expect(artifacts.map((artifact) => artifact.id)).toEqual([`media:${FOURTH}`, `media:${THIRD}`, `media:${SECOND}`, `media:${FIRST}`])
  })

  test("the versions sheet calls stored of one workbook are versions of it", () => {
    const artifacts = sessionArtifacts([sheet("1", FIRST), sheet("2", SECOND, OTHER_BOOK_PATH), sheet("3", THIRD), sheet("4", THIRD)])
    expect(artifacts.map(({ id, kind, title, versions }) => [id, kind, title, versions.map((version) => version.hash)])).toEqual([
      [`sheet:${BOOK_PATH}`, "sheet", "budget.xlsx", [FIRST, THIRD]],
      [`sheet:${OTHER_BOOK_PATH}`, "sheet", "forecast.xlsx", [SECOND]]
    ])
    expect(selectArtifact(artifacts, { media: FIRST })).toMatchObject({ artifact: { id: `sheet:${BOOK_PATH}` }, version: 0, pinned: true })
  })

  test("the versions drawing calls read or stored of one drawing are versions of it", () => {
    const artifacts = sessionArtifacts([drawing("1", FIRST), drawing("2", SECOND, MAP_PATH), drawing("3", THIRD), drawing("4", THIRD, FLOW_PATH, "read")])
    expect(artifacts.map(({ id, kind, title, versions }) => [id, kind, title, versions.map((version) => version.hash)])).toEqual([
      [`drawing:${FLOW_PATH}`, "drawing", "flow.excalidraw", [FIRST, THIRD]],
      [`drawing:${MAP_PATH}`, "drawing", "map.excalidraw", [SECOND]]
    ])
    expect(selectArtifact(artifacts, { media: FIRST })).toMatchObject({ artifact: { id: `drawing:${FLOW_PATH}` }, version: 0, pinned: true })
  })

  test("a project file is one artifact without a hash", () => {
    const write = tool("1", { WriteCode: { path: TABLE_PATH } } as unknown as ToolOutput)
    const [artifact] = sessionArtifacts([write, tool("2", { WriteCode: { path: TABLE_PATH } } as unknown as ToolOutput)])
    expect(artifact).toMatchObject({ kind: "csv", versions: [{ hash: null, origin: "1" }] })
  })
})

describe("selectArtifact", () => {
  const artifacts = sessionArtifacts([page("1", FIRST), image("2", SECOND), page("3", THIRD)])

  test("a media hash pins its version", () => {
    expect(selectArtifact(artifacts, { media: FIRST })).toMatchObject({ artifact: { title: REPORT }, version: 0, pinned: true })
  })

  test("an artifact id follows its latest version", () => {
    expect(selectArtifact(artifacts, { artifact: `media:${SECOND}` })).toMatchObject({ version: 0, pinned: false })
    expect(selectArtifact(artifacts, { artifact: `page:${REPORT}` })).toMatchObject({ version: 1, pinned: false })
  })

  test("without a choice the artifact changed last shows", () => {
    expect(selectArtifact(artifacts, {})).toMatchObject({ artifact: { title: REPORT }, version: 1 })
  })

  test.each([{ media: FOURTH }, { artifact: "page:Missing" }])("an unknown choice selects nothing", (choice) => {
    expect(selectArtifact(artifacts, choice)).toBeNull()
  })
})

describe("watchArtifacts", () => {
  const first = page("1", FIRST)
  const second = image("2", SECOND)
  const keys = (fresh: MediaItem[]) => fresh.map((item) => item.source?.type === "media" && item.source.sha256)

  test("what a replay shows is never fresh", () => {
    const { watch, fresh } = watchArtifacts(null, SESSION, false, turn(TURN, ["1"]), entities(first))
    expect(fresh).toEqual([])
    expect(watchArtifacts(watch, SESSION, true, turn(TURN, ["1"]), entities(first)).fresh).toEqual([])
  })

  test("media a ready session's last turn shows anew is fresh once", () => {
    const seeded = watchArtifacts(null, SESSION, false, turn(TURN, ["1"]), entities(first)).watch
    const grown = watchArtifacts(seeded, SESSION, true, turn(TURN, ["1", "2"]), entities(first, second))
    expect(keys(grown.fresh)).toEqual([SECOND])
    expect(watchArtifacts(grown.watch, SESSION, true, turn(TURN, ["1", "2"]), entities(first, second)).fresh).toEqual([])
  })

  test("every artifact of a new turn is fresh", () => {
    const seeded: ArtifactWatch = { session: SESSION, turn: TURN, seen: new Set() }
    expect(keys(watchArtifacts(seeded, SESSION, true, turn(NEXT_TURN, ["1"]), entities(first)).fresh)).toEqual([FIRST])
  })

  test("another session starts seen", () => {
    const seeded: ArtifactWatch = { session: OTHER_SESSION, turn: TURN, seen: new Set() }
    expect(watchArtifacts(seeded, SESSION, true, turn(TURN, ["1"]), entities(first)).fresh).toEqual([])
  })
})

test.each<[Partial<AutoOpen>, boolean]>([
  [{}, true],
  [{ panel: "preview" }, true],
  [{ panel: "preview", busy: true }, false],
  [{ panel: "files" }, false],
  [{ enabled: false }, false],
  [{ phone: true }, false],
  [{ dismissed: true }, false]
])("auto-open with %o is %p", (change, expected) => {
  expect(autoOpens({ ...OPEN, ...change })).toBe(expected)
})

test.each<[MediaItem, string | undefined, string]>([
  [{ kind: "html", title: "Build report", source: { type: "media", sha256: FIRST, bytes: 1 } }, undefined, "Build report.html"],
  [{ kind: "html", title: "a/b: c", source: { type: "media", sha256: FIRST, bytes: 1 } }, undefined, "b  c.html"],
  [{ kind: "image", title: "Chart", source: { type: "media", sha256: FIRST, bytes: 1 } }, "image/jpeg", "Chart.jpg"],
  [{ kind: "image", title: "chart.png", source: { type: "media", sha256: FIRST, bytes: 1 } }, "image/png", "chart.png"],
  [{ kind: "svg", title: "", source: { type: "media", sha256: FIRST, bytes: 1 } }, undefined, "artifact.svg"],
  [{ kind: "sheet", title: "budget", source: { type: "media", sha256: FIRST, bytes: 1 } }, undefined, "budget.xlsx"],
  [{ kind: "drawing", title: "flow.excalidraw", source: { type: "media", sha256: FIRST, bytes: 1 } }, "text/plain", "flow.excalidraw"],
  [{ kind: "audio", title: "Attached audio", source: { type: "media", sha256: FIRST, bytes: 1 } }, "audio/wav", "Attached audio.wav"],
  [{ kind: "video", title: "demo.webm", source: { type: "media", sha256: FIRST, bytes: 1 } }, "video/webm", "demo.webm"],
  [{ kind: "video", title: "Clip", source: { type: "media", sha256: FIRST, bytes: 1 } }, "application/octet-stream", "Clip"]
])("a copy of %o served as %p is named %p", (item, contentType, name) => {
  expect(artifactFileName(item, contentType)).toBe(name)
})
