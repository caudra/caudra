import { afterEach, expect, test } from "bun:test"

import { ConfirmNeeded, RevisionChanged, type AppsApi, type CallOutcome, type Confirmation, type ConfirmRequest } from "@/apps/api"
import {
  APP_CHANGED,
  BUSY,
  DECLINED,
  DENIED,
  frameBridge,
  INPUT_TOO_LARGE,
  INVALID_INPUT,
  MAX_PENDING_CALLS,
  runTool,
  UNAVAILABLE,
  UNKNOWN_TOOL,
  type BridgeHost,
} from "./bridge"
import { APP_MESSAGE, APP_PROTOCOL, call, failed, MAX_INPUT_BYTES, mounted, OPAQUE_ORIGIN, ready, theme, type ParentMessage } from "./protocol"

const APP = "tracker"
const REVISION = "rev1"
const NEXT_REVISION = "rev2"
const TOOL = "list_issues"
const WRITE_TOOL = "close_issue"
const VALUE = { issues: 2 }
const REQUEST: ConfirmRequest = { tool: WRITE_TOOL, description: "Closes an issue", destructive: false, input: { id: 1 }, connections: [], approval: "a1" }
const REBOUND: ConfirmRequest = { ...REQUEST, approval: "a2" }
const LEFT = "left"

type Deferred = { resolve: (outcome: CallOutcome) => void; signal: AbortSignal }

const ports: MessagePort[] = []

afterEach(() => {
  for (const port of ports.splice(0)) port.close()
})

const settle = () => new Promise((resolve) => setTimeout(resolve, 0))

async function until(done: () => boolean) {
  while (!done()) await settle()
}

function fixture(overrides: Partial<BridgeHost> = {}) {
  const calls: Deferred[] = []
  const events: string[] = []
  const frame = {} as Window
  const bridge = frameBridge({
    frame: () => frame,
    tools: new Set([TOOL, WRITE_TOOL]),
    run: (_tool, _input, signal) => new Promise((resolve) => calls.push({ resolve, signal })),
    ready: () => events.push("ready"),
    mounted: () => events.push("mounted"),
    failed: (message) => events.push(message),
    left: () => events.push(LEFT),
    ...overrides,
  })
  const toWindow = (data: unknown, { source = frame, origin = OPAQUE_ORIGIN, port }: { source?: Window; origin?: string; port?: MessagePort } = {}) =>
    bridge.receive({ data, source, origin, ports: port ? [port] : [] })
  /** A frame document that starts: what it hears on its own port, and that port. */
  const start = () => {
    const channel = new MessageChannel()
    ports.push(channel.port1, channel.port2)
    const heard: ParentMessage[] = []
    channel.port1.onmessage = (event) => void heard.push(event.data)
    toWindow(ready(), { port: channel.port2 })
    return { port: channel.port1, heard }
  }
  return { bridge, calls, events, toWindow, start }
}

test("answers a call the frame made on its port with what the tool returned", async () => {
  const { calls, start } = fixture()
  const { port, heard } = start()
  port.postMessage(call(1, TOOL, {}))
  await until(() => calls.length === 1)
  calls[0]!.resolve({ ok: true, value: VALUE })
  await until(() => heard.length === 1)
  expect(heard).toEqual([{ type: APP_MESSAGE, v: APP_PROTOCOL, kind: "reply", id: 1, ok: true, value: VALUE }])
})

test.each([
  ["another window", { source: {} as Window }],
  ["this page's origin", { origin: location.origin }],
  ["no port", { port: undefined }],
])("takes no port from a ready from %s", (_, from) => {
  const { events, toWindow } = fixture()
  const { port1 } = new MessageChannel()
  ports.push(port1)
  toWindow(ready(), { port: port1, ...from })
  expect(events).toEqual([])
})

test("hears mounted and error reports on the port only", async () => {
  const { events, toWindow, start } = fixture()
  toWindow(mounted())
  const { port } = start()
  port.postMessage(mounted())
  port.postMessage(failed("boom"))
  await until(() => events.length === 3)
  expect(events).toEqual(["ready", "mounted", "boom"])
})

test.each([
  ["a second ready", true],
  ["a call to the window", false],
])("%s from the frame after its ready means another document", async (_, second) => {
  const { bridge, calls, events, toWindow, start } = fixture()
  const { port, heard } = start()
  if (second) start()
  else toWindow(call(1, TOOL, {}))
  expect(events).toEqual(["ready", LEFT])
  port.postMessage(call(2, TOOL, {}))
  bridge.send(theme("dark"))
  await settle()
  expect(calls).toHaveLength(0)
  expect(heard).toEqual([])
})

test("a reply outstanding as the frame navigates reaches neither document", async () => {
  const { calls, events, start } = fixture()
  const before = start()
  before.port.postMessage(call(1, TOOL, {}))
  await until(() => calls.length === 1)
  const after = start()
  expect(events).toEqual(["ready", LEFT])
  expect(calls[0]!.signal.aborted).toBe(true)
  calls[0]!.resolve({ ok: true, value: VALUE })
  await settle()
  expect(before.heard).toEqual([])
  expect(after.heard).toEqual([])
})

