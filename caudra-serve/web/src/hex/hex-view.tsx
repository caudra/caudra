import { useEffect, useEffectEvent, useId, useMemo, useRef, useState, type KeyboardEvent } from "react"
import { useVirtualizer } from "@tanstack/react-virtual"
import { copyText, counted } from "#web/lib/clipboard"
import { Inspector } from "./inspector"
import { CHUNK_SIZE, COPY_LIMIT, COPY_TOO_LARGE, INVALID_OFFSET, chunksFor, clampOffset, encodeSelection, formatByte, formatOffset, parseOffset, printable, type CopyFormat } from "./model"
import { ChunkCache, readSelection, type HexSource } from "./source"

export const HEX_LABEL = "Hex viewer"
export const EMPTY_FILE = "This file is empty."
export const GO_TO_OFFSET = "Go to offset"
export const GO = "Go"
export const COPY_HEX = "Copy hex"
export const COPY_TEXT = "Copy text"
export const COPY_BASE64 = "Copy base64"
/** What the status says after copying `length` bytes, never the bytes themselves. */
export const copiedBytes = (length: number) => `Copied ${counted(length, "byte", "bytes")}.`
export const COPY_FAILED = "Could not copy the selection."
export const LOAD_FAILED = "Could not load file bytes."
const ROW_HEIGHT = 28
const TOUCH_ROW_HEIGHT = 44
const WIDE_WIDTH = 720
const OVERSCAN = 6
const CONTROL = "min-h-8 rounded border bg-background px-2 pointer-coarse:min-h-11 disabled:opacity-50"
const COPY_ACTIONS = [["hex", COPY_HEX], ["text", COPY_TEXT], ["base64", COPY_BASE64]] as const

export type HexViewProps = {
  source: HexSource
  jumpTo?: { offset: number; nonce: number }
  label?: string
  className?: string
}

