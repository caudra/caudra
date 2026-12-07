import { expect, test } from "bun:test"

import { LINK_END_TEXT, LINK_LOST_CLOSE, LINK_REFUSED_CLOSE, LINK_REMOVED_CLOSE, LINK_VERSION_CLOSE } from "@/lib/link-end"
import { nodeIdSchema } from "@/lib/node"
import { type ModeSetting, SLOW_ABOVE_MS, SLOW_FOR_MS } from "@/terminal/adapt"
import { HIGH_WATERMARK, LOW_WATERMARK, type Mode, REPLAY_ALL } from "@/terminal/flow"
import { FIRST_INPUT, inputFrames, MAX_INPUT_BODY, MAX_INPUT_BYTES, MAX_PENDING_INPUT, PENDING_INPUT_TTL_MS } from "@/terminal/inputs"
import { PING_SEEN_MS, PING_UNSEEN_MS } from "@/terminal/rtt"
import {
  CONTROL_TAG,
  EXITED_CLOSE,
  FELL_BEHIND_CLOSE,
  FRAME_HEADER_BYTES,
  FRAME_NUMBER_AT,
  FRAME_OFFSET_AT,
  FRAME_PART_TAG,
  FRAME_TAG,
  INPUT_DROPPED_TEXT,
  OUTPUT_TAG,
  RAW_MODE,
  RETRY_FIRST_MS,
  RETRY_MAX_MS,
  SCREEN_RESET,
  SILENCE_NOTICE_MS,
  silenceNotice,
  SYNC_MODE,
  TerminalGone,
  TerminalLink,
  terminalSocketUrl,
  type LinkDeps,
  type Screen,
  type ScreenMark,
  type SocketEvents,
} from "@/terminal/link"
import type { OpenRefused, OpenTarget } from "@/terminal/open"

const TERMINAL = 3
const TICKET = "ticket"
const EARLIER = "earlier"
const LIVE = "live"
const STALE = "stale"
/** A close that is not the server's exit: the page went away. */
const DROPPED = 1006
const TRUNCATED_AT = 4096
const encoder = new TextEncoder()
const decoder = new TextDecoder()
const RESET = decoder.decode(SCREEN_RESET)

interface Opened {
  ticket: string
  events: SocketEvents
  sent: Uint8Array[]
  closed: boolean
  /** The cursor its hello asked for output from. */
  cursor: number | undefined
  /** The mode its hello asked for. */
  mode: string | undefined
}

interface SentHello {
  hello: { client: string; seq: number; cursor: number; mode: string }
}

function controlsOn(socket: Opened): object[] {
  return socket.sent.filter((frame) => frame[0] === CONTROL_TAG).map((frame) => JSON.parse(decoder.decode(frame.subarray(1))))
}

function inputsOn(socket: Opened): string[] {
  return socket.sent.filter((frame) => frame[0] === OUTPUT_TAG).map((frame) => decoder.decode(frame.subarray(1)))
}

function output(text: string): Uint8Array {
  const body = encoder.encode(text)
  const frame = new Uint8Array(body.length + 1)
  frame[0] = OUTPUT_TAG
  frame.set(body, 1)
  return frame
}

function control(cursor: number, truncated: boolean): Uint8Array {
  return Uint8Array.of(CONTROL_TAG, ...encoder.encode(JSON.stringify({ cursor, truncated })))
}

/** A link over fake sockets, with what its screen showed and the timers it
 * set, which only `fire` runs. Its screen draws at once, or, with
 * `drawsLater`, only when `draw` says. A test may hand a screen of its own.
 * Each socket opens as soon as the link takes it, unless `opensLater`. The
 * link starts with the mode `setting`, else every byte. */
function rig(
  ticket: LinkDeps["ticket"] = async () => TICKET,
  drawsLater = false,
  screen?: Screen,
  opensLater = false,
  setting: ModeSetting = "raw"
) {
  const shown: string[] = []
  const modes: Mode[] = []
  const undrawn: { bytes: number; drawn: () => void }[] = []
  const opened: Opened[] = []
  const ended: number[] = []
  const timers: { ms: number; run: () => void }[] = []
  const clock = { now: 0 }
  const link = new TerminalLink(
    TERMINAL,
    screen ?? {
      write: (bytes, drawn) => {
        shown.push(decoder.decode(bytes))
        if (drawsLater) {
          undrawn.push({ bytes: bytes.length, drawn })
        } else {
          drawn()
        }
      },
    },
    {
      ticket,
      openSocket: (id, ticket, events) => {
        expect(id).toBe(TERMINAL)
        const socket: Opened = {
          ticket,
          events,
          sent: [],
          closed: false,
          get cursor() {
            return (controlsOn(this)[0] as SentHello | undefined)?.hello.cursor
          },
          get mode() {
            return (controlsOn(this)[0] as SentHello | undefined)?.hello.mode
          },
        }
        opened.push(socket)
        if (!opensLater) {
          queueMicrotask(() => events.opened())
        }
        return { send: (input) => socket.sent.push(input), close: () => (socket.closed = true) }
      },
      setTimeout: (run, ms) => {
        const timer = { ms, run }
        timers.push(timer)
        return () => timers.splice(timers.indexOf(timer), 1)
      },
      now: () => clock.now,
      ended: (id) => ended.push(id),
      moded: (id, mode) => {
        expect(id).toBe(TERMINAL)
        modes.push(mode)
      },
    },
    setting
  )
  const settled = () => new Promise((resolve) => setTimeout(resolve, 0))
  const fire = async () => {
    for (const timer of timers.splice(0)) {
      timer.run()
    }
    await settled()
  }
  /** Draws the oldest `frames` writes the screen holds, or all of them. */
  const draw = async (frames = undrawn.length) => {
    for (const { drawn } of undrawn.splice(0, frames)) {
      drawn()
    }
    await settled()
  }
  const undrawnBytes = () => undrawn.reduce((sum, { bytes }) => sum + bytes, 0)
  return { link, shown, opened, ended, modes, timers, clock, settled, fire, draw, undrawnBytes }
}

