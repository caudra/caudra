import { expect, test } from "bun:test"
import fixture from "../chat/fixtures/structured/HtmlRender.json"
import frameTicket from "./frame-ticket.json"
import playTickets from "./play-ticket.json"
import svgFrameTickets from "./svg-frame-ticket.json"
import { documentSchema, frameTicketSchema, frameTicketUrl, htmlRenderSchema, mediaUrl, playTicketSchema, promptMediaSchema, svgFrameTicketSchema } from "./schema"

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
