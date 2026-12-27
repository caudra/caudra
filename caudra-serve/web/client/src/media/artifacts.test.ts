import { describe, expect, test } from "bun:test"

import type { ToolOutput } from "@/acp/structured"
import { nestedScope } from "@/chat/child-calls"
import { NO_USAGE, type Turn } from "@/chat/turns"
import type { ChatItem } from "@/chat/types"
import {
  artifactFileName,
  autoOpens,
  filterArtifacts,
  selectArtifact,
  sessionArtifacts,
  shownChoice,
  versionChoice,
  watchArtifacts,
  type ArtifactFilter,
  type ArtifactWatch,
  type AutoOpen
} from "./artifacts"
import { itemMedia, type MediaItem, type MediaRole } from "./model"
import type { DrawingOutput, SheetOutput } from "./schema"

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
const PAGE_NAME = "index.html"
const PAGE_PATH = `/project/site/${PAGE_NAME}`
const ROW = "tool:batch"
const NESTED_TOOL = "drawing"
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

function sheetOutput(sha256: string, path = BOOK_PATH, action: SheetOutput["action"] = "set"): ToolOutput {
  return { Sheet: { action, path, media: { sha256, bytes: 1 }, sheets: ["Q1"], text: "" } }
}

function drawingOutput(sha256: string, path = FLOW_PATH, action: DrawingOutput["action"] = "add"): ToolOutput {
  return { Drawing: { action, path, media: { sha256, bytes: 1 }, text: "" } }
}

function sheet(key: string, sha256: string, path = BOOK_PATH): ChatItem {
  return tool(key, sheetOutput(sha256, path))
}

function drawing(key: string, sha256: string, path = FLOW_PATH, action: "add" | "read" = "add"): ChatItem {
  return tool(key, drawingOutput(sha256, path, action))
}

function batch(outputs: ToolOutput[]): ToolOutput {
  return { Batch: { entries: outputs.map((output) => ({ tool: NESTED_TOOL, effect: "mutating", summary: "", status: "Success", output })), text: "" } }
}

function snippet(outputs: ToolOutput[]): ToolOutput {
  const calls = outputs.map((output) => ({ server: NESTED_TOOL, tool: NESTED_TOOL, input: null, status: "success" as const, hosted: { tool: NESTED_TOOL, effect: "mutating" as const, output } }))
  return { Code: { code: "", calls, outcome: { status: "completed" } } }
}

function turn(id: string, items: string[]): Turn {
  return { id, prompt: null, items, state: "running", startedAt: null, endedAt: null, usage: NO_USAGE }
}

function entities(...items: ChatItem[]): Record<string, ChatItem> {
  return Object.fromEntries(items.map((item) => [item.key, item]))
}

