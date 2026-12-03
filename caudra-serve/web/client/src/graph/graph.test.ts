import { expect, test } from "bun:test"

import { promptBlocks, sentHeading } from "@/composer/draft"
import { graphAttachment, selectionUri } from "./chat"
import { claimValue, quoteOf, validInterval, webAddress } from "./evidence"
import { focusCanvas, moreId, propName, wayName } from "./focus"
import { EMPTY_GRAPH_STATE, graphPath, isGraphFile, linkOf, parseGraphLink, viewOf } from "./link"
import { byLength, routeIds } from "./paths"
import { attachmentSchema, focusSchema, outlineSchema, routesSchema, type Focus } from "./schema"

const golden: Record<string, unknown> = await Bun.file(new URL("./fixtures/golden.json", import.meta.url)).json()
const OUTLINE = outlineSchema.parse(golden.outline)
const FOCUS = focusSchema.parse(golden.focus)
const ATTACHMENT = attachmentSchema.parse(golden.attachment)
const TAB = "file:tree:people.cgraph"
const ADA = "o_ada"
const ACME = "o_acme"
const LINK = "l_ada_acme"
const WORKS_AT = "lt:local/works_at"
const ROLE = "p:local/role"

test.each<[unknown, string | null]>([
  ["https://example.com/a?b=1", "https://example.com/a?b=1"],
  ["http://example.com/", "http://example.com/"],
  ["javascript:alert(1)", null],
  ["data:text/html,<b>hi</b>", null],
  ["file:///etc/passwd", null],
  ["not a url", null],
  [42, null],
])("only an http or https address becomes a link: %p", (value, expected) => {
  expect(webAddress(value)).toBe(expected)
})

test("a claim reads its quote, value and half-open interval from the record", () => {
  const claim = { selector: { exact: "Ada is an engineer", prefix: "Today ", suffix: "." }, value: { level: 3 }, valid_from: "2025-01-01" }
  expect(quoteOf(claim)).toEqual({ prefix: "Today ", exact: "Ada is an engineer", suffix: ".", anchor: null })
  expect(claimValue(claim)).toBe('{"level":3}')
  expect(validInterval(claim)).toBe("[2025-01-01, open)")
  expect(validInterval({})).toBeNull()
  expect(quoteOf({ quote: "said so" })?.exact).toBe("said so")
})

test("a link's state keeps only what differs from an empty tab, and parses back", () => {
  const state = { ...EMPTY_GRAPH_STATE, pane: "focus" as const, selected: [ADA], focus: ADA, known: "2025-02-01T00:00:01Z" }
  const link = linkOf(TAB, state)
  expect(link).toEqual({ tab: TAB, pane: "focus", selected: [ADA], focus: ADA, known: "2025-02-01T00:00:01Z" })
  expect(parseGraphLink(JSON.parse(JSON.stringify(link)))).toEqual({ ...state, tab: TAB })
  expect(linkOf(TAB, EMPTY_GRAPH_STATE)).toEqual({ tab: TAB })
})

test("a link with parts this build cannot read keeps the rest", () => {
  expect(parseGraphLink({ tab: TAB, pane: "map", hops: 99, selected: "o_ada", focus: ADA })).toEqual({ ...EMPTY_GRAPH_STATE, tab: TAB, focus: ADA })
  expect(parseGraphLink({ pane: "focus" })).toBeUndefined()
})

test("every read takes the view the state names, and nothing for an unset part", () => {
  expect(viewOf({})).toEqual({})
  expect(viewOf({ valid: "2025-03-01", known: "2025-02-01", proposed: true })).toEqual({ valid_at: "2025-03-01", known_at: "2025-02-01", include_proposed: true })
})