const FLOOD = "x".repeat(HIGH_WATERMARK + 1)
const FRAME_BYTES = 64 * 1024
/** Frames that fill the high watermark, and the one more the link still
 * shows at it. */
const FRAMES_TO_HIGH = HIGH_WATERMARK / FRAME_BYTES
const FRAMES_PAST_HIGH = FRAMES_TO_HIGH + 1
/** Frames the screen draws from just past the high watermark until what is
 * left is down to the low one. */
const FRAMES_TO_LOW = FRAMES_PAST_HIGH - LOW_WATERMARK / FRAME_BYTES
/** What the server's ring replays at most. */
const RING_FRAMES = FRAMES_TO_HIGH
const REPLAYS = 4
const FIRST = "a"
const SECOND = "b"
const FILLER = "x"

function frameOf(letter: string): Uint8Array {
  return output(letter.repeat(FRAME_BYTES))
}

/** Replays `letters` as a frame each from the socket's cursor, then its
 * control frame. */
function replay(socket: Opened, letters: string[]) {
  for (const letter of letters) {
    socket.events.frame(frameOf(letter))
  }
  socket.events.frame(control(socket.cursor! + letters.length * FRAME_BYTES, false))
}

/** A socket with nothing to replay, then `frames` frames of live output. */
function flood(socket: Opened, frames: number) {
  replay(socket, [])
  for (let frame = 0; frame < frames; frame++) {
    socket.events.frame(frameOf(FILLER))
  }
}

test.each([
  ["a server's fell-behind close", FELL_BEHIND_CLOSE],
  ["a dropped socket", DROPPED],
])("%s past the high watermark reconnects only once the screen drew down to the low one", async (_, code) => {
  const { opened, settled, fire, draw } = rig(undefined, true)
  await settled()
  flood(opened[0]!, FRAMES_PAST_HIGH)

  opened[0]!.events.closed(code)
  await fire()
  const whileAboveHigh = opened.length
  await draw(FRAMES_TO_LOW - 1)
  await fire()
  const whileAboveLow = opened.length
  await draw(1)

  expect(whileAboveHigh).toBe(1)
  expect(whileAboveLow).toBe(1)
  expect(opened.map((socket) => socket.cursor)).toEqual([REPLAY_ALL, FRAMES_PAST_HIGH * FRAME_BYTES])
})

test("fell-behind closes on a screen that does not draw leave no more than one replay past the high watermark", async () => {
  const { opened, settled, undrawnBytes } = rig(undefined, true)
  await settled()
  flood(opened[0]!, FRAMES_PAST_HIGH)

  let most = undrawnBytes()
  for (let close = 0; close < REPLAYS; close++) {
    const sockets = opened.length
    opened.at(-1)!.events.closed(FELL_BEHIND_CLOSE)
    await settled()
    if (opened.length > sockets) {
      replay(opened.at(-1)!, Array(RING_FRAMES).fill(FILLER))
    }
    most = Math.max(most, undrawnBytes())
  }

  expect(most).toBeLessThanOrEqual(HIGH_WATERMARK + FRAME_BYTES + RING_FRAMES * FRAME_BYTES)
})

test("output after a held frame waits behind it, though the screen drew below the high watermark", async () => {
  const { link, shown, opened, settled, draw } = rig(undefined, true)
  await settled()
  flood(opened[0]!, FRAMES_PAST_HIGH)
  opened[0]!.events.frame(frameOf(FIRST))

  await draw(1)
  opened[0]!.events.frame(frameOf(SECOND))
  await draw()
  replay(opened.at(-1)!, [FIRST, SECOND])
  await draw()

  expect(shown.map((text) => text[0]).filter((letter) => letter !== FILLER)).toEqual([FIRST, SECOND])
  expect(opened.map((socket) => socket.cursor)).toEqual([REPLAY_ALL, FRAMES_PAST_HIGH * FRAME_BYTES])
  expect(link.shown).toBe((FRAMES_PAST_HIGH + 2) * FRAME_BYTES)
})

test("replayed output counts toward the high watermark like live output", async () => {
  const { shown, opened, settled, draw, undrawnBytes } = rig(undefined, true)
  await settled()
  flood(opened[0]!, FRAMES_PAST_HIGH)
  opened[0]!.events.closed(FELL_BEHIND_CLOSE)
  await draw(FRAMES_TO_LOW)
  replay(opened[1]!, Array(RING_FRAMES).fill(FILLER))
  const afterReplay = undrawnBytes()

  opened[1]!.events.frame(frameOf(FIRST))

  expect(afterReplay).toBeGreaterThan(HIGH_WATERMARK)
  expect(shown.map((text) => text[0])).not.toContain(FIRST)
})

