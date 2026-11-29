// caudra-agent's drawing module turns element skeletons into Excalidraw elements and edits them the way the editor
// would. This runs the same skeletons and edits through the pinned @excalidraw/excalidraw under happy-dom, sizing text
// with the checked-in metrics tables, and writes what the module must produce for each case.
// Usage, from caudra-serve/web after bun install: bun scripts/drawing/golden.ts
import { GlobalRegistrator } from "@happy-dom/global-registrator"
import { readFileSync, writeFileSync } from "node:fs"

import packageJson from "../../package.json"
import { formatJson } from "./json"
import { TextMeasurer } from "./text-metrics"

GlobalRegistrator.register({ url: "http://localhost/" })
const { convertToExcalidrawElements, setCustomTextMetricsProvider } = await import("@excalidraw/excalidraw")
const { Scene, getBoundTextElement, getBoundTextElementPosition, handleBindTextResize, redrawTextBoundingBox, updateBoundElements } =
  await import("@excalidraw/element")

const PACKAGE = "@excalidraw/excalidraw"
const DRAWING = new URL("../../../../caudra-agent/src/code/drawing/", import.meta.url)
const GOLDEN = new URL("testdata/golden.json", DRAWING)
const FIXTURE = "excalidraw-com.excalidraw"
// Fields that differ on every run: random numbers, timestamps, and the version, which counts internal mutations.
const VOLATILE = new Set(["seed", "versionNonce", "updated", "created", "version"])
const FONT = /^([\d.]+)px ([^,]+)/

type Skeleton = Record<string, unknown>
type Element = Record<string, any>
interface Case {
  name: string
  skeleton: Skeleton[]
}
interface Edit {
  name: string
  /** a case name, or the excalidraw.com fixture */
  base: string
  id: string
  props: Record<string, unknown>
}

const box = (id: string, x: number, y: number, extra: Skeleton = {}): Skeleton =>
  ({ type: "rectangle", id, x, y, width: 160, height: 80, ...extra })