describe("sessionArtifacts", () => {
  test("nested SVG publications group separately from pages, untitled renders and ordinary SVGs", () => {
    const svg = (sha256: string, title: string | null = REPORT): ToolOutput => ({
      SvgRender: { title, display: "inline", media: { sha256, bytes: 1 }, bytes: 1, view_box: [0, 0, 20, 10] }
    })
    const entry = tool(ROW, batch([snippet([svg(FIRST), svg(SECOND), svg(THIRD, null)])]))
    const ordinary = tool("file", { SavedImage: { text: REPORT, path: "test.svg", media: { sha256: FOURTH, bytes: 1 } } })
    const artifacts = sessionArtifacts([page("1", FIRST), entry, ordinary])
    expect(artifacts.map(({ id }) => id)).toEqual([`media:${FOURTH}`, `media:${THIRD}`, `svg:${REPORT}`, `page:${REPORT}`])
    const [first, second] = itemMedia(entry)
    expect(first.scope).toBe(nestedScope(nestedScope(ROW, 0), 0))
    expect(selectArtifact(artifacts, shownChoice(first.media, first.scope))).toMatchObject({ version: 0, pinned: true })
    expect(selectArtifact(artifacts, shownChoice(second.media, second.scope))).toMatchObject({ version: 1, pinned: true })
    expect(artifactFileName(first.media)).toBe(`${REPORT}.svg`)
  })

  test("pages titled alike are versions of one page, oldest first", () => {
    const artifacts = sessionArtifacts([page("1", FIRST), page("2", SECOND, NOTES), page("3", THIRD)])
    expect(artifacts.map((artifact) => [artifact.title, artifact.versions.map((version) => version.hash)])).toEqual([
      [REPORT, [FIRST, THIRD]],
      [NOTES, [SECOND]]
    ])
  })

  test("a page rendered again unchanged adds no version", () => {
    expect(sessionArtifacts([page("1", FIRST), page("2", FIRST)])[0].versions.map((version) => version.origins)).toEqual([["1", "2"]])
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
    expect(artifact).toMatchObject({ kind: "csv", versions: [{ hash: null, origins: ["1", "2"] }] })
  })

  test("a project HTML file is one page artifact apart from a rendered page of its name", () => {
    const write = tool("2", { WriteCode: { path: PAGE_PATH } } as unknown as ToolOutput)
    const artifacts = sessionArtifacts([page("1", FIRST, PAGE_NAME), write, tool("3", { WriteCode: { path: PAGE_PATH } } as unknown as ToolOutput)])
    expect(artifacts.map(({ id, kind, title, versions }) => [id, kind, title, versions.map((version) => version.hash)])).toEqual([
      [`file:::${PAGE_PATH}`, "html", PAGE_NAME, [null]],
      [`page:${PAGE_NAME}`, "html", PAGE_NAME, [FIRST]]
    ])
    expect(selectArtifact(artifacts, { artifact: artifacts[0].id })).toMatchObject({ artifact: { kind: "html" }, pinned: false })
    expect(artifactFileName(artifacts[0].versions[0].item)).toBe(PAGE_NAME)
  })
})

const STORED = { sha256: FIRST, bytes: 1 }
const html = (display?: "inline" | "artifact"): ToolOutput => ({ HtmlRender: { title: REPORT, display, media: STORED, bytes: 1 } })
const svg = (display?: "inline" | "artifact"): ToolOutput => ({ SvgRender: { title: REPORT, display, media: STORED, bytes: 1, view_box: [0, 0, 1, 1] } })
const saved = (generated?: { model: string; cost: null }): ToolOutput => ({ SavedImage: { path: "/project/a.png", text: "A", media: STORED, generated } })
const written = (path: string) => ({ WriteCode: { path, byte_count: 1, lines: [] } }) as ToolOutput
const read = (path: string) => ({ ReadCode: { path, start_line: 1, lines: [], total_lines: 1, instructions: null } }) as ToolOutput
const compiled = (paths: string[]): ToolOutput => ({ Typst: { action: "compile", path: "/project/report.typ", written: paths, pages: 1, errors: 0, warnings: 0, text: "" } })
const pages: ToolOutput = { Pdf: { action: "render", path: "/project/paper.pdf", pages: 1, shown: [1], previews: [{ type: "media", media_type: "image/png", ...STORED }], text: "" } }
const looked: ToolOutput = { Image: { source: { type: "media", media_type: "image/png", ...STORED }, text: "Screenshot" } }

const ROLES: [string, ToolOutput, MediaRole][] = [
  ["a published page", html(), "result"],
  ["a page published as an artifact", html("artifact"), "result"],
  ["an inline page", html("inline"), "made"],
  ["an SVG published as an artifact", svg("artifact"), "result"],
  ["an SVG", svg(), "made"],
  ["a generated image", saved({ model: "model", cost: null }), "result"],
  ["another saved image", saved(), "made"],
  ["a workbook created", sheetOutput(FIRST, BOOK_PATH, "create"), "result"],
  ["a workbook edited", sheetOutput(FIRST), "made"],
  ["a workbook opened", sheetOutput(FIRST, BOOK_PATH, "open"), "viewed"],
  ["a workbook read", sheetOutput(FIRST, BOOK_PATH, "read"), "viewed"],
  ["a drawing created", drawingOutput(FIRST, FLOW_PATH, "create"), "result"],
  ["a drawing edited", drawingOutput(FIRST), "made"],
  ["a drawing read", drawingOutput(FIRST, FLOW_PATH, "read"), "viewed"],
  ["a file written", written("/project/notes.md"), "made"],
  ["a file read", read("/project/AGENTS.md"), "viewed"],
  ["an image looked at", looked, "viewed"],
  ["a PDF page looked at", pages, "viewed"],
  ["a compiled PDF", compiled(["/project/report.pdf"]), "result"]
]

