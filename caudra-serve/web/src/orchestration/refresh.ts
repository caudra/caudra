import { errorMessage } from "@/lib/error-message"
import {
  TRANSCRIPT_PAGE_MESSAGES,
  type TranscriptPage,
  type TranscriptPosition,
  type TranscriptSaved
} from "@/orchestration/model"

const MISSING_PAGING = "The server omitted transcript paging details. Update Caudra on the server."

export type TailPage = TranscriptPage & { prevCursor: number | null; total: number }
export type TranscriptWindow = { pages: TailPage[]; total: number; invocationId: string }

export function transcriptStart(page: TailPage) {
  return page.prevCursor === null ? 0 : page.prevCursor + TRANSCRIPT_PAGE_MESSAGES
}

function tailPage(page: TranscriptPage): TailPage {
  if (page.prevCursor === undefined || page.total === undefined) throw new Error(MISSING_PAGING)
  return { ...page, prevCursor: page.prevCursor, total: page.total }
}

export function coalescedRead<T>(
  load: () => Promise<T>,
  publish: (value: T | null, error: string | null) => void
) {
  let running = false
  let dirty = false
  let disposed = false
  return {
    async refresh() {
      dirty = true
      if (running || disposed) return
      running = true
      while (dirty && !disposed) {
        dirty = false
        try {
          const value = await load()
          if (!disposed) publish(value, null)
        } catch (error) {
          if (!disposed) publish(null, errorMessage(error))
        }
      }
      running = false
    },
    dispose() {
      disposed = true
    }
  }
}

export function transcriptReader(
  taskId: string,
  invocationId: string,
  read: (position: TranscriptPosition) => Promise<TranscriptPage>,
  publish: (value: TranscriptWindow | null, error: string | null) => void
) {
  let window: TranscriptWindow | null = null
  let messages = 0
  let tailRequested = false
  let earlierRequested = false
  let disposed = false
  const load = async (position: TranscriptPosition) => tailPage(await read(position))
  const latest = async (): Promise<TranscriptWindow> => {
    const page = await load("end")
    return { pages: [page], total: page.total, invocationId: page.invocationId }
  }
  const queue = coalescedRead(async () => {
    if (tailRequested || !window || messages > window.total) {
      tailRequested = false
      const next = await latest()
      if (window?.invocationId === next.invocationId) {
        const start = transcriptStart(next.pages[0])
        const pages = window.pages.filter((page) => transcriptStart(page) < start)
        for (
          let cursor =
            Math.floor(window.total / TRANSCRIPT_PAGE_MESSAGES) * TRANSCRIPT_PAGE_MESSAGES;
          cursor < start && !disposed;
          cursor += TRANSCRIPT_PAGE_MESSAGES
        ) {
          const page = await load(cursor)
          if (page.invocationId !== next.invocationId) {
            window = await latest()
            return window
          }
          const index = pages.findIndex((entry) => transcriptStart(entry) === cursor)
          if (index < 0) pages.push(page)
          else pages[index] = page
        }
        next.pages.unshift(...pages)
      } else if (window) messages = 0
      window = next
    }
    if (earlierRequested && !disposed) {
      earlierRequested = false
      const cursor = window.pages[0].prevCursor
      if (cursor !== null) {
        const page = await load(cursor)
        window =
          page.invocationId === window.invocationId
            ? { ...window, pages: [page, ...window.pages] }
            : await latest()
      }
    }
    return window
  }, publish)
  return {
    refresh() {
      tailRequested = true
      return queue.refresh()
    },
    saved(saved: TranscriptSaved) {
      if (saved.taskId !== taskId || saved.invocationId !== (window?.invocationId ?? invocationId))
        return
      messages = Math.max(messages, saved.messages)
      if (!window || messages > window.total) return queue.refresh()
    },
    earlier() {
      earlierRequested = true
      return queue.refresh()
    },
    dispose() {
      disposed = true
      queue.dispose()
    }
  }
}
