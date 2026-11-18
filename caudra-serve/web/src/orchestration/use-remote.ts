import { useEffect, useRef, useState } from "react"
import { coalescedRead, transcriptReader, type TranscriptWindow } from "./refresh"
import type { TranscriptPage, TranscriptPosition, TranscriptSaved } from "@/orchestration/model"

export function useRemote<T>(load: () => Promise<T>, revision: number | string) {
  const [result, setResult] = useState<{
    source: typeof load
    data: T | null
    error: string | null
  } | null>(null)
  const queue = useRef<ReturnType<typeof coalescedRead<T>> | null>(null)
  useEffect(() => {
    const current = coalescedRead(load, (data, error) =>
      setResult((previous) => ({
        source: load,
        data: data ?? (previous?.source === load ? previous.data : null),
        error
      }))
    )
    queue.current = current
    return () => {
      current.dispose()
      queue.current = null
    }
  }, [load])
  useEffect(() => {
    void queue.current?.refresh()
  }, [load, revision])
  return {
    data: result?.source === load ? result.data : null,
    error: result?.source === load ? result.error : null,
    refresh: () => {
      void queue.current?.refresh()
    }
  }
}

export function useTailTranscript(
  taskId: string,
  invocationId: string,
  read: (position: TranscriptPosition) => Promise<TranscriptPage>,
  saved: TranscriptSaved | undefined,
  terminal: boolean,
  beforePublish: () => void
) {
  const [result, setResult] = useState<{
    data: TranscriptWindow | null
    error: string | null
    loadingEarlier: boolean
  }>({ data: null, error: null, loadingEarlier: false })
  const reader = useRef<ReturnType<typeof transcriptReader> | null>(null)
  const wasTerminal = useRef(terminal)
  useEffect(() => {
    const current = transcriptReader(taskId, invocationId, read, (data, error) => {
      beforePublish()
      setResult((previous) => ({ data: data ?? previous.data, error, loadingEarlier: false }))
    })
    reader.current = current
    void current.refresh()
    return () => {
      current.dispose()
      reader.current = null
    }
  }, [taskId, invocationId, read, beforePublish])
  useEffect(() => {
    if (saved) void reader.current?.saved(saved)
  }, [saved, read, invocationId])
  useEffect(() => {
    if (terminal && !wasTerminal.current) void reader.current?.refresh()
    wasTerminal.current = terminal
  }, [terminal])
  return {
    ...result,
    refresh: () => void reader.current?.refresh(),
    earlier: () => {
      setResult((previous) => ({ ...previous, loadingEarlier: true }))
      void reader.current?.earlier()
    }
  }
}