describe("the role of an artifact", () => {
  test.each(ROLES)("%s", (_, output, role) => {
    for (const shown of [output, batch([output]), snippet([output])])
      expect(sessionArtifacts([tool(ROW, shown)]).map((artifact) => artifact.role)).toEqual([role])
  })

  test.each(ROLES)("only a finished result opens the panel: %s", (_, output, role) => {
    const seeded = watchArtifacts(null, SESSION, true, turn(TURN, []), {}).watch
    const { choice, fresh } = watchArtifacts(seeded, SESSION, true, turn(TURN, [ROW]), entities(tool(ROW, output)))
    expect(choice !== undefined).toBe(role === "result")
    expect(fresh).toHaveLength(role === "viewed" ? 0 : 1)
  })

  test("a file the agent wrote stays made once it reads it, in either order", () => {
    const [first, second] = [tool("1", written(TABLE_PATH)), tool("2", read(TABLE_PATH))]
    for (const items of [[first, second], [second, first]]) expect(sessionArtifacts(items)).toMatchObject([{ role: "made" }])
  })

  test("media on a user's message is attached, and pages a compilation wrote as images are no artifacts", () => {
    const message = { type: "message", key: "prompt", role: "user", text: "", media: [{ kind: "image", title: "Attached image", source: { type: "media", ...STORED } }] } as ChatItem
    expect(sessionArtifacts([message, tool("1", compiled(["/project/page-1.png"]))]).map(({ role }) => role)).toEqual(["attached"])
  })

  test("an image a tool showed stays viewed when the replay repeats it as the user's, and one the user showed first stays attached", () => {
    const message = { type: "message", key: "user:1", role: "user", text: "", media: [{ kind: "image", title: "Attached image", source: { type: "media", ...STORED } }] } as ChatItem
    expect(sessionArtifacts([tool("1", looked), message])).toMatchObject([{ role: "viewed" }])
    expect(sessionArtifacts([message, tool("1", looked)])).toMatchObject([{ role: "attached" }])
  })

  test("a workbook created and then edited opens at its latest version", () => {
    const row = tool(ROW, snippet([sheetOutput(FIRST, BOOK_PATH, "create"), sheetOutput(SECOND)]))
    const seeded = watchArtifacts(null, SESSION, true, turn(TURN, []), {}).watch
    const { choice } = watchArtifacts(seeded, SESSION, true, turn(TURN, [ROW]), entities(row))
    expect(selectArtifact(sessionArtifacts([row]), choice!)).toMatchObject({ version: 1, pinned: false })
  })
})