test("one frame past the high watermark waits for the screen to draw, on the same socket", async () => {
  const { link, shown, opened, settled, draw } = rig(undefined, true)
  await settled()
  opened[0]!.events.frame(control(REPLAY_ALL, false))
  opened[0]!.events.frame(output(FLOOD))

  opened[0]!.events.frame(output(LIVE))
  const heldBack = [...shown]
  await draw()

  expect(heldBack).toEqual([FLOOD])
  expect(shown).toEqual([FLOOD, LIVE])
  expect(link.shown).toBe(FLOOD.length + LIVE.length)
  expect(opened).toHaveLength(1)
  expect(opened[0]!.closed).toBe(false)
})

test("output past the high watermark stops the socket until the screen drew, then resumes from what it shows", async () => {
  const { link, shown, opened, settled, draw } = rig(undefined, true)
  await settled()
  opened[0]!.events.frame(control(REPLAY_ALL, false))
  opened[0]!.events.frame(output(FLOOD))

  opened[0]!.events.frame(output(EARLIER))
  opened[0]!.events.frame(output(LIVE))
  const stopped = opened[0]!.closed
  const socketsWhileUndrawn = opened.length
  await draw()

  expect(stopped).toBe(true)
  expect(socketsWhileUndrawn).toBe(1)
  expect(shown).toEqual([FLOOD])
  expect(link.shown).toBe(FLOOD.length)
  expect(opened.map((socket) => socket.cursor)).toEqual([REPLAY_ALL, FLOOD.length])
})

test("a replay shows once its control frame confirms where live output starts", async () => {
  const { link, shown, opened, settled } = rig()
  await settled()
  const [socket] = opened

  socket!.events.frame(output(EARLIER))
  const beforeControl = [...shown]
  socket!.events.frame(control(EARLIER.length, false))
  socket!.events.frame(output(LIVE))

  expect(socket!.cursor).toBe(REPLAY_ALL)
  expect(beforeControl).toEqual([])
  expect(shown).toEqual([EARLIER, LIVE])
  expect(link.shown).toBe(EARLIER.length + LIVE.length)
})

test("a replay the ring could not start at the cursor clears the screen first", async () => {
  const { link, shown, opened, settled } = rig()
  await settled()

  opened[0]!.events.frame(output(EARLIER))
  opened[0]!.events.frame(control(TRUNCATED_AT, true))

  expect(shown).toEqual([RESET, EARLIER])
  expect(link.shown).toBe(TRUNCATED_AT)
})

test("a dropped socket reconnects from what the screen shows, with a fresh ticket", async () => {
  const tickets: string[] = []
  const { opened, timers, settled, fire } = rig(async () => {
    tickets.push(TICKET)
    return TICKET
  })
  await settled()
  opened[0]!.events.frame(control(REPLAY_ALL, false))
  opened[0]!.events.frame(output(LIVE))

  opened[0]!.events.closed(DROPPED)
  const delays = timers.map((timer) => timer.ms)
  await fire()

  expect(delays).toEqual([RETRY_FIRST_MS])
  expect(opened.map((socket) => socket.cursor)).toEqual([REPLAY_ALL, LIVE.length])
  expect(tickets).toHaveLength(2)
})

test("a route that opened takes the open socket's place once its own socket opened, from what the screen shows", async () => {
  const { link, shown, opened, timers, settled } = rig()
  await settled()
  opened[0]!.events.frame(control(REPLAY_ALL, false))
  opened[0]!.events.frame(output(EARLIER))

  await link.supersede()
  await settled()
  opened[0]!.events.frame(output(STALE))
  opened[1]!.events.frame(control(EARLIER.length, false))
  opened[1]!.events.frame(output(LIVE))

  expect(opened.map((socket) => socket.cursor)).toEqual([REPLAY_ALL, EARLIER.length])
  expect(opened.map((socket) => socket.closed)).toEqual([true, false])
  expect(shown).toEqual([EARLIER, LIVE])
  expect(timers.map((timer) => timer.ms)).not.toContain(RETRY_FIRST_MS)
})

test("a socket that closed before it could take the open one's place leaves it carrying the terminal", async () => {
  const { link, shown, opened, settled } = rig(undefined, false, undefined, true)
  await settled()
  opened[0]!.events.opened()
  opened[0]!.events.frame(control(REPLAY_ALL, false))

  await link.supersede()
  opened[1]!.events.closed(DROPPED)
  opened[0]!.events.frame(output(LIVE))

  expect(opened).toHaveLength(2)
  expect(opened[0]!.closed).toBe(false)
  expect(shown).toEqual([LIVE])
})

test("a socket that fell behind reconnects at once, from what the screen shows", async () => {
  const { opened, settled } = rig()
  await settled()
  opened[0]!.events.frame(control(REPLAY_ALL, false))
  opened[0]!.events.frame(output(LIVE))

  opened[0]!.events.closed(FELL_BEHIND_CLOSE)
  await settled()

  expect(opened.map((socket) => socket.cursor)).toEqual([REPLAY_ALL, LIVE.length])
})