test.each<[string, string, string]>([
  ["/repo", "/repo/data/people.cgraph", "data/people.cgraph"],
  ["/repo/", "/repo/people.cgraph", "people.cgraph"],
  ["/repo", "people.cgraph", "people.cgraph"],
  ["/repo", "/repository/people.cgraph", "/repository/people.cgraph"],
])("under %s, %s reads as %s", (root, path, expected) => {
  expect(graphPath(root, path)).toBe(expected)
})

test.each<[string, boolean]>([["people.cgraph", true], ["dir/a.cgraph", true], ["people.cgraph.bak", false], ["people.CGRAPH", false]])("%s is a graph file: %p", (path, expected) => {
  expect(isGraphFile(path)).toBe(expected)
})

test("the focus canvas draws each link once, in its own direction, with a stand-in for the rest", () => {
  const reversed: Focus = {
    roots: FOCUS.roots.concat({ id: ACME, label: "Acme", types: [], status: null }),
    groups: {
      ...FOCUS.groups,
      items: [
        { ...FOCUS.groups.items[0]!, total: 3 },
        { anchor: ACME, depth: 1, link_type: WORKS_AT, way: "in", total: 1, links: [{ link: LINK, node: { id: ADA, label: "Ada", types: [], status: null } }] },
      ],
    },
  }
  const canvas = focusCanvas(reversed, OUTLINE, ADA)
  expect(canvas.edges.filter(edge => edge.id === LINK)).toEqual([{ id: LINK, source: ADA, target: ACME, label: "works at", dashed: false }])
  const more = moreId(reversed.groups.items[0]!)
  expect(canvas.nodes.find(node => node.id === more)).toEqual({ id: more, label: "+2", tone: "more" })
  expect(canvas.nodes.find(node => node.id === ADA)?.tone).toBe("root")
  expect(canvas.nodes.find(node => node.id === ACME)?.tone).toBe("default")
})

test("a group crossed against its links reads the inverse label, or the label marked reversed", () => {
  const inverse = { ...OUTLINE, link_types: OUTLINE.link_types.map(type => ({ ...type, inverse_label: "employs" })) }
  expect(wayName(OUTLINE, WORKS_AT, "out")).toBe("works at")
  expect(wayName(OUTLINE, WORKS_AT, "in")).toBe("← works at")
  expect(wayName(inverse, WORKS_AT, "in")).toBe("employs")
})

test("a prop reads by the label the schema gives it, and by its id when the schema has none", () => {
  expect(propName(OUTLINE, ROLE)).toBe("role")
  expect(propName(OUTLINE, "p:local/site")).toBe("p:local/site")
  expect(propName(null, ROLE)).toBe(ROLE)
})

test("paths group by length and name every object and link they cross", () => {
  const routes = routesSchema.parse(golden.routes)
  const lengths = byLength(routes)
  expect(lengths.map(length => [length.hops, length.total, length.routes.length])).toEqual([[1, 1, 1]])
  expect(routeIds(lengths[0]!.routes[0]!)).toEqual([ADA, ACME, LINK])
})

test("a selection goes to chat as a text resource that carries the typed resource", () => {
  const chip = graphAttachment(ATTACHMENT)
  expect(chip.name).toBe("people.cgraph · 2 records")
  const [block] = promptBlocks({ text: "", attachments: [chip] })
  expect(block).toEqual({
    type: "resource",
    resource: { uri: selectionUri(ATTACHMENT), mimeType: "text/plain", text: ATTACHMENT.text },
    _meta: { caudra: { graph: ATTACHMENT.resource } },
  })
  expect(sentHeading(chip)).toBe(`--- cgraph:people.cgraph?sha256=${ATTACHMENT.resource.sha256} ---`)
})

test("a path with markup in it stays inside the selection's URI", () => {
  const odd = { ...ATTACHMENT, resource: { ...ATTACHMENT.resource, path: "a ---\n<b>/x.cgraph" } }
  expect(selectionUri(odd)).toBe(`cgraph:a%20---%0A%3Cb%3E%2Fx.cgraph?sha256=${ATTACHMENT.resource.sha256}`)
})
