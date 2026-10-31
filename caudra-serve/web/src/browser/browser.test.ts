import { describe, expect, test } from "bun:test"
import { z } from "zod"
import { browserClient, decodeFrame, parseMessage } from "./client"
import {
  FRAME_FORMAT_VERSION, STREAM_PROTOCOL_VERSION, clientMessageSchema, devtoolsTicketReplySchema,
  devtoolsTicketRequestSchema, frameHeaderSchema, installProgressSchema, installRequestSchema, portSchema,
  serverMessageSchema, statusSchema, ticketRequestSchema,
} from "./schema"

const PROJECT = "p 1"
const TAB = "8A1F"
const HOST = "caudra.test:4111"
const JPEG = [0xff, 0xd8, 0xff, 0xd9]

const fixtureSchema = z.strictObject({
  protocol: z.literal(STREAM_PROTOCOL_VERSION),
  frameFormat: z.literal(FRAME_FORMAT_VERSION),
  server: z.array(serverMessageSchema),
  client: z.array(clientMessageSchema),
  frameHeader: frameHeaderSchema,
  frame: z.array(z.number().int().min(0).max(255)),
  ticketRequest: ticketRequestSchema,
  devtoolsTicketRequest: devtoolsTicketRequestSchema,
  devtoolsTicketReply: devtoolsTicketReplySchema,
  status: statusSchema,
  installRequest: installRequestSchema,
  install: z.array(installProgressSchema),
  ports: z.array(portSchema),
})

const golden = fixtureSchema.parse(await Bun.file(new URL("./fixtures/golden.json", import.meta.url)).json())

describe("browser wire contracts", () => {
  test("accepts the Rust golden fixture without dropping fields", async () => {
    const raw: unknown = await Bun.file(new URL("./fixtures/golden.json", import.meta.url)).json()
    expect(raw).toEqual(golden)
  })

  test("decodes the Rust frame into its header and JPEG", () => {
    expect(decodeFrame(new Uint8Array(golden.frame))).toEqual({ header: golden.frameHeader, jpeg: new Uint8Array(JPEG) })
  })

  test("rejects frames and messages that need a client update", () => {
    expect(decodeFrame(new Uint8Array([0, 0, 0, 99, 123]))).toBeNull()
    expect(parseMessage(JSON.stringify({ type: "hello", protocol: 1, frameFormat: 1, kind: "dom", devtools: false }))).toBeNull()
    expect(parseMessage("not json")).toBeNull()
    expect(installRequestSchema.safeParse({ flavor: "full", consent: false }).success).toBe(false)
  })
})

describe("browser client", () => {
  test("names the project and the DevTools socket", async () => {
    const sent: { path: string; body: unknown }[] = []
    const client = browserClient(PROJECT, async (path, init) => {
      sent.push({ path, body: init?.body ? JSON.parse(String(init.body)) : null })
      return Response.json(path.endsWith("status") ? golden.status : golden.devtoolsTicketReply)
    }, { protocol: "https:", host: HOST })

    expect(await client.status()).toEqual(golden.status)
    const frontend = await client.devtools(TAB)

    expect(sent).toEqual([
      { path: "/api/browser/p%201/status", body: null },
      { path: "/api/browser/p%201/devtools-ticket", body: { tab: TAB } },
    ])
    expect(frontend).toBe(`${golden.devtoolsTicketReply.frontend}?wss=${HOST}${golden.devtoolsTicketReply.socket}`)
  })

  test("a download carries the user's consent", async () => {
    let body: unknown
    const client = browserClient(PROJECT, async (_path, init) => {
      body = JSON.parse(String(init?.body))
      return Response.json({ state: "resolving" }, { status: 202 })
    }, { protocol: "http:", host: HOST })

    expect(await client.install("headlessShell")).toEqual({ state: "resolving" })
    expect(body).toEqual({ flavor: "headlessShell", consent: true })
  })
})