test("each failed reconnect waits twice as long, up to a cap, and a socket that replays starts over", async () => {
  const { opened, timers, settled, fire } = rig()
  await settled()
  const delays: number[] = []
  const drop = async () => {
    opened.at(-1)!.events.closed(DROPPED)
    delays.push(...timers.map((timer) => timer.ms))
    await fire()
  }

  for (const _ of [1, 2, 3, 4, 5, 6]) {
    await drop()
  }
  opened.at(-1)!.events.frame(control(REPLAY_ALL, false))
  await drop()

  const doubling = [1, 2, 4, 8, 16, 16].map((times) => Math.min(RETRY_FIRST_MS * times, RETRY_MAX_MS))
  expect(delays).toEqual([...doubling, RETRY_FIRST_MS])
})

test("output from a socket that was replaced shows nowhere", async () => {
  const { shown, opened, settled, fire } = rig()
  await settled()
  const [stale] = opened
  stale!.events.closed(DROPPED)
  await fire()

  stale!.events.frame(control(REPLAY_ALL, false))
  stale!.events.frame(output(EARLIER))

  expect(shown).toEqual([])
})

test("an exited terminal says so and connects no more", async () => {
  const { opened, ended, timers, settled } = rig()
  await settled()

  opened[0]!.events.closed(EXITED_CLOSE)

  expect(ended).toEqual([TERMINAL])
  expect(timers).toEqual([])
})

test("a terminal the server no longer runs ends without a socket", async () => {
  const { opened, ended, timers, settled } = rig(async () => {
    throw new TerminalGone()
  })
  await settled()

  expect(opened).toEqual([])
  expect(ended).toEqual([TERMINAL])
  expect(timers).toEqual([])
})

test("a disposed link closes its socket and does not reconnect", async () => {
  const { link, opened, timers, settled } = rig()
  await settled()
  const [socket] = opened

  link.dispose()
  socket!.events.closed(DROPPED)

  expect(socket!.closed).toBe(true)
  expect(timers).toEqual([])
})

test("a paste larger than a frame goes out in frames the server takes, in order", async () => {
  const { link, opened, settled } = rig()
  await settled()
  const paste = new Uint8Array(MAX_INPUT_BODY * 2 + 1).map((_, at) => at % 251)

  link.input(paste)

  const sent = opened[0]!.sent.filter((frame) => frame[0] === OUTPUT_TAG)
  expect(sent.map((frame) => frame.length)).toEqual([MAX_INPUT_BYTES, MAX_INPUT_BYTES, 2])
  expect(Uint8Array.from(sent.flatMap((frame) => [...frame.subarray(1)]))).toEqual(paste)
})

test("input the most a frame carries stays one frame, which the tag still fits beside", () => {
  expect(inputFrames(new Uint8Array(MAX_INPUT_BODY))).toHaveLength(1)
  expect(MAX_INPUT_BODY + 1).toBe(MAX_INPUT_BYTES)
})

const ESC = "\x1b"
const BEL = "\x07"
const CAN = "\x18"
const OSC_START = "]"
const RIS_FINAL = "c"
const OLD = "old"
const NEW = "new"
const UNFINISHED_TITLE = `${ESC}${OSC_START}0;ti`
const VISIBLE = "visible"

/**
 * A screen that draws only when `draw` says, and parses as xterm does for
 * what these tests need: an OSC string runs until BEL, CAN abandons it, and
 * RIS clears the screen and the parser. Its `reset` clears what shows at
 * once and leaves the parser be, as xterm's `reset()` does.
 */
function modelScreen() {
  const queued: { bytes: Uint8Array; drawn: () => void }[] = []
  let shows = ""
  let state: "text" | "escape" | "osc" = "text"
  const parse = (text: string) => {
    for (const char of text) {
      if (state === "osc") {
        state = char === BEL || char === CAN ? "text" : "osc"
      } else if (state === "escape") {
        state = char === OSC_START ? "osc" : "text"
        shows = char === RIS_FINAL ? "" : shows
      } else if (char === ESC) {
        state = "escape"
      } else if (char !== CAN) {
        shows += char
      }
    }
  }
  const screen = {
    write: (bytes: Uint8Array, drawn: () => void) => queued.push({ bytes, drawn }),
    reset: () => (shows = ""),
  }
  const draw = () => {
    for (const { bytes, drawn } of queued.splice(0)) {
      parse(decoder.decode(bytes))
      drawn()
    }
  }
  return { screen, draw, shows: () => shows }
}

/** Shows `before` on one socket, drops it, and replays `replayed` cut short
 * on the next, drawing what came before the drop only if `drawnBeforeDrop`. */
async function truncatedReplayAfter(before: string, replayed: string, drawnBeforeDrop: boolean) {
  const model = modelScreen()
  const { opened, settled, fire } = rig(undefined, true, model.screen)
  await settled()
  opened[0]!.events.frame(control(REPLAY_ALL, false))
  opened[0]!.events.frame(output(before))
  if (drawnBeforeDrop) {
    model.draw()
  }
  opened[0]!.events.closed(DROPPED)
  await fire()
  opened[1]!.events.frame(output(replayed))
  opened[1]!.events.frame(control(TRUNCATED_AT, true))
  model.draw()
  return model.shows()
}

test("a replay cut short clears output the screen had yet to draw before it", async () => {
  expect(await truncatedReplayAfter(OLD, NEW, false)).toBe(NEW)
})

