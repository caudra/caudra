import { describe, expect, test } from "bun:test"
import { z } from "zod"
import { browserClient, decodeFrame, parseMessage } from "./client"
import {
  FRAME_FORMAT_VERSION, MAX_DOM_REGIONS, STREAM_PROTOCOL_VERSION, assignProfileSchema, capturesSchema, clientMessageSchema,
  captureTicketSchema, cookieImportSchema, cookieReportSchema, createProfileSchema, cursorSchema, devtoolsTicketReplySchema,
  profilesSchema,
  devtoolsTicketRequestSchema, domFallbackReasonSchema, domFrameTicketReplySchema, domFrameTicketRequestSchema,
  domInputErrorSchema, domTargetSchema, frameHeaderSchema, installProgressSchema, installRequestSchema, portSchema,
  regionHeaderSchema, runningBrowserSchema, runStepStatusSchema, serverMessageSchema, setExtensionsSchema, setFilterListsSchema, statusSchema,
} from "@/browser/schema"
import { DOWNLOADING_BROWSER, installTitle, installTransfer, RESOLVING_BROWSER, UNPACKING_BROWSER } from "./model"

const PROJECT = "p 1"
const VERSION = "131.0.6778.85"
const MIB = 1024 * 1024
const TAB = "tab_github-pulls"
const HOST = "caudra.test:4111"
const JPEG = [0xff, 0xd8, 0xff, 0xd9]
const HEADER_LENGTH_BYTES = 4
const CAPTURE = "cap_000000000004"
const TICKET = "a".repeat(43)
const CAPTURE_LINK = `/f/self/browser/p%201/captures/${CAPTURE}?ticket=${TICKET}`

