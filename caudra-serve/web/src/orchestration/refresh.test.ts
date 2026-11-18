import { expect, mock, test } from "bun:test"
import { readFileSync } from "node:fs"
import {
  taskTranscriptResultSchema,
  taskTranscriptSavedSchema,
  taskTranscriptSchema
} from "@/sessions/meta"
import {
  coalescedRead,
  transcriptReader,
  transcriptStart,
  type TailPage,
  type TranscriptWindow
} from "./refresh"
import { TRANSCRIPT_PAGE_MESSAGES, type TranscriptPage, type TranscriptPosition } from "@/orchestration/model"

const fixture = (name: string) =>
  JSON.parse(
    readFileSync(new URL(`../sessions/fixtures/acp/${name}.json`, import.meta.url), "utf8")
  )
const transcript = taskTranscriptResultSchema.parse(fixture("task-transcript-result"))
const saved = taskTranscriptSavedSchema.parse(fixture("task-transcript-saved")).event
const end = taskTranscriptSchema.parse(fixture("task-transcript-end"))
const REFUSAL = "Session closed"

const tailCursor = (total: number) =>
  Math.floor(Math.max(0, total - 1) / TRANSCRIPT_PAGE_MESSAGES) * TRANSCRIPT_PAGE_MESSAGES

function pageAt(
  total: number,
  position: TranscriptPosition = "end",
  invocationId = transcript.invocationId
): TailPage {
  const cursor = position === "end" ? tailCursor(total) : position
  const next = cursor + TRANSCRIPT_PAGE_MESSAGES
  return {
    ...transcript,
    invocationId,
    total,
    prevCursor: cursor === 0 ? null : Math.max(0, cursor - TRANSCRIPT_PAGE_MESSAGES),
    nextCursor: next < total ? next : null
  }
}

test("a burst refreshes once after the pending read, never concurrently", async () => {
  const replies = [Promise.withResolvers<number>(), Promise.withResolvers<number>()]
  const received: unknown[] = []
  let calls = 0
  const queue = coalescedRead(
    () => replies[calls++].promise,
    (value, error) => received.push([value, error])
  )
  const complete = queue.refresh()
  void queue.refresh()
  void queue.refresh()
  expect(calls).toBe(1)
  replies[0].resolve(1)
  await replies[0].promise
  expect(calls).toBe(2)
  replies[1].resolve(2)
  await complete
  expect(received).toEqual([
    [1, null],
    [2, null]
  ])
})

test("a closed or switched panel ignores an old response", async () => {
  const reply = Promise.withResolvers<number>()
  const received: unknown[] = []
  const queue = coalescedRead(
    () => reply.promise,
    (value) => received.push(value)
  )
  const complete = queue.refresh()
  queue.dispose()
  reply.resolve(1)
  await complete
  await queue.refresh()
  expect(received).toEqual([])
})

test("a refusal is visible and a later explicit refresh can recover", async () => {
  let fail = true
  const received: unknown[] = []
  const queue = coalescedRead(
    async () => {
      if (fail) throw new Error(REFUSAL)
      return 2
    },
    (value, error) => received.push([value, error])
  )
  await queue.refresh()
  fail = false
  await queue.refresh()
  expect(received).toEqual([
    [null, REFUSAL],
    [2, null]
  ])
})

test.each([0, 1, 49, 50, 51, 100, 101, 150, 151])(
  "tail at total %i walks prevCursor in pages of fifty",
  async (total) => {
    const read = mock(async (position: TranscriptPosition) => pageAt(total, position))
    let window: TranscriptWindow | null = null
    const reader = transcriptReader(transcript.taskId, transcript.invocationId, read, (value) => {
      window = value
    })
    await reader.refresh()
    expect(read.mock.calls[0]).toEqual([end.from!])
    const starts = Array.from(
      { length: tailCursor(total) / TRANSCRIPT_PAGE_MESSAGES + 1 },
      (_, index) => index * TRANSCRIPT_PAGE_MESSAGES
    )
    for (const cursor of starts.slice(0, -1).reverse()) {
      await reader.earlier()
      expect(read.mock.calls.at(-1)).toEqual([cursor])
    }
    const result = window as TranscriptWindow | null
    expect(result?.total).toBe(total)
    expect(result?.pages.map(transcriptStart)).toEqual(starts)
    const calls = read.mock.calls.length
    await reader.earlier()
    expect(read.mock.calls).toHaveLength(calls)
  }
)