test("a replay cut short shows though the output before it left an escape string open", async () => {
  expect(await truncatedReplayAfter(UNFINISHED_TITLE, VISIBLE, true)).toBe(VISIBLE)
})

test("a socket that falls behind before its control frame waits twice as long each time", async () => {
  const { opened, timers, settled, fire } = rig()
  await settled()
  const delays: number[] = []

  for (const _ of [1, 2, 3]) {
    opened.at(-1)!.events.closed(FELL_BEHIND_CLOSE)
    delays.push(...timers.map((timer) => timer.ms))
    await fire()
  }

  expect(delays).toEqual([RETRY_FIRST_MS, RETRY_FIRST_MS * 2, RETRY_FIRST_MS * 4])
  expect(opened).toHaveLength(4)
})

test.each([
  ["no JSON", "{"],
  ["a negative cursor", '{"cursor":-1,"truncated":false}'],
  ["a fractional cursor", '{"cursor":1.5,"truncated":false}'],
  ["a cursor past a safe integer", `{"cursor":${2 ** 53},"truncated":false}`],
  ["a cursor in quotes", '{"cursor":"7","truncated":false}'],
  ["no truncated", '{"cursor":7}'],
  ["truncated in words", '{"cursor":7,"truncated":"yes"}'],
  ["a negative unanswered count", '{"cursor":7,"truncated":false,"unanswered":-1}'],
  ["an unanswered count in quotes", '{"cursor":7,"truncated":false,"unanswered":"7"}'],
  ["more unanswered bytes than the replay", `{"cursor":7,"truncated":false,"unanswered":${EARLIER.length + 1}}`],
  ["an array", "[7,false]"],
  ["null", "null"],
  ["nothing in it", "{}"],
  ["a notice it does not know", '{"inputAcks":1}'],
  ["two notices", '{"inputAck":1,"echoAck":1}'],
  ["a negative input ack", '{"inputAck":-1}'],
  ["a fractional echo ack", '{"echoAck":1.5}'],
  ["a pong in words", '{"pong":"7"}'],
])("a control frame with %s closes its socket, which backs off", async (_, body) => {
  const { shown, opened, timers, settled } = rig()
  await settled()
  opened[0]!.events.frame(output(EARLIER))

  opened[0]!.events.frame(Uint8Array.of(CONTROL_TAG, ...encoder.encode(body)))

  expect(opened[0]!.closed).toBe(true)
  expect(timers.map((timer) => timer.ms)).toEqual([RETRY_FIRST_MS])
  expect(shown).toEqual([])
})

test("a control frame's other fields change nothing but where live output starts", async () => {
  const { shown, ended, opened, settled } = rig()
  await settled()
  const [socket] = opened
  socket!.events.frame(output(EARLIER))

  socket!.events.frame(
    Uint8Array.of(
      CONTROL_TAG,
      ...encoder.encode(JSON.stringify({ cursor: EARLIER.length, truncated: false, kind: "closed", why: "exited" }))
    )
  )

  expect(ended).toEqual([])
  expect(shown).toEqual([EARLIER])
  expect(socket!.closed).toBe(false)
})

test("a terminal whose node's link was lost reconnects with backoff", async () => {
  const { opened, timers, settled, fire } = rig()
  await settled()

  opened[0]!.events.closed(LINK_LOST_CLOSE)
  const delays = timers.map((timer) => timer.ms)
  await fire()

  expect(delays).toEqual([RETRY_FIRST_MS])
  expect(opened).toHaveLength(2)
})

test.each([
  [LINK_REFUSED_CLOSE, LINK_END_TEXT.refused],
  [LINK_VERSION_CLOSE, LINK_END_TEXT.version],
  [LINK_REMOVED_CLOSE, LINK_END_TEXT.removed],
])("a terminal closed with %d says why and connects no more", async (code, why) => {
  const { shown, opened, ended, timers, settled } = rig()
  await settled()

  opened[0]!.events.closed(code)

  expect(shown.join("")).toContain(why)
  expect(timers).toEqual([])
  expect(ended).toEqual([])
  expect(opened).toHaveLength(1)
})

test("a terminal's socket is addressed through its node", () => {
  const location = { protocol: "https:", host: "hub.test" }
  const linked = nodeIdSchema.parse("n".repeat(43))

  expect(terminalSocketUrl(location, TERMINAL)).toBe(`wss://hub.test/api/n/self/terminals/${TERMINAL}/connect`)
  expect(terminalSocketUrl(location, TERMINAL, linked)).toBe(`wss://hub.test/api/n/${linked}/terminals/${TERMINAL}/connect`)
})

const CLIENT_ID = /^[0-9a-f-]{36}$/
const TYPED = "ls"
const MORE = "pwd"

function notice(body: object): Uint8Array {
  return Uint8Array.of(CONTROL_TAG, ...encoder.encode(JSON.stringify(body)))
}

/** A link whose first socket opened and replayed nothing. */
async function live() {
  const linked = rig()
  await linked.settled()
  linked.opened[0]!.events.frame(control(REPLAY_ALL, false))
  return linked
}

/** Drops the newest socket, and returns the next once it opened. */
async function reconnect({ opened, fire }: Awaited<ReturnType<typeof live>>) {
  opened.at(-1)!.events.closed(DROPPED)
  await fire()
  return opened.at(-1)!
}