const fixtureSchema = z.strictObject({
  protocol: z.literal(STREAM_PROTOCOL_VERSION),
  frameFormat: z.literal(FRAME_FORMAT_VERSION),
  server: z.array(serverMessageSchema),
  client: z.array(clientMessageSchema),
  cursors: z.array(cursorSchema),
  blankSteers: z.array(z.unknown()),
  frameHeader: frameHeaderSchema,
  frame: z.array(z.number().int().min(0).max(255)),
  regionHeader: regionHeaderSchema,
  region: z.array(z.number().int().min(0).max(255)),
  domInputErrors: z.array(domInputErrorSchema),
  domFallbackReasons: z.array(domFallbackReasonSchema),
  runStepStatuses: z.array(runStepStatusSchema),
  domFrameTicketRequest: domFrameTicketRequestSchema,
  domFrameTicketReply: domFrameTicketReplySchema,
  devtoolsTicketRequest: devtoolsTicketRequestSchema,
  devtoolsTicketReply: devtoolsTicketReplySchema,
  status: statusSchema,
  profiles: profilesSchema,
  running: z.array(runningBrowserSchema),
  createProfile: createProfileSchema,
  setFilterLists: setFilterListsSchema,
  setExtensions: setExtensionsSchema,
  cookieImport: cookieImportSchema,
  cookieReports: z.array(cookieReportSchema),
  assignProfile: z.array(assignProfileSchema),
  installRequest: installRequestSchema,
  install: z.array(installProgressSchema),
  ports: z.array(portSchema),
  captures: capturesSchema,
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

  test("decodes the Rust region frame into its header and JPEG", () => {
    const bytes = new Uint8Array(golden.region)
    const end = HEADER_LENGTH_BYTES + new DataView(bytes.buffer).getUint32(0)
    const header: unknown = JSON.parse(new TextDecoder().decode(bytes.subarray(HEADER_LENGTH_BYTES, end)))
    expect(regionHeaderSchema.parse(header)).toEqual(golden.regionHeader)
    expect(bytes.subarray(end)).toEqual(new Uint8Array(JPEG))
  })

  test("rejects DOM input the server would refuse", () => {
    const target = { doc: "d1", generation: 2, node: 7 }
    const nodes = Array.from({ length: MAX_DOM_REGIONS + 1 }, (_, index) => index)
    expect(domTargetSchema.safeParse(target).success).toBe(true)
    expect(domTargetSchema.safeParse({ ...target, url: "javascript:alert(1)" }).success).toBe(false)
    expect(clientMessageSchema.safeParse({ type: "domInput", seq: 1, input: { kind: "navigate", target } }).success).toBe(false)
    expect(clientMessageSchema.safeParse({ type: "domRegions", nodes }).success).toBe(false)
  })

  test("takes the cursor keywords the server sends and no CSS beyond them", () => {
    expect(golden.cursors).toEqual(cursorSchema.options)
    const cursor = (value: string) => serverMessageSchema.safeParse({ type: "cursor", tab: TAB, cursor: value }).success
    expect(cursor("pointer")).toBe(true)
    expect(cursor("url(https://example.com/x.png), pointer")).toBe(false)
  })

  test("rejects the steer texts the server refuses", () => {
    expect(golden.blankSteers.length).toBeGreaterThan(0)
    expect(golden.blankSteers.filter((message) => clientMessageSchema.safeParse(message).success)).toEqual([])
  })

  test("rejects frames and messages that need a client update", () => {
    expect(decodeFrame(new Uint8Array([0, 0, 0, 99, 123]))).toBeNull()
    expect(parseMessage(JSON.stringify({ type: "hello", protocol: 1, frameFormat: 1, kind: "vnc", devtools: false }))).toBeNull()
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
      { path: "/api/n/self/browser/p%201/status", body: null },
      { path: "/api/n/self/browser/p%201/devtools-ticket", body: { tab: TAB } },
    ])
    expect(frontend).toBe(`${golden.devtoolsTicketReply.frontend}?wss=${HOST}${golden.devtoolsTicketReply.socket}`)
  })

  test("lists and makes profiles on the node and gives one to the project", async () => {
    const sent: { path: string; method: string; body: unknown }[] = []
    const [profile] = golden.profiles
    const client = browserClient(PROJECT, async (path, init) => {
      const method = init?.method ?? "GET"
      sent.push({ path, method, body: init?.body ? JSON.parse(String(init.body)) : null })
      if (path.endsWith("/filters") || path.endsWith("/extensions")) return Response.json(profile)
      if (method === "PUT") return Response.json(golden.status)
      return Response.json(method === "POST" ? profile : golden.profiles)
    }, { protocol: "https:", host: HOST })

    expect(await client.profiles()).toEqual(golden.profiles)
    expect(await client.createProfile(golden.createProfile.name)).toEqual(profile!)
    expect(await client.setFilterLists(golden.createProfile.name, golden.setFilterLists.filterLists)).toEqual(profile!)
    expect(await client.setExtensions(golden.createProfile.name, golden.setExtensions.extensions)).toEqual(profile!)
    expect(await client.useProfile(golden.createProfile.name)).toEqual(golden.status)
    await client.useProfile(null)

    expect(sent).toEqual([
      { path: "/api/n/self/browser/profiles", method: "GET", body: null },
      { path: "/api/n/self/browser/profiles", method: "POST", body: golden.createProfile },
      { path: "/api/n/self/browser/profiles/work/filters", method: "PUT", body: golden.setFilterLists },
      { path: "/api/n/self/browser/profiles/work/extensions", method: "PUT", body: golden.setExtensions },
      { path: "/api/n/self/browser/p%201/profile", method: "PUT", body: golden.assignProfile[0] },
      { path: "/api/n/self/browser/p%201/profile", method: "PUT", body: golden.assignProfile[1] },
    ])
  })

  test("lists the node's running browsers and stops one", async () => {
    const sent: { path: string; method: string }[] = []
    const client = browserClient(PROJECT, async (path, init) => {
      const method = init?.method ?? "GET"
      sent.push({ path, method })
      return method === "DELETE" ? new Response(null, { status: 204 }) : Response.json(golden.running)
    }, { protocol: "https:", host: HOST })

    expect(await client.running()).toEqual(golden.running)
    await client.stopBrowser(golden.running[0]!.profile)

    expect(sent).toEqual([
      { path: "/api/n/self/browser/running", method: "GET" },
      { path: "/api/n/self/browser/running/work", method: "DELETE" },
    ])
  })

  test("previews and imports cookies into the project's profile", async () => {
    const sent: { path: string; body: unknown }[] = []
    const [report] = golden.cookieReports
    const client = browserClient(PROJECT, async (path, init) => {
      sent.push({ path, body: JSON.parse(String(init?.body)) })
      return Response.json(report)
    }, { protocol: "https:", host: HOST })
    const { from, domains, declined } = golden.cookieImport

    expect(await client.previewCookies(from, domains)).toEqual(report!)
    expect(await client.importCookies(from, domains, declined)).toEqual(report!)

    expect(sent).toEqual([
      { path: "/api/n/self/browser/p%201/cookies/preview", body: { from, domains, declined: [] } },
      { path: "/api/n/self/browser/p%201/cookies", body: golden.cookieImport },
    ])
  })

  test("lists the project's captures and opens a trace through its link", async () => {
    const sent: { path: string; method: string }[] = []
    const client = browserClient(PROJECT, async (path, init) => {
      sent.push({ path, method: init?.method ?? "GET" })
      return Response.json(path.endsWith("/ticket") ? { url: CAPTURE_LINK, expiresAt: "2026-12-11T12:00:00Z" } : golden.captures)
    }, { protocol: "https:", host: HOST })

    expect(await client.captures()).toEqual(golden.captures)
    expect(await client.captureLink(CAPTURE)).toBe(CAPTURE_LINK)
    expect(await client.traceViewer(CAPTURE)).toBe(
      `/f/self/browser/p%201/devtools-ui/trace_app.html?traceURL=${encodeURIComponent(CAPTURE_LINK)}`
    )

    const ticket = { path: `/api/n/self/browser/p%201/captures/${CAPTURE}/ticket`, method: "POST" }
    expect(sent).toEqual([{ path: "/api/n/self/browser/p%201/captures", method: "GET" }, ticket, ticket])
  })

  test("refuses a capture link outside the project's captures", () => {
    const parse = (url: string) => captureTicketSchema.safeParse({ url, expiresAt: "2026-12-11T12:00:00Z" }).success

    expect(parse(CAPTURE_LINK)).toBe(true)
    expect(parse(CAPTURE_LINK.replace("/captures/", "/downloads/"))).toBe(false)
    expect(parse(`https://evil.example${CAPTURE_LINK}`)).toBe(false)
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

  test.each([
    [{ state: "idle" }, null, null],
    [{ state: "resolving" }, RESOLVING_BROWSER, null],
    [{ state: "downloading", version: VERSION, received: MIB, total: 4 * MIB }, DOWNLOADING_BROWSER, { key: "downloading", done: MIB, total: 4 * MIB, bytesPerSecond: null, secondsLeft: null }],
    [{ state: "unpacking", version: VERSION }, UNPACKING_BROWSER, null],
    [{ state: "failed", error: "disk full" }, null, null],
  ] as const)("an install %o reads as its title and the bytes it moves", (progress, title, transfer) => {
    expect(installTitle(progress)).toBe(title)
    expect(installTransfer(progress)).toEqual(transfer)
  })
})