export function HexView({ source, jumpTo, label = HEX_LABEL, className = "" }: HexViewProps) {
  const grid = useRef<HTMLDivElement>(null)
  const copyRequest = useRef<AbortController | null>(null)
  const drag = useRef<{ anchor: number; moved: boolean } | null>(null)
  const id = useId()
  const cache = useMemo(() => new ChunkCache(source), [source])
  const [, redraw] = useState(0)
  const [columns, setColumns] = useState(16)
  const [rowHeight, setRowHeight] = useState(ROW_HEIGHT)
  const [selection, setSelection] = useState({ anchor: 0, cursor: 0 })
  const [input, setInput] = useState("")
  const [inputError, setInputError] = useState(false)
  const [message, setMessage] = useState("")
  const [loadError, setLoadError] = useState("")
  const [copying, setCopying] = useState(false)
  const cursor = clampOffset(selection.cursor, source.size)
  const anchor = clampOffset(selection.anchor, source.size)
  const start = Math.min(cursor, anchor)
  const end = Math.max(cursor, anchor)
  const length = source.size ? end - start + 1 : 0
  const rowCount = Math.ceil(source.size / columns)
  const virtualizer = useVirtualizer({ count: rowCount, getScrollElement: () => grid.current, estimateSize: () => rowHeight, overscan: OVERSCAN })
  const rows = virtualizer.getVirtualItems()
  const first = rows[0]?.index ?? 0
  const last = rows.at(-1)?.index ?? 0
  const cursorChunk = Math.floor(cursor / CHUNK_SIZE)
  const cursorEndChunk = Math.floor(Math.min(Math.max(0, source.size - 1), cursor + 7) / CHUNK_SIZE)

  useEffect(() => {
    setSelection({ anchor: 0, cursor: 0 })
    setMessage("")
    setCopying(false)
    drag.current = null
    virtualizer.scrollToOffset(0)
    return () => { cache.dispose(); copyRequest.current?.abort() }
  }, [cache, virtualizer])

  useEffect(() => {
    const element = grid.current
    if (!element) return
    const resize = () => setColumns(element.clientWidth < WIDE_WIDTH ? 8 : 16)
    resize()
    const observer = new ResizeObserver(resize)
    observer.observe(element)
    const coarse = matchMedia("(pointer: coarse)")
    const pointer = () => setRowHeight(coarse.matches ? TOUCH_ROW_HEIGHT : ROW_HEIGHT)
    pointer()
    coarse.addEventListener("change", pointer)
    return () => { observer.disconnect(); coarse.removeEventListener("change", pointer) }
  }, [])

  useEffect(() => { virtualizer.measure() }, [virtualizer, rowHeight])

  useEffect(() => {
    let active = true
    const indices = new Set([...chunksFor(first * columns, (last - first + 1) * columns, source.size), ...chunksFor(cursorChunk * CHUNK_SIZE, (cursorEndChunk - cursorChunk + 1) * CHUNK_SIZE, source.size)])
    cache.retain(indices)
    setLoadError("")
    for (const index of indices) void cache.load(index).then(() => {
      if (active) redraw(value => value + 1)
    }, error => {
      if (active && error?.name !== "AbortError") setLoadError(LOAD_FAILED)
    })
    return () => { active = false }
  }, [cache, first, last, columns, cursorChunk, cursorEndChunk, source.size])

  const revealCursor = useEffectEvent(() => {
    if (source.size) virtualizer.scrollToIndex(Math.floor(cursor / columns), { align: "auto" })
  })
  useEffect(() => { revealCursor() }, [columns, rowHeight])

  const applyJump = useEffectEvent((offset: number) => select(offset, false, true))
  useEffect(() => {
    if (jumpTo && source.size) applyJump(jumpTo.offset)
  }, [jumpTo?.offset, jumpTo?.nonce, source])

  function select(offset: number, extend = false, reveal = false) {
    const next = clampOffset(offset, source.size)
    setSelection(previous => ({ anchor: extend ? previous.anchor : next, cursor: next }))
    if (reveal) virtualizer.scrollToIndex(Math.floor(next / columns), { align: "auto" })
  }

  async function copy(format: CopyFormat) {
    if (!length || copying) return
    if (length > COPY_LIMIT) { setMessage(COPY_TOO_LARGE); return }
    copyRequest.current?.abort()
    const controller = new AbortController()
    copyRequest.current = controller
    setCopying(true)
    setMessage("")
    try {
      const bytes = await readSelection(source, start, length, controller.signal)
      controller.signal.throwIfAborted()
      await copyText(encodeSelection(bytes, format))
      if (!controller.signal.aborted) setMessage(copiedBytes(length))
    } catch {
      if (!controller.signal.aborted) setMessage(COPY_FAILED)
    } finally {
      if (!controller.signal.aborted) setCopying(false)
    }
  }

  function keyDown(event: KeyboardEvent<HTMLDivElement>) {
    const mod = event.ctrlKey || event.metaKey
    if (mod && event.key.toLowerCase() === "c") { event.preventDefault(); void copy("hex"); return }
    if (!source.size || event.altKey) return
    const page = Math.max(1, Math.floor((grid.current?.clientHeight ?? rowHeight) / rowHeight)) * columns
    const moves: Record<string, number> = {
      ArrowLeft: cursor - 1, ArrowRight: cursor + 1, ArrowUp: cursor - columns, ArrowDown: cursor + columns,
      PageUp: cursor - page, PageDown: cursor + page,
      Home: mod ? 0 : Math.floor(cursor / columns) * columns,
      End: mod ? source.size - 1 : Math.floor(cursor / columns) * columns + columns - 1
    }
    const next = moves[event.key]
    if (next === undefined) return
    event.preventDefault()
    select(next, event.shiftKey, true)
  }

  function cell(offset: number, ascii: boolean) {
    const byte = cache.peek(offset)
    const selected = offset >= start && offset <= end
    return <span key={offset} id={!ascii ? `${id}-byte-${offset}` : undefined} role="gridcell" aria-selected={selected} aria-colindex={(offset % columns) + (ascii ? columns : 0) + 1}
      aria-label={`${formatOffset(offset, source.size)}: ${byte === undefined ? "Loading" : formatByte(byte)}`}
      data-offset={offset} data-column={ascii ? "ascii" : "hex"} data-cursor={offset === cursor || undefined}
      className={`inline-flex shrink-0 items-center justify-center ${ascii ? "w-[1ch]" : "w-[3ch]"} ${!ascii && offset % columns === 8 ? "ml-[1ch]" : ""} ${selected ? "bg-accent text-accent-foreground" : ""} ${offset === cursor ? "outline outline-1 -outline-offset-1 outline-ring" : ""}`}
      onPointerDown={event => {
        if (event.button !== 0) return
        grid.current?.focus({ preventScroll: true })
        drag.current = { anchor: event.shiftKey ? anchor : offset, moved: false }
        select(offset, event.shiftKey)
        if (event.pointerType === "mouse") event.preventDefault()
      }}
      onPointerEnter={event => {
        if (!drag.current || !(event.buttons & 1)) return
        drag.current.moved = true
        setSelection({ anchor: drag.current.anchor, cursor: offset })
      }}
      onClick={event => {
        if (!drag.current?.moved) select(offset, event.shiftKey)
        drag.current = null
        grid.current?.focus({ preventScroll: true })
      }}>{byte === undefined ? (ascii ? "·" : "··") : ascii ? printable(byte) : formatByte(byte)}</span>
  }

  return <section className={`flex min-h-0 flex-col bg-background text-foreground ${className}`}>
    <form className="flex flex-wrap items-center gap-2 border-b p-2 text-xs" onSubmit={event => {
      event.preventDefault()
      const offset = parseOffset(input, source.size)
      setInputError(offset === null)
      if (offset !== null) { select(offset, false, true); grid.current?.focus() }
    }}>
      <label htmlFor={`${id}-offset`}>{GO_TO_OFFSET}</label>
      <input id={`${id}-offset`} value={input} onChange={event => { setInput(event.target.value); setInputError(false) }} aria-invalid={inputError} aria-describedby={inputError ? `${id}-error` : undefined} className={`${CONTROL} w-28 font-mono`} autoComplete="off" spellCheck={false} />
      <button type="submit" disabled={!source.size} className={CONTROL}>{GO}</button>
      {COPY_ACTIONS.map(([format, title]) => <button key={format} type="button" disabled={!length || copying} className={CONTROL} onClick={() => { void copy(format) }}>{title}</button>)}
      {inputError && <span id={`${id}-error`} role="alert" className="w-full text-destructive">{INVALID_OFFSET}</span>}
    </form>
    <div ref={grid} role="grid" aria-label={label} aria-rowcount={rowCount} aria-colcount={columns * 2} aria-multiselectable aria-readonly
      aria-activedescendant={rows.some(row => row.index === Math.floor(cursor / columns)) && source.size ? `${id}-byte-${cursor}` : undefined}
      tabIndex={0} onKeyDown={keyDown} onPointerCancel={() => { drag.current = null }} onBlur={() => { drag.current = null }}
      className="relative min-h-32 flex-1 select-none overflow-auto overscroll-x-contain font-mono text-xs tabular-nums outline-none focus-visible:ring-1 focus-visible:ring-ring">
      {!source.size ? <p className="p-4 text-muted-foreground">{EMPTY_FILE}</p> : <div style={{ height: virtualizer.getTotalSize(), minWidth: "max-content" }}>
        {rows.map(row => {
          const offset = row.index * columns
          const offsets = Array.from({ length: Math.min(columns, source.size - offset) }, (_, index) => offset + index)
          return <div key={row.index} role="row" aria-rowindex={row.index + 1} className="absolute left-0 top-0 flex items-stretch gap-[2ch] px-2" style={{ height: rowHeight, transform: `translateY(${row.start}px)` }}>
            <span aria-hidden className="inline-flex items-center text-muted-foreground">{formatOffset(offset, source.size)}</span>
            <span role="presentation" className="flex" style={{ width: `${columns * 3 + (columns > 8 ? 1 : 0)}ch` }}>{offsets.map(offset => cell(offset, false))}</span>
            <span role="presentation" className="flex">{offsets.map(offset => cell(offset, true))}</span>
          </div>
        })}
      </div>}
    </div>
    <div role="status" className="flex flex-wrap gap-x-3 border-t px-2 py-1 text-xs tabular-nums text-muted-foreground">
      <span>Offset {source.size ? `0x${formatOffset(cursor, source.size)} (${cursor})` : "—"}</span><span>{length} bytes selected</span>{message && <span>{message}</span>}
    </div>
    {loadError && <p role="alert" className="px-2 text-xs text-destructive">{loadError}</p>}
    <Inspector bytes={cache.slice(cursor, 8)} />
  </section>
}