test("only saves for this task and invocation that exceed held messages re-read the tail", async () => {
  const read = mock(async () => pageAt(2))
  const reader = transcriptReader(transcript.taskId, transcript.invocationId, read, () => undefined)
  await reader.refresh()
  await reader.saved(saved)
  await reader.saved({ ...saved, messages: 1 })
  await reader.saved({ ...saved, taskId: "other-task", messages: 3 })
  await reader.saved({ ...saved, invocationId: "other-invocation", messages: 3 })
  expect(read.mock.calls).toHaveLength(1)
  await reader.saved({ ...saved, messages: 3 })
  expect(read.mock.calls).toHaveLength(2)
})

test.each([3, 4])(
  "a burst during a read coalesces and skips a redundant read if it already holds %i messages",
  async (total) => {
    const pending = Promise.withResolvers<TranscriptPage>()
    const read = mock<(position: TranscriptPosition) => Promise<TranscriptPage>>()
      .mockResolvedValueOnce(pageAt(2))
      .mockImplementationOnce(() => pending.promise)
      .mockResolvedValue(pageAt(4))
    const reader = transcriptReader(
      transcript.taskId,
      transcript.invocationId,
      read,
      () => undefined
    )
    await reader.refresh()
    const complete = reader.saved({ ...saved, messages: 3 })
    void reader.saved({ ...saved, messages: 4 })
    void reader.saved({ ...saved, messages: 4 })
    expect(read.mock.calls).toHaveLength(2)
    pending.resolve(pageAt(total))
    await complete
    expect(read.mock.calls).toHaveLength(total === 4 ? 2 : 3)
  }
)

test("crossing a tail boundary completes the former partial page without dropping loaded history", async () => {
  let total = 99
  let window: TranscriptWindow | null = null
  const read = mock(async (position: TranscriptPosition) => pageAt(total, position))
  const reader = transcriptReader(transcript.taskId, transcript.invocationId, read, (value) => {
    window = value
  })
  await reader.refresh()
  await reader.earlier()
  total = 151
  await reader.saved({ ...saved, messages: total })
  expect(read.mock.calls.map(([position]) => position)).toEqual(["end", 0, "end", 50, 100])
  const result = window as TranscriptWindow | null
  expect(result?.pages.map(transcriptStart)).toEqual([0, 50, 100, 150])
  expect(result?.total).toBe(total)
  expect(result?.pages[1].nextCursor).toBe(100)
})

test("a replacement discovered while loading earlier resets to its tail", async () => {
  const read = mock<(position: TranscriptPosition) => Promise<TranscriptPage>>()
    .mockResolvedValueOnce(pageAt(101))
    .mockResolvedValueOnce(pageAt(80, 50, "replacement"))
    .mockResolvedValue(pageAt(80, "end", "replacement"))
  let window: TranscriptWindow | null = null
  const reader = transcriptReader(transcript.taskId, transcript.invocationId, read, (value) => {
    window = value
  })
  await reader.refresh()
  await reader.earlier()
  const result = window as TranscriptWindow | null
  expect(read.mock.calls).toEqual([["end"], [50], ["end"]])
  expect(result?.invocationId).toBe("replacement")
  expect(result?.pages.map(transcriptStart)).toEqual([50])
  await reader.saved({ ...saved, messages: 200 })
  expect(read.mock.calls).toHaveLength(3)
})

test("closing a transcript suppresses an in-flight save read and any queued work", async () => {
  const pending = Promise.withResolvers<TranscriptPage>()
  const read = mock(() => pending.promise)
  const publish = mock()
  const reader = transcriptReader(transcript.taskId, transcript.invocationId, read, publish)
  const complete = reader.refresh()
  void reader.saved({ ...saved, messages: 3 })
  reader.dispose()
  pending.resolve(pageAt(2))
  await complete
  expect(publish).not.toHaveBeenCalled()
  expect(read.mock.calls).toHaveLength(1)
})