test("a socket opens with a hello naming the page, its first input, and the cursor, then pings", async () => {
  const { link, opened } = await live()

  link.input(TYPED)

  expect(controlsOn(opened[0]!)).toEqual([
    { hello: { client: expect.stringMatching(CLIENT_ID), seq: FIRST_INPUT, cursor: REPLAY_ALL, mode: RAW_MODE } },
    { ping: 0 },
  ])
  expect(inputsOn(opened[0]!)).toEqual([TYPED])
})

test("input the server did not acknowledge goes again on the next socket, which names the first of it", async () => {
  const linked = await live()
  const { link, opened } = linked
  link.input(TYPED)
  link.input(MORE)
  opened[0]!.events.frame(notice({ inputAck: FIRST_INPUT }))

  const next = await reconnect(linked)

  const [first, second] = [controlsOn(opened[0]!)[0] as SentHello, controlsOn(next)[0] as SentHello]
  expect(second.hello).toEqual({ client: first.hello.client, seq: FIRST_INPUT + 1, cursor: REPLAY_ALL, mode: RAW_MODE })
  expect(inputsOn(next)).toEqual([MORE])
})

test("input returns its number", async () => {
  const { link, settled } = rig()
  await settled()

  expect([link.input(TYPED), link.input(MORE)]).toEqual([FIRST_INPUT, FIRST_INPUT + 1])
})

/** A screen that takes marks, logging its output and marks in the order the link handed them. */
function markingScreen() {
  const handed: (string | ScreenMark)[] = []
  const screen: Screen = {
    write: (bytes, drawn) => {
      handed.push(decoder.decode(bytes))
      drawn()
    },
    mark: (mark, drawn) => {
      handed.push(mark)
      drawn()
    },
  }
  return { screen, handed }
}

test("a screen that takes marks hears an echo ack as a mark where it came in the output", async () => {
  const { screen, handed } = markingScreen()
  const { opened, settled } = rig(undefined, false, screen)
  await settled()
  opened[0]!.events.frame(control(REPLAY_ALL, false))

  opened[0]!.events.frame(output(TYPED))
  opened[0]!.events.frame(notice({ echoAck: FIRST_INPUT }))
  opened[0]!.events.frame(output(MORE))

  expect(handed).toEqual([{ kind: "live" }, TYPED, { kind: "echoed", seq: FIRST_INPUT }, MORE])
})

test("only the first replay of a link ends with a live mark", async () => {
  const { screen, handed } = markingScreen()
  const { opened, settled, fire } = rig(undefined, false, screen)
  await settled()
  opened[0]!.events.frame(output(EARLIER))
  opened[0]!.events.frame(control(EARLIER.length, false))
  opened[0]!.events.frame(output(LIVE))

  opened[0]!.events.closed(DROPPED)
  await fire()
  opened[1]!.events.frame(output(MORE))
  opened[1]!.events.frame(control(EARLIER.length + LIVE.length + MORE.length, false))

  expect(handed).toEqual([EARLIER, { kind: "live" }, LIVE, MORE])
})

test("the replay's unanswered bytes follow an answering mark, and the replay ends with the live mark", async () => {
  const { screen, handed } = markingScreen()
  const { opened, settled } = rig(undefined, false, screen)
  await settled()
  opened[0]!.events.frame(output(EARLIER))
  opened[0]!.events.frame(output(STALE))

  opened[0]!.events.frame(notice({ cursor: EARLIER.length + STALE.length, truncated: true, unanswered: STALE.length + 1 }))
  opened[0]!.events.frame(output(LIVE))

  expect(handed).toEqual([RESET, EARLIER.slice(0, -1), { kind: "answering" }, EARLIER.slice(-1), STALE, { kind: "live" }, LIVE])
})

test("a control frame without an unanswered count answers nothing of the replay", async () => {
  const { screen, handed } = markingScreen()
  const { opened, settled } = rig(undefined, false, screen)
  await settled()
  opened[0]!.events.frame(output(EARLIER))

  opened[0]!.events.frame(control(EARLIER.length, false))

  expect(handed).toEqual([EARLIER, { kind: "live" }])
})

test("a sync link's first frame answers its queries, and is where live output starts", async () => {
  const { screen, handed } = markingScreen()
  const { opened, settled } = rig(undefined, false, screen, false, "sync")
  await settled()

  opened[0]!.events.frame(screenFrame(SCREEN))
  opened[0]!.events.frame(screenFrame(SCREEN, FRAME_NUMBER + 1))

  expect(handed).toEqual([{ kind: "answering" }, SCREEN, { kind: "live" }, SCREEN])
})

test("a file a program asked to open, and one refused, reach the screen as the server told them", async () => {
  const target: OpenTarget = { worktree: "w1", root: "/repo", branch: "main", loose: false, path: "src/a.ts", line: 3, column: null }
  const refusal: OpenRefused = { path: "/gone.ts", reason: "No such file" }
  const opens: OpenTarget[] = []
  const refusals: OpenRefused[] = []
  const { opened, settled } = rig(undefined, false, { write: (_, drawn) => drawn(), open: (next) => opens.push(next), refused: (next) => refusals.push(next) })
  await settled()
  opened[0]!.events.frame(control(REPLAY_ALL, false))

  opened[0]!.events.frame(notice({ open: target }))
  opened[0]!.events.frame(notice({ openRefused: refusal }))

  expect(opens).toEqual([target])
  expect(refusals).toEqual([refusal])
})

