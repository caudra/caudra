import { expect, test } from "bun:test"

import { bodyWithin, Refused, signedIn } from "@/lib/api"

const CONFLICT = 409
const CONFLICT_TEXT = "Conflict"
const MESSAGE = "worktree app has 1 terminal open in it. Close it first"
const BLOCKED = { error: `${MESSAGE}\n`, blockers: [{ kind: "terminal", id: 3 }] }
const REFUSAL_BYTES = 4 * 1024
const CHUNK_BYTES = 1024
const CHUNKS = 64
const LETTER = 0x78
const STOPPED = "The read stopped."

async function refusal(response: Response, refusalBytes?: number): Promise<Refused> {
  const send = signedIn(async () => response, { getItem: () => null, setItem: () => undefined, removeItem: () => undefined }, refusalBytes)
  return (await send("/api/n/self/worktrees/app", { method: "DELETE" }).catch((error: unknown) => error)) as Refused
}

/** A body of `CHUNKS` chunks, and how many of them a reader took before it stopped. */
function longBody() {
  const taken = { chunks: 0, stopped: false }
  const body = new ReadableStream<Uint8Array>({
    pull(controller) {
      if (taken.chunks === CHUNKS) return controller.close()
      taken.chunks++
      controller.enqueue(new Uint8Array(CHUNK_BYTES).fill(LETTER))
    },
    cancel() {
      taken.stopped = true
    }
  })
  return { body, taken }
}

test("a refusal answered as JSON gives its error as the message and keeps the rest", async () => {
  const refused = await refusal(Response.json(BLOCKED, { status: CONFLICT }))

  expect(refused).toBeInstanceOf(Refused)
  expect(refused.message).toBe(MESSAGE)
  expect(refused.status).toBe(CONFLICT)
  expect(refused.details).toEqual(BLOCKED)
})

test.each([
  ["text", new Response(`${MESSAGE}\n`, { status: CONFLICT }), MESSAGE],
  ["JSON with no error", Response.json({ blockers: [] }, { status: CONFLICT }), JSON.stringify({ blockers: [] })],
  ["empty", new Response(null, { status: CONFLICT, statusText: CONFLICT_TEXT }), `${CONFLICT} ${CONFLICT_TEXT}`],
])("a refusal answered as %s keeps today's message and no details", async (_, response, message) => {
  const refused = await refusal(response)

  expect(refused.message).toBe(message)
  expect(refused.details).toBeUndefined()
})

test("a refusal within the bytes its sender reads says what it said", async () => {
  expect((await refusal(new Response(`${MESSAGE}\n`, { status: CONFLICT }), REFUSAL_BYTES)).message).toBe(MESSAGE)
  expect(await refusal(Response.json(BLOCKED, { status: CONFLICT }), REFUSAL_BYTES)).toMatchObject({ message: MESSAGE, details: BLOCKED })
})

test("a refusal past the bytes its sender reads gives only its status, and its body is read no further", async () => {
  const { body, taken } = longBody()
  const refused = await refusal(new Response(body, { status: CONFLICT, statusText: CONFLICT_TEXT }), REFUSAL_BYTES)

  expect(refused.message).toBe(`${CONFLICT} ${CONFLICT_TEXT}`)
  expect(taken.stopped).toBe(true)
  expect(taken.chunks).toBeLessThan(CHUNKS)
})

test("a body whose stream fails mid-read rejects its reader alone, and leaves no rejection unhandled", async () => {
  const unhandled: unknown[] = []
  const record = (reason: unknown) => unhandled.push(reason)
  process.on("unhandledRejection", record)
  try {
    const body = new ReadableStream<Uint8Array>({
      start(controller) {
        controller.enqueue(new Uint8Array(CHUNK_BYTES).fill(LETTER))
      },
      pull(controller) {
        controller.error(new Error(STOPPED))
      }
    })

    await expect(bodyWithin(new Response(body), CHUNK_BYTES * CHUNKS)).rejects.toThrow(STOPPED)
    await new Promise((resolve) => setTimeout(resolve, 0))

    expect(unhandled).toEqual([])
  } finally {
    process.off("unhandledRejection", record)
  }
})