const CASES: Case[] = [
  { name: "rectangle-defaults", skeleton: [box("r", 10, 20)] },
  { name: "rectangle-label", skeleton: [box("r", 0, 0, { width: 200, label: { text: "API Gateway" } })] },
  { name: "rectangle-label-wraps", skeleton: [box("r", 0, 0, { width: 120, height: 60, label: { text: "A label much longer than its box is wide" } })] },
  { name: "rectangle-sized-by-label", skeleton: [{ type: "rectangle", id: "r", x: 40, y: 40, label: { text: "Sized by its label" } }] },
  { name: "label-long-word", skeleton: [box("r", 0, 0, { width: 100, label: { text: "Supercalifragilisticexpialidocious words" } })] },
  { name: "ellipse-two-lines", skeleton: [{ type: "ellipse", id: "e", x: 0, y: 0, width: 160, height: 80, label: { text: "Two\nlines" } }] },
  { name: "diamond-label", skeleton: [{ type: "diamond", id: "d", x: 0, y: 0, width: 160, height: 120, label: { text: "Valid?", fontSize: 16 } }] },
  {
    name: "label-aligned",
    skeleton: [box("r", 0, 0, { width: 240, height: 120, strokeColor: "#1971c2", label: { text: "Top left, in Nunito", fontFamily: 6, textAlign: "left", verticalAlign: "top" } })],
  },
  { name: "text-standalone", skeleton: [{ type: "text", id: "t", x: 0, y: 0, text: "Free text", fontSize: 28 }] },
  {
    name: "text-families",
    skeleton: [1, 2, 3, 5, 6, 7, 8, 9, 10].map((fontFamily, line) =>
      ({ type: "text", id: `t${fontFamily}`, x: 0, y: line * 50, text: "Quick brown fox, jumps! AV To", fontSize: 20, fontFamily })),
  },
  {
    name: "text-aligned-multiline",
    skeleton: [
      { type: "text", id: "c", x: 0, y: 0, text: "centered\nmulti line\ntext", fontSize: 20, textAlign: "center" },
      { type: "text", id: "r", x: 0, y: 100, text: "right\naligned", fontSize: 16, textAlign: "right", verticalAlign: "bottom" },
    ],
  },
  { name: "text-tabs-blank-lines", skeleton: [{ type: "text", id: "t", x: 0, y: 0, text: "tab\there\n\nafter a blank line\r\nCRLF" }] },
  { name: "label-cjk", skeleton: [box("r", 0, 0, { width: 200, label: { text: "你好世界 hello" } })] },
  { name: "label-cjk-wraps", skeleton: [box("r", 0, 0, { width: 100, height: 60, label: { text: "中文标签需要换行显示，然后继续。" } })] },
  {
    name: "arrow-bound-label",
    skeleton: [
      box("a", 0, 0),
      { type: "ellipse", id: "b", x: 400, y: 0, width: 160, height: 80 },
      { type: "arrow", id: "ab", x: 160, y: 40, width: 240, height: 0, points: [[0, 0], [240, 0]], start: { id: "a" }, end: { id: "b" }, label: { text: "calls" } },
    ],
  },
  {
    name: "arrow-bound-diagonal",
    skeleton: [
      box("a", 0, 0, { width: 120, height: 60 }),
      { type: "diamond", id: "b", x: 300, y: 200, width: 120, height: 120 },
      { type: "arrow", id: "ab", x: 120, y: 30, width: 240, height: 200, points: [[0, 0], [240, 200]], start: { id: "a" }, end: { id: "b" } },
    ],
  },
  {
    name: "arrow-bound-start",
    skeleton: [
      box("a", 0, 0, { roundness: { type: 3 } }),
      { type: "arrow", id: "out", x: 160, y: 40, width: 200, height: 60, points: [[0, 0], [200, 60]], start: { id: "a" }, strokeColor: "#2f9e44" },
    ],
  },
  {
    name: "arrow-bound-end-ellipse",
    skeleton: [
      { type: "ellipse", id: "b", x: 300, y: 100, width: 120, height: 120, strokeWidth: 4 },
      { type: "arrow", id: "in", x: 0, y: 0, width: 300, height: 160, points: [[0, 0], [300, 160]], end: { id: "b" }, startArrowhead: "dot" },
    ],
  },
  {
    name: "arrow-creates-ends",
    skeleton: [
      { type: "arrow", id: "a", x: 100, y: 100, width: 200, height: 0, points: [[0, 0], [200, 0]], start: { type: "rectangle" }, end: { type: "text", text: "done" } },
    ],
  },
  { name: "arrow-label-unbound", skeleton: [{ type: "arrow", id: "a", x: 0, y: 0, width: 300, height: 100, points: [[0, 0], [300, 100]], label: { text: "a free arrow's label" } }] },
  {
    name: "arrow-round-label",
    skeleton: [{ type: "arrow", id: "a", x: 0, y: 0, points: [[0, 0], [150, -80], [300, 0]], roundness: { type: 2 }, label: { text: "over the top" } }],
  },
  {
    name: "arrow-free-heads",
    skeleton: [{ type: "arrow", id: "f", x: 0, y: 0, width: 200, height: 50, points: [[0, 0], [100, 50], [200, 0]], startArrowhead: "dot", endArrowhead: "triangle", strokeStyle: "dashed" }],
  },
  { name: "line-polyline", skeleton: [{ type: "line", id: "l", x: 0, y: 0, points: [[0, 0], [50, 80], [120, 20], [200, 100]], strokeColor: "#e03131", strokeWidth: 4 }] },
  {
    name: "styles-and-groups",
    skeleton: [
      box("g1", 0, 0, { width: 100, height: 60, backgroundColor: "#a5d8ff", fillStyle: "hachure", roughness: 2, roundness: { type: 3 }, groupIds: ["grp"] }),
      { type: "ellipse", id: "g2", x: 120, y: 0, width: 60, height: 60, opacity: 50, strokeStyle: "dotted", groupIds: ["grp"], link: "https://example.com" },
    ],
  },
  {
    name: "frame-children",
    skeleton: [box("c1", 20, 40, { width: 100, height: 60 }), box("c2", 160, 40, { width: 100, height: 60 }), { type: "frame", id: "fr", name: "Layer", children: ["c1", "c2"] }],
  },
  {
    name: "frame-arrow",
    skeleton: [
      box("a", 0, 0, { label: { text: "Client" } }),
      box("b", 400, 0, { label: { text: "Server" } }),
      { type: "arrow", id: "ab", x: 160, y: 40, width: 240, height: 0, points: [[0, 0], [240, 0]], start: { id: "a" }, end: { id: "b" } },
      { type: "frame", id: "fr", name: "Flow", children: ["a", "b"] },
    ],
  },
]

const EDITS: Edit[] = [
  { name: "move-bound-shape", base: "arrow-bound-label", id: "b", props: { x: 400, y: 150 } },
  { name: "move-fixture-box", base: FIXTURE, id: "SFb75uqRYnsMM0ZFG27V9", props: { x: 300, y: 450 } },
  { name: "resize-labeled-container", base: "rectangle-label-wraps", id: "r", props: { width: 260 } },
  { name: "edit-label", base: "rectangle-label", id: "r", props: { label: "API Gateway, with a much longer name" } },
  { name: "edit-arrow-label", base: "arrow-bound-label", id: "ab", props: { label: "sends requests" } },
]