test("input typed before the socket opens goes once it does, after the hello", async () => {
  const { link, opened, settled } = rig(undefined, false, undefined, true)
  await settled()

  link.input(TYPED)
  const before = opened[0]!.sent.length
  opened[0]!.events.opened()

  expect(before).toBe(0)
  expect(opened[0]!.sent[0]![0]).toBe(CONTROL_TAG)
  expect(inputsOn(opened[0]!)).toEqual([TYPED])
})

test("input past the cap while no socket is open is dropped whole, and the screen says so once", async () => {
  const { link, shown, opened, fire } = await live()
  opened[0]!.events.closed(DROPPED)
  link.input(TYPED)
  link.input("x".repeat(MAX_PENDING_INPUT))
  link.input("y".repeat(MAX_PENDING_INPUT))
  await fire()

  expect(shown.filter((text) => text.includes(INPUT_DROPPED_TEXT))).toHaveLength(1)
  expect(inputsOn(opened[1]!)).toEqual([TYPED])
})

test("input that waited for a socket past its time is dropped, and the screen says so", async () => {
  const { link, shown, opened, clock, fire } = await live()
  opened[0]!.events.closed(DROPPED)
  link.input(TYPED)
  clock.now += PENDING_INPUT_TTL_MS + 1
  link.input(MORE)
  await fire()

  expect(shown.join("")).toContain(INPUT_DROPPED_TEXT)
  expect(inputsOn(opened[1]!)).toEqual([MORE])
})

test("a pong measures the round trip, and pings come less often while the terminal is out of sight", async () => {
  const { link, opened, timers, clock } = await live()
  const shownInterval = timers.map((timer) => timer.ms)
  clock.now = 40
  opened[0]!.events.frame(notice({ pong: 0 }))

  link.show(false)

  expect(shownInterval).toEqual([PING_SEEN_MS])
  expect(timers.map((timer) => timer.ms)).toEqual([PING_UNSEEN_MS])
  expect(link.rtt).toEqual({ srtt: 40, rttvar: 20 })
})

test("silence counts from the last frame while the terminal shows, and stops once it ended", async () => {
  const { link, opened, clock } = await live()
  clock.now = SILENCE_NOTICE_MS
  const quiet = link.silence
  opened[0]!.events.frame(output(LIVE))
  const heard = link.silence
  link.show(false)
  clock.now += SILENCE_NOTICE_MS
  link.show(true)
  const backInSight = link.silence
  opened[0]!.events.closed(EXITED_CLOSE)

  expect([quiet, heard, backInSight, link.silence]).toEqual([SILENCE_NOTICE_MS, 0, 0, null])
})

test.each([
  [null, null],
  [SILENCE_NOTICE_MS - 1, null],
  [SILENCE_NOTICE_MS + 500, "Last heard from the server 3 s ago"],
])("a silence of %p ms says %p", (ms, said) => {
  expect(silenceNotice(ms)).toBe(said)
})

const FRAME_NUMBER = 5
const FRAME_AT = 4096
const SCREEN = "screen"
const PARTS = ["sc", "re", "en"]
const SLOW_RTT_MS = SLOW_ABOVE_MS + 1

/** A part of sync frame `number` that shows the output up to `at`. */
function screenFrame(text: string, number = FRAME_NUMBER, tag = FRAME_TAG, at: bigint = BigInt(FRAME_AT)): Uint8Array {
  const body = encoder.encode(text)
  const frame = new Uint8Array(FRAME_HEADER_BYTES + body.length)
  const header = new DataView(frame.buffer)
  frame[0] = tag
  header.setUint32(FRAME_NUMBER_AT, number)
  header.setBigUint64(FRAME_OFFSET_AT, at)
  frame.set(body, FRAME_HEADER_BYTES)
  return frame
}

const acksOn = (socket: Opened) => controlsOn(socket).filter((control) => "ack" in control)

test("a sync link asks for sync, and acks each frame on its socket once the screen drew it", async () => {
  const { link, shown, opened, modes, settled, draw } = rig(undefined, true, undefined, false, "sync")
  await settled()

  opened[0]!.events.frame(screenFrame(SCREEN))
  const beforeDrawn = acksOn(opened[0]!)
  await draw()

  expect(opened[0]!.mode).toBe(SYNC_MODE)
  expect(modes).toEqual([SYNC_MODE])
  expect(shown).toEqual([SCREEN])
  expect(beforeDrawn).toEqual([])
  expect(acksOn(opened[0]!)).toEqual([{ ack: FRAME_NUMBER }])
  expect(link.shown).toBe(FRAME_AT)
})

test("a frame in parts shows in one write once its last part came, and acks once", async () => {
  const { shown, opened, settled } = rig(undefined, false, undefined, false, "sync")
  await settled()

  for (const part of PARTS.slice(0, -1)) {
    opened[0]!.events.frame(screenFrame(part, FRAME_NUMBER, FRAME_PART_TAG))
  }
  const beforeLast = [...shown]
  opened[0]!.events.frame(screenFrame(PARTS.at(-1)!))

  expect(beforeLast).toEqual([])
  expect(shown).toEqual([PARTS.join("")])
  expect(acksOn(opened[0]!)).toEqual([{ ack: FRAME_NUMBER }])
})