test("the gallery's filter keeps the groups shown and the titles that hold its query, in order", () => {
  const artifacts = sessionArtifacts([tool("1", read("/project/notes.md")), page("2", FIRST), tool("3", written("/project/table.csv"))])
  const titles = (filter: ArtifactFilter) => filterArtifacts(artifacts, filter).map(({ title }) => title)
  expect(titles({ groups: ["made"], query: "" })).toEqual(["table.csv", REPORT])
  expect(titles({ groups: ["made", "viewed"], query: "" })).toEqual(["table.csv", REPORT, "notes.md"])
  expect(titles({ groups: ["made", "viewed"], query: " NOTES " })).toEqual(["notes.md"])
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

  test.each([{}, { media: FOURTH }, { artifact: "page:Missing" }, { artifact: `media:${SECOND}`, media: FIRST }])("an unknown choice selects nothing", (choice) => {
    expect(selectArtifact(artifacts, choice)).toBeNull()
  })

  describe("a version a call showed", () => {
    const back = [drawing("1", FIRST), drawing("2", SECOND), drawing("3", FIRST), drawing("4", FIRST, FLOW_PATH, "read")]
    const history = sessionArtifacts(back)

    test.each([
      ["the first of two alike", "1", 0],
      ["the one between", "2", 1],
      ["the second of two alike", "3", 2],
      ["one read again unchanged", "4", 2]
    ])("opens at its own place in the history: %s", (_, key, version) => {
      const entry = back.find((item) => item.key === key)!
      expect(selectArtifact(history, shownChoice(itemMedia(entry)[0].media, key))).toMatchObject({ version, pinned: true })
    })

    test("opens in its own artifact when another holds the same bytes", () => {
      const twins = [drawing("1", FIRST), drawing("2", FIRST, MAP_PATH)]
      const choice = shownChoice(itemMedia(twins[0])[0].media, "1")
      expect(selectArtifact(sessionArtifacts(twins), choice)).toMatchObject({ artifact: { id: `drawing:${FLOW_PATH}` }, version: 0 })
    })

    test("each version chosen in the panel opens again as itself", () => {
      const [artifact] = history
      expect(artifact.versions.map((_, version) => selectArtifact(history, versionChoice(artifact, version))?.version)).toEqual([0, 1, 2])
      expect(versionChoice(artifact, 2)).toEqual({ artifact: artifact.id, media: undefined, origin: undefined })
    })
  })

  describe.each([
    ["drawing", drawingOutput],
    ["sheet", sheetOutput]
  ])("a %s version that a call inside a batch or snippet showed", (_, version) => {
    test.each([
      ["a batch", batch],
      ["a snippet", snippet]
    ])("opens at its own place in the history of %s's calls that showed versions alike", (_, runs) => {
      const row = tool(ROW, runs([version(FIRST), version(SECOND), runs([version(FIRST)])]))
      const scopes = [nestedScope(ROW, 0), nestedScope(ROW, 1), nestedScope(nestedScope(ROW, 2), 0)]
      const history = sessionArtifacts([row])
      const [artifact] = history

      expect(itemMedia(row).map(({ scope }) => scope)).toEqual(scopes)
      expect(itemMedia(row).map(({ media }, shown) => selectArtifact(history, shownChoice(media, scopes[shown]))?.version)).toEqual([0, 1, 2])
      expect(artifact.versions.map((_, shown) => selectArtifact(history, versionChoice(artifact, shown))?.version)).toEqual([0, 1, 2])
    })
  })
})

describe("watchArtifacts", () => {
  const first = page("1", FIRST)
  const second = page("2", SECOND, NOTES)

  test("what a replay shows is never fresh", () => {
    const { watch, fresh } = watchArtifacts(null, SESSION, false, turn(TURN, ["1"]), entities(first))
    expect(fresh).toEqual([])
    expect(watchArtifacts(watch, SESSION, true, turn(TURN, ["1"]), entities(first)).fresh).toEqual([])
  })

  test("a replay that comes in with the session's readiness is never fresh", () => {
    const loading = watchArtifacts(null, SESSION, false, null, {}).watch
    expect(watchArtifacts(loading, SESSION, true, turn(TURN, ["1"]), entities(first)).fresh).toEqual([])
  })

  test("media a ready session's last turn shows anew is fresh once", () => {
    const seeded = watchArtifacts(null, SESSION, true, turn(TURN, ["1"]), entities(first)).watch
    const grown = watchArtifacts(seeded, SESSION, true, turn(TURN, ["1", "2"]), entities(first, second))
    expect(grown.fresh).toEqual([`page:${NOTES}`])
    expect(watchArtifacts(grown.watch, SESSION, true, turn(TURN, ["1", "2"]), entities(first, second)).fresh).toEqual([])
  })

  test("every artifact of a new turn is fresh", () => {
    const seeded: ArtifactWatch = { session: SESSION, ready: true, turn: TURN, seen: new Set() }
    expect(watchArtifacts(seeded, SESSION, true, turn(NEXT_TURN, ["1"]), entities(first)).fresh).toEqual([`page:${REPORT}`])
  })

  test("another session starts seen", () => {
    const seeded: ArtifactWatch = { session: OTHER_SESSION, ready: true, turn: TURN, seen: new Set() }
    expect(watchArtifacts(seeded, SESSION, true, turn(TURN, ["1"]), entities(first)).fresh).toEqual([])
  })
})

test.each<[Partial<AutoOpen>, boolean]>([
  [{}, true],
  [{ panel: "preview" }, false],
  [{ busy: true }, false],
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