test.each([
  ["a tool the app lacks", "delete_everything", {}, UNKNOWN_TOOL],
  ["an input too large", TOOL, { text: "x".repeat(MAX_INPUT_BYTES) }, INVALID_INPUT],
])("refuses %s without calling the server", async (_, tool, input, kind) => {
  const { calls, start } = fixture()
  const { port, heard } = start()
  port.postMessage(call(1, tool, input))
  await until(() => heard.length === 1)
  expect(calls).toHaveLength(0)
  expect(heard).toMatchObject([{ kind: "reply", id: 1, ok: false, error: { kind } }])
  if (kind === INVALID_INPUT) expect(heard[0]).toMatchObject({ error: { message: INPUT_TOO_LARGE } })
})

test("bounds the calls in flight and ignores an id already in flight", async () => {
  const { calls, start } = fixture()
  const { port, heard } = start()
  for (let id = 1; id <= MAX_PENDING_CALLS; id++) port.postMessage(call(id, TOOL, {}))
  port.postMessage(call(1, TOOL, {}))
  port.postMessage(call(MAX_PENDING_CALLS + 1, TOOL, {}))
  await until(() => heard.length === 1)
  expect(calls).toHaveLength(MAX_PENDING_CALLS)
  expect(heard).toMatchObject([{ id: MAX_PENDING_CALLS + 1, ok: false, error: { kind: BUSY } }])
})

test("once closed, drops replies and aborts calls in flight", async () => {
  const { bridge, calls, start } = fixture()
  const { port, heard } = start()
  port.postMessage(call(1, TOOL, {}))
  await until(() => calls.length === 1)
  bridge.close()
  expect(calls[0]!.signal.aborted).toBe(true)
  calls[0]!.resolve({ ok: true, value: VALUE })
  port.postMessage(call(2, TOOL, {}))
  await settle()
  expect(heard).toEqual([])
  expect(calls).toHaveLength(1)
})

test("a call that fails to reach the server answers unavailable", async () => {
  const { start } = fixture({ run: () => Promise.reject(new Error("offline")) })
  const { port, heard } = start()
  port.postMessage(call(1, TOOL, {}))
  await until(() => heard.length === 1)
  expect(heard).toMatchObject([{ ok: false, error: { kind: UNAVAILABLE, message: "offline" } }])
})

type Sent = Parameters<AppsApi["call"]>[1]

/** A server that holds the first call of `WRITE_TOOL` for confirmation, then answers each in turn. */
function server(answers: (CallOutcome | Error)[]) {
  const sent: Sent[] = []
  const api: Pick<AppsApi, "call"> = {
    call: async (_app, body) => {
      sent.push(body)
      const answer = answers.shift()!
      if (answer instanceof Error) throw answer
      return answer
    },
  }
  return { api, sent }
}

function run(api: Pick<AppsApi, "call">, answer: Confirmation | null) {
  const asked: ConfirmRequest[] = []
  const changed: string[] = []
  const outcome = runTool(
    { api, app: APP, revision: REVISION, confirm: async (request) => (asked.push(request), answer), changed: (revision) => void changed.push(revision) },
    WRITE_TOOL,
    REQUEST.input,
    new AbortController().signal
  )
  return { outcome, asked, changed }
}

test.each<[Confirmation]>([["once"], ["remember"]])("asks the user, then sends the call again with confirm %s", async (answer) => {
  const { api, sent } = server([new ConfirmNeeded(REQUEST), { ok: true, value: VALUE }])
  const { outcome, asked } = run(api, answer)
  expect(await outcome).toEqual({ ok: true, value: VALUE })
  expect(asked).toEqual([REQUEST])
  expect(sent).toEqual([
    { revision: REVISION, tool: WRITE_TOOL, input: REQUEST.input },
    { revision: REVISION, tool: WRITE_TOOL, input: REQUEST.input, confirm: answer, approval: REQUEST.approval },
  ])
})

test("a declined call never reaches the server again", async () => {
  const { api, sent } = server([new ConfirmNeeded(REQUEST)])
  const { outcome } = run(api, null)
  expect(await outcome).toEqual({ ok: false, error: { kind: DENIED, message: DECLINED } })
  expect(sent).toHaveLength(1)
})

test("a call to a revision the server no longer runs reloads the app", async () => {
  const { api } = server([new RevisionChanged(NEXT_REVISION)])
  const { outcome, changed } = run(api, "once")
  expect(await outcome).toEqual({ ok: false, error: { kind: UNAVAILABLE, message: APP_CHANGED } })
  expect(changed).toEqual([NEXT_REVISION])
})

test("a call held again for authority that moved while the user was asked asks about what it is now", async () => {
  const { api, sent } = server([new ConfirmNeeded(REQUEST), new ConfirmNeeded(REBOUND), { ok: true, value: VALUE }])
  const { outcome, asked } = run(api, "once")
  expect(await outcome).toEqual({ ok: true, value: VALUE })
  expect(asked).toEqual([REQUEST, REBOUND])
  expect(sent.map((body) => body.approval)).toEqual([undefined, REQUEST.approval, REBOUND.approval])
})

test("a hold for the approval just given fails the call", async () => {
  const { api } = server([new ConfirmNeeded(REQUEST), new ConfirmNeeded(REQUEST)])
  await expect(run(api, "once").outcome).rejects.toBeInstanceOf(ConfirmNeeded)
})
