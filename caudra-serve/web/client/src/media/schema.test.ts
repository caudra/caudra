import { expect, test } from "bun:test"
import fixture from "#web/chat/fixtures/structured/HtmlRender.json"
import downloadTickets from "./download-ticket.json"
import frameTicket from "./frame-ticket.json"
import pageReply from "./page-reply.json"
import playTickets from "./play-ticket.json"
import svgFrameTickets from "./svg-frame-ticket.json"
import { testNodeId } from "@/test/ids"
import { documentSchema, downloadTicketSchema, frameTicketSchema, frameTicketUrl, htmlRenderSchema, mediaUrl, pageReplySchema, playTicketSchema, promptMediaSchema, svgFrameTicketSchema, svgRenderSchema } from "./schema"

const LINKED = testNodeId("linked")
/** Ids no node has: too short, too long, a character outside base64url, and
 * a path segment. */
const MALFORMED_NODES = ["a".repeat(42), "a".repeat(44), `${"a".repeat(42)}=`, "self/..", ""]

function onNode(url: string, node: string): string {
  return url.replace("/f/self/", `/f/${node}/`)
}

test("render outputs validate display, byte counts and finite SVG geometry", () => {
  const page = { ...fixture.output.HtmlRender, display: "inline" as const }
  const svg = { ...page, view_box: [-10, -5, 600, 300] as [number, number, number, number] }
  expect(htmlRenderSchema.parse(page)).toEqual(page)
  expect(svgRenderSchema.parse(svg)).toEqual(svg)
  expect(svgRenderSchema.safeParse(page).success).toBe(false)
  expect(htmlRenderSchema.safeParse(svg).success).toBe(false)
  for (const bad of [{ display: "popup" }, { bytes: svg.bytes + 1 }, { view_box: [0, 0, 1, 0] }, { view_box: [0, Infinity, 4, 4] }])
    expect(svgRenderSchema.safeParse({ ...svg, ...bad }).success).toBe(false)
})

test("parses the Rust HTML render fixture", () => {
  const page = htmlRenderSchema.parse(fixture.output.HtmlRender)
  expect(page).toEqual(fixture.output.HtmlRender)
  expect(mediaUrl(page.media.sha256)).toBe(`/api/n/self/media/${page.media.sha256}`)
  expect(htmlRenderSchema.safeParse({ ...page, bytes: page.bytes + 1 }).success).toBe(false)
})

test.each(["../secret", "a".repeat(63), "A".repeat(64), `${"a".repeat(64)}?token=secret`])("rejects an unsafe media hash %s", (hash) => {
  expect(() => mediaUrl(hash)).toThrow()
})

test("documents and prompt images share stored media references", () => {
  const media = fixture.output.HtmlRender.media
  expect(promptMediaSchema.parse({ media }).media).toEqual(media)
  expect(documentSchema.parse({ url: "https://example.test/report.pdf", page_count: 2, stored: media }).stored).toEqual(media)
  expect(documentSchema.parse({ url: "https://example.test/report.pdf", page_count: 2 }).stored).toBeUndefined()
})

test("parses the Rust single-use frame ticket fixture", () => {
  expect(frameTicketSchema.parse(frameTicket)).toEqual(frameTicket)
  const hash = fixture.output.HtmlRender.media.sha256
  expect(frameTicketUrl(hash)).toBe(`/api/n/self/media/${hash}/frame-ticket`)
  expect(frameTicketSchema.safeParse({ url: `https://example.test${frameTicket.url}` }).success).toBe(false)
  expect(frameTicketSchema.safeParse({ url: `${frameTicket.url}&other=1` }).success).toBe(false)
})

test.each(playTickets)("parses the Rust playback ticket fixture $url", (ticket) => {
  expect(playTicketSchema.parse(ticket)).toEqual(ticket)
  expect(playTicketSchema.safeParse({ url: ticket.url }).success).toBe(false)
  expect(playTicketSchema.safeParse({ ...ticket, expiresAt: "soon" }).success).toBe(false)
  expect(playTicketSchema.safeParse({ ...ticket, url: `https://example.test${ticket.url}` }).success).toBe(false)
  expect(playTicketSchema.safeParse({ ...ticket, url: ticket.url.replace("/play?", "/frame?") }).success).toBe(false)
})