test("a frame drawn after its socket went acks nowhere", async () => {
  const { opened, settled, fire, draw } = rig(undefined, true, undefined, false, "sync")
  await settled()

  opened[0]!.events.frame(screenFrame(SCREEN))
  opened[0]!.events.closed(DROPPED)
  await fire()
  await draw()

  expect(opened.map(acksOn)).toEqual([[], []])
})

test.each([
  ["a header cut short", screenFrame("").subarray(0, FRAME_HEADER_BYTES - 1)],
  ["an offset past a safe integer", screenFrame(SCREEN, FRAME_NUMBER, FRAME_TAG, BigInt(Number.MAX_SAFE_INTEGER) + 1n)],
  ["output", output(LIVE)],
  ["a replay's control frame", control(REPLAY_ALL, false)],
])("a sync socket that sends %s closes, and backs off", async (_, frame) => {
  const { shown, opened, timers, settled } = rig(undefined, false, undefined, false, "sync")
  await settled()

  opened[0]!.events.frame(frame)

  expect(opened[0]!.closed).toBe(true)
  expect(timers.map((timer) => timer.ms)).toEqual([RETRY_FIRST_MS])
  expect(shown).toEqual([])
})

test("an echo ack on a sync socket reaches the screen as a mark after the frame before it", async () => {
  const { screen, handed } = markingScreen()
  const { link, opened, settled } = rig(undefined, false, screen, false, "sync")
  await settled()

  link.input(TYPED)
  opened[0]!.events.frame(screenFrame(TYPED))
  opened[0]!.events.frame(notice({ echoAck: FIRST_INPUT }))

  expect(handed).toEqual([{ kind: "answering" }, TYPED, { kind: "live" }, { kind: "echoed", seq: FIRST_INPUT }])
})

test("a switch to sync closes the socket and connects one that asks for sync from what the screen shows", async () => {
  const { link, opened, modes, settled } = await live()
  opened[0]!.events.frame(output(LIVE))

  link.setMode("sync")
  await settled()

  expect(opened[0]!.closed).toBe(true)
  expect(opened.map((socket) => [socket.mode, socket.cursor])).toEqual([
    [RAW_MODE, REPLAY_ALL],
    [SYNC_MODE, LIVE.length],
  ])
  expect(modes).toEqual([RAW_MODE, SYNC_MODE])
})

test("a switch before the first ticket came opens one socket, in the new mode", async () => {
  const { link, opened, settled } = rig()

  link.setMode("sync")
  await settled()

  expect(opened.map((socket) => socket.mode)).toEqual([SYNC_MODE])
})

test("an adaptive link switches to sync once the round trip stayed slow long enough", async () => {
  const { opened, clock, settled } = rig(undefined, false, undefined, false, "adaptive")
  await settled()
  opened[0]!.events.frame(control(REPLAY_ALL, false))

  for (const at of [SLOW_RTT_MS, SLOW_RTT_MS + SLOW_FOR_MS]) {
    clock.now = at
    opened[0]!.events.frame(notice({ pong: at - SLOW_RTT_MS }))
  }
  await settled()

  expect(opened.map((socket) => socket.mode)).toEqual([RAW_MODE, SYNC_MODE])
})

test("an adaptive link that fell behind reconnects in sync at once, with one more ticket", async () => {
  let tickets = 0
  const { opened, timers, settled } = rig(async () => {
    tickets++
    return TICKET
  }, false, undefined, false, "adaptive")
  await settled()
  opened[0]!.events.frame(control(REPLAY_ALL, false))

  opened[0]!.events.closed(FELL_BEHIND_CLOSE)
  await settled()

  expect(tickets).toBe(2)
  expect(timers.map((timer) => timer.ms)).toEqual([PING_SEEN_MS])
  expect(opened.map((socket) => socket.mode)).toEqual([RAW_MODE, SYNC_MODE])
})

test("an adaptive link switches to sync once its backlog built past the low watermark twice", async () => {
  const backlog = "x".repeat(LOW_WATERMARK + 1)
  const { opened, settled, draw } = rig(undefined, true, undefined, false, "adaptive")
  await settled()
  opened[0]!.events.frame(control(REPLAY_ALL, false))

  opened[0]!.events.frame(output(backlog))
  await draw()
  const afterOne = opened.length
  opened[0]!.events.frame(output(backlog))
  await draw()

  expect(afterOne).toBe(1)
  expect(opened.map((socket) => socket.mode)).toEqual([RAW_MODE, SYNC_MODE])
})

test.each([
  ["an adaptive link whose screen fell past the high watermark reconnects in sync", "adaptive", [RAW_MODE, SYNC_MODE]],
  ["a raw link whose screen fell past the high watermark reconnects raw", "raw", [RAW_MODE, RAW_MODE]],
] as const)("%s once the screen drew down to the low watermark", async (_, setting, modes) => {
  const { opened, settled, draw } = rig(undefined, true, undefined, false, setting)
  await settled()
  flood(opened[0]!, FRAMES_PAST_HIGH + 2)
  const whileBehind = opened.length

  await draw(FRAMES_TO_LOW)

  expect(whileBehind).toBe(1)
  expect(opened[0]!.closed).toBe(true)
  expect(opened.map((socket) => socket.mode)).toEqual([...modes])
})
