import { expect, test } from "bun:test"

import { FIRST_INPUT, InputQueue, MAX_INPUT_BODY, MAX_PENDING_INPUT, PENDING_INPUT_TTL_MS } from "@/terminal/inputs"

const encoder = new TextEncoder()
const TYPED_AT = 0
const SENT = true
const UNSENT = false

function bytes(length: number): Uint8Array<ArrayBuffer> {
  return new Uint8Array(length)
}

function seqs(queue: InputQueue): number[] {
  return queue.pending.map((input) => input.seq)
}

test("inputs count on from the first, a frame each, and an ack drops all up to it", () => {
  const queue = new InputQueue()
  queue.take(encoder.encode("a"), TYPED_AT, SENT)
  queue.take(bytes(MAX_INPUT_BODY + 1), TYPED_AT, SENT)

  queue.acked(FIRST_INPUT + 1)

  expect(seqs(queue)).toEqual([FIRST_INPUT + 2])
  expect(queue.first).toBe(FIRST_INPUT + 2)
})

test("an empty queue's first input is the next it numbers", () => {
  const queue = new InputQueue()
  queue.take(encoder.encode("a"), TYPED_AT, SENT)

  queue.acked(FIRST_INPUT)

  expect(queue.first).toBe(FIRST_INPUT + 1)
})

test("sent input past the cap drops the oldest, so what is kept still counts on", () => {
  const queue = new InputQueue()
  queue.take(bytes(MAX_PENDING_INPUT / 2), TYPED_AT, SENT)
  queue.take(bytes(MAX_PENDING_INPUT / 2), TYPED_AT, SENT)

  queue.take(bytes(1), TYPED_AT, SENT)

  expect(seqs(queue)).toEqual([FIRST_INPUT + 1, FIRST_INPUT + 2])
})

test("unsent input past the cap is refused whole and takes no number", () => {
  const queue = new InputQueue()
  queue.take(bytes(MAX_PENDING_INPUT - 1), TYPED_AT, UNSENT)

  const refused = queue.take(bytes(2), TYPED_AT, UNSENT)
  queue.take(bytes(1), TYPED_AT, SENT)

  expect(refused).toBeNull()
  expect(seqs(queue)).toEqual([FIRST_INPUT, FIRST_INPUT + 1])
})

test.each([
  ["never went out", UNSENT, true],
  ["went out unacknowledged", SENT, false],
])("input past its time that %s is dropped, and said only then", (_, sent, said) => {
  const queue = new InputQueue()
  queue.take(bytes(1), TYPED_AT, sent)
  queue.take(bytes(1), TYPED_AT + PENDING_INPUT_TTL_MS, sent)

  const unsent = queue.expire(TYPED_AT + PENDING_INPUT_TTL_MS + 1)

  expect(unsent).toBe(said)
  expect(seqs(queue)).toEqual([FIRST_INPUT + 1])
})