test.each(svgFrameTickets)("parses the Rust SVG frame ticket fixture $url", (ticket) => {
  expect(svgFrameTicketSchema.parse(ticket)).toEqual(ticket)
  expect(frameTicketSchema.safeParse(ticket).success).toBe(false)
  expect(svgFrameTicketSchema.safeParse({ url: `${ticket.url}&other=1` }).success).toBe(false)
  expect(svgFrameTicketSchema.safeParse({ url: ticket.url.replace("/svg-frame?", "/play?") }).success).toBe(false)
})

test.each(downloadTickets)("parses the Rust download ticket fixture $url", (ticket) => {
  expect(downloadTicketSchema.parse(ticket)).toEqual(ticket)
  expect(playTicketSchema.safeParse(ticket).success).toBe(false)
  expect(downloadTicketSchema.safeParse({ ...ticket, url: `${ticket.url}&other=1` }).success).toBe(false)
  expect(downloadTicketSchema.safeParse({ ...ticket, url: ticket.url.replace("/download?", "/play?") }).success).toBe(false)
})

test.each([
  ["frame", frameTicketSchema, [frameTicket]],
  ["playback", playTicketSchema, playTickets],
  ["SVG frame", svgFrameTicketSchema, svgFrameTickets],
  ["download", downloadTicketSchema, downloadTickets],
] as const)("a %s ticket of a linked node parses, and one of a malformed node id does not", (_, schema, tickets) => {
  for (const ticket of tickets) {
    expect(schema.safeParse({ ...ticket, url: onNode(ticket.url, LINKED) }).success).toBe(true)
    for (const node of MALFORMED_NODES) {
      expect(schema.safeParse({ ...ticket, url: onNode(ticket.url, node) }).success).toBe(false)
    }
  }
})

test.each([
  ["frame", frameTicketSchema, [frameTicket]],
  ["playback", playTicketSchema, playTickets],
  ["SVG frame", svgFrameTicketSchema, svgFrameTickets],
  ["download", downloadTicketSchema, downloadTickets],
] as const)("a %s ticket under a node's interfaces rather than its frame content does not parse", (_, schema, tickets) => {
  for (const ticket of tickets) {
    expect(schema.safeParse({ ...ticket, url: ticket.url.replace("/f/", "/api/n/") }).success).toBe(false)
  }
})

const CAPABILITY = "c".repeat(43)
const PAGE_REPLY = {
  url: `/f/self/worktrees/tree/page/${CAPABILITY}/_/site/my%20page.html`,
  capability: CAPABILITY,
  remote: { allowed: false, remembered: false }
}

test("parses a worktree page the node minted", () => {
  expect(pageReplySchema.parse(pageReply)).toEqual(pageReply)
  expect(pageReplySchema.parse(PAGE_REPLY)).toEqual(PAGE_REPLY)
  expect(pageReplySchema.safeParse({ ...PAGE_REPLY, url: onNode(PAGE_REPLY.url, LINKED).replace("/_/", "/second-instance/") }).success).toBe(true)
})

test.each(["caudra.config", "caudra.scratch.tree", "caudra.plans.tree"])("parses a page in the Caudra directory %s", (id) => {
  const reply = { ...PAGE_REPLY, url: PAGE_REPLY.url.replace("/worktrees/tree/", `/worktrees/${id}/`) }
  expect(pageReplySchema.parse(reply)).toEqual(reply)
})

test.each([
  ["an absolute address", { url: `https://example.test${PAGE_REPLY.url}` }],
  ["an address under the node's interfaces", { url: PAGE_REPLY.url.replace("/f/", "/api/n/") }],
  ["an address with a query", { url: `${PAGE_REPLY.url}?ticket=1` }],
  ["another capability's address", { url: PAGE_REPLY.url.replace(CAPABILITY, "d".repeat(43)) }],
  ["a short capability", { capability: "c".repeat(8), url: PAGE_REPLY.url.replace(CAPABILITY, "c".repeat(8)) }],
  ["a stored page's frame", { url: frameTicket.url }],
  ["no remote state", { remote: undefined }]
])("refuses a page reply with %s", (_, change) => {
  expect(pageReplySchema.safeParse({ ...PAGE_REPLY, ...change }).success).toBe(false)
})

test("media URLs are addressed through the node that holds the media", () => {
  const hash = fixture.output.HtmlRender.media.sha256
  expect(mediaUrl(hash, LINKED)).toBe(`/api/n/${LINKED}/media/${hash}`)
  expect(frameTicketUrl(hash, LINKED)).toBe(`/api/n/${LINKED}/media/${hash}/frame-ticket`)
})