const installed = JSON.parse(readFileSync(new URL(`node_modules/${PACKAGE}/package.json`, new URL("../../", import.meta.url)), "utf8")).version as string
if (installed !== packageJson.dependencies[PACKAGE]) throw new Error(`node_modules has ${PACKAGE}@${installed}, but package.json pins ${packageJson.dependencies[PACKAGE]}: run bun install`)

const measurer = new TextMeasurer(JSON.parse(readFileSync(new URL("text-metrics.json", DRAWING), "utf8")))
setCustomTextMetricsProvider({
  getLineWidth(text: string, font: string) {
    const match = FONT.exec(font)
    if (!match) throw new Error(`Unexpected font string ${font}`)
    return measurer.lineWidth(text, match[2].trim(), Number(match[1]))
  },
})

const convert = (skeleton: Skeleton[]): Element[] => convertToExcalidrawElements(structuredClone(skeleton) as never, { regenerateIds: false }) as Element[]

/**
 * Applies an edit the way the editor does: a move drags the label along, a resize rewraps it, a label edit remeasures
 * it, and bound arrows follow. Arrow labels then get the position the editor renders them at, which the file keeps.
 */
function edit(elements: Element[], { id, props }: Edit) {
  const scene = new Scene(new Map(elements.map(element => [element.id, element])) as never)
  const mutate = (element: Element, updates: Element) => scene.mutateElement(element as never, updates as never)
  const target = elements.find(element => element.id === id)!
  const label = getBoundTextElement(target as never, scene.getNonDeletedElementsMap()) as Element | null
  const { label: text, ...geometry } = props
  if ("x" in geometry || "y" in geometry) {
    const dx = (geometry.x as number ?? target.x) - target.x
    const dy = (geometry.y as number ?? target.y) - target.y
    if (label && target.type !== "arrow") mutate(label, { x: label.x + dx, y: label.y + dy })
  }
  mutate(target, geometry)
  if ("width" in geometry || "height" in geometry) handleBindTextResize(target as never, scene, "se")
  if (typeof text === "string" && label) {
    mutate(label, { text, originalText: text })
    redrawTextBoundingBox(label as never, target as never, scene)
  }
  updateBoundElements(target as never, scene)
  const elementsMap = scene.getNonDeletedElementsMap()
  for (const arrow of elements.filter(element => element.type === "arrow")) {
    const arrowLabel = getBoundTextElement(arrow as never, elementsMap)
    if (arrowLabel) scene.mutateElement(arrowLabel, getBoundTextElementPosition(arrow as never, arrowLabel, elementsMap)!)
  }
}

/** Names each generated id after what it belongs to, as the Rust test does, so runs compare. */
function normalized(elements: Element[], given: Set<string>): Element[] {
  const names = new Map<string, string>()
  for (const element of elements) {
    if (element.type !== "arrow") continue
    for (const [end, binding] of [["start", element.startBinding], ["end", element.endBinding]] as const) {
      if (binding && !given.has(binding.elementId)) names.set(binding.elementId, `${element.id}:${end}`)
    }
  }
  for (const element of elements) if (element.containerId) names.set(element.id, `${names.get(element.containerId) ?? element.containerId}:label`)
  const name = (id: string) => names.get(id) ?? id
  return elements.map(element => Object.fromEntries(Object.entries(element).filter(([key]) => !VOLATILE.has(key)).map(([key, value]) => {
    switch (key) {
      case "id":
      case "containerId":
      case "frameId":
        return [key, value && name(value)]
      case "boundElements":
        return [key, value && value.map((bound: Element) => ({ ...bound, id: name(bound.id) }))]
      case "startBinding":
      case "endBinding":
        return [key, value && { ...value, elementId: name(value.elementId) }]
      default:
        return [key, value]
    }
  })))
}

const skeletonIds = (skeleton: Skeleton[]) => new Set(skeleton.map(element => element.id as string))
const cases = CASES.map(({ name, skeleton }) => ({ name, skeleton, elements: normalized(convert(skeleton), skeletonIds(skeleton)) }))
const fixture = JSON.parse(readFileSync(new URL(`testdata/${FIXTURE}`, DRAWING), "utf8"))
const edits = EDITS.map(change => {
  const base = change.base === FIXTURE ? null : CASES.find(({ name }) => name === change.base)!
  const elements = base ? convert(base.skeleton) : structuredClone(fixture.elements) as Element[]
  edit(elements, change)
  return { ...change, elements: normalized(elements, base ? skeletonIds(base.skeleton) : new Set(elements.map(element => element.id))) }
})

writeFileSync(GOLDEN, formatJson({ package: `${PACKAGE}@${installed}`, cases, edits }))
console.log(`${cases.length} cases, ${edits.length} edits`)
process.exit(0)
