import { LegendList, type LegendListRef } from "@legendapp/list/react"
import { ChevronDownIcon, ChevronUpIcon, XIcon } from "lucide-react"
import { createContext, memo, useCallback, useContext, useEffect, useLayoutEffect, useMemo, useRef, useState, type ReactElement, type ReactNode } from "react"

import { DISMISS } from "@/chat/ask-words"
import { CITE_CONVERSATION } from "#web/chat/cite-source"
import { useDensity } from "#web/chat/density"
import { AT_END_PX, follow, FOLLOWING, JUMP_TO_LATEST, LIST_TOP_PX, SCROLL_INPUT_MS, unseenLabel, type FollowEvent, type FollowState, type ReadingPosition } from "@/chat/follow"
import { FollowOutput, ReleaseOutput } from "#web/chat/follow-output"
import { inCapturedWindow } from "#web/chat/following-window"
import { NearRoot, RecentVisuals } from "#web/chat/near"
import { CALL_UNAVAILABLE, FINDING_CALL, lastRowOf, SHOWING_CALL } from "@/chat/reveal"
import { ConversationRunning } from "@/chat/streaming"
import { EARLIER_FAILED, LOAD_EARLIER, LOADING_EARLIER, TRY_AGAIN } from "@/chat/children/words"
import { CLOSE_FIND, CONVERSATION_TURNS, FIND, matchCount, matchingRows, NEXT_MATCH, PREVIOUS_MATCH, turnLabel, turnStops } from "@/chat/navigation"
import type { TimelineRow } from "@/chat/timeline"
import { copyAsMarkdown, MESSAGE_LIST } from "#web/chat/selection-markdown"
import { TimelineItem } from "#web/chat/timeline-row"
import { openRow } from "@/chat/tools/pins"
import { TranscriptContext, usePicked, useRows, useTranscript, type TranscriptSource } from "@/chat/transcript"
import { lastPrompt } from "@/chat/turns"
import { Notice } from "#web/components/surfaces/notice"
import { Button } from "#web/components/ui/button"
import { Input } from "#web/components/ui/input"
import { dispatchKey, keyContext } from "#web/lib/keybindings"
import { MediaProvider } from "#web/media/context"
import "#web/chat/timeline.css"

const ESTIMATED_ROW_PX = 90
const DRAW_DISTANCE_PX = 400
const RECENT_VISUALS = 6
const MAX_REMEMBERED_SESSIONS = 50
/** How far a finger moves toward earlier rows before the reader has let go of the end. */
const TOUCH_SLOP_PX = 4
/** More rows than one view shows. The list draws every row from a held
 * prompt on and keeps them drawn, so a prompt with more after it is not held. */
const HELD_ROWS_MAX = 64
const TURN_TITLE_CHARS = 200
const EARLIER_KEYS = ["PageUp", "Home", "ArrowUp"]
const LATER_KEYS = ["PageDown", "ArrowDown", " "]
const END_KEY = "End"
const SPACE_CONTROLS = "button, a, input, textarea, select, label, summary, [contenteditable], [role=button], [role=checkbox], [role=switch], [role=tab], [role=option], [role=menuitem], [role=radio], [role=combobox], [role=listbox], [role=slider], [role=tree]"
/** How each session's view was left, to open it there again. */
const remembered = new Map<string, FollowState>()
const rowKey = (row: TimelineRow) => row.key
const rowSize = (row: TimelineRow) => row.size
/** `TurnAnnouncer` announces turns, so the streamed text stays silent. */
const TIMELINE_ROLE = { role: "log", "aria-live": "off" } as const
const CONVERSATION = "Conversation"
/** Padding on the scroller would be room the list never counts, so the room above the first row
 * is a header it counts, and each scroll to a row keeps the same room. */
const LIST_TOP = <div style={{ height: LIST_TOP_PX }} aria-hidden />
const EARLIER_HEADER_PX = LIST_TOP_PX + 40
/** Marks the part of the page a list's Find belongs to, where another list shows beside or over it. */
export const FIND_LANE = "data-find-lane"
const DIALOG = '[role="dialog"], [role="alertdialog"]'
/** The roots of the mounted lists, among which a Find key picks one. */
const finders = new Set<HTMLElement>()
/** How far down the view a row a reveal scrolls to sits, as a share of its height. */
const REVEAL_AT = 0.25
/** How many earlier pages a reveal reads for its rows before it gives up. */
const REVEAL_PAGES = 10
/** The highlight on a revealed row, whose end lets the row go. */
const REVEALED_ANIMATION = "row-revealed"
/** A revealed row's main control: a card's toggle, else the first control it holds. */
const MAIN_CONTROL = ".tool-toggle"
const FOCUSABLE = "button:not([disabled]), a[href], [tabindex]:not([tabindex='-1'])"

/** The row a reveal landed on, until its highlight fades or the reader moves on, and how to let it go. */
const RevealedRow = createContext<{ key: string | null; settle: () => void }>({ key: null, settle: () => undefined })

/** A row of the list. While a reveal landed on it, it is marked, and its main control takes focus without scrolling. */
function RowFrame({ row, index, children }: { row: TimelineRow; index: number; children: ReactNode }) {
  const { key, settle } = useContext(RevealedRow)
  const frame = useRef<HTMLDivElement>(null)
  const revealed = key === row.key
  useEffect(() => {
    if (!revealed) return
    const node = frame.current
    const control = node?.querySelector<HTMLElement>(MAIN_CONTROL) ?? node?.querySelector<HTMLElement>(FOCUSABLE)
    control?.focus({ preventScroll: true })
  }, [revealed])
  return (
    <div
      ref={frame}
      className="timeline-row chat-lane"
      data-row-key={row.key}
      data-row-index={index}
      data-kind={row.kind}
      data-revealed={revealed || undefined}
      onAnimationEnd={(event) => event.animationName === REVEALED_ANIMATION && settle()}
    >
      {children}
    </div>
  )
}

/** The page of rows before the first one shown, which the list reads at its top. */
export interface EarlierPage {
  reading: boolean
  failed: boolean
  read: () => void
}

/** The list Find opens in for a key `target` heard: the one shown in the
 * target's lane, else the one outside any lane, else the first shown. Only
 * lists inside a dialog count while one is open. */
function findOwner(target: EventTarget | null): HTMLElement | null {
  const dialog = document.querySelector(DIALOG) !== null
  const shown = [...finders].filter((root) => root.getClientRects().length > 0 && (!dialog || root.closest(DIALOG) !== null))
  const laneOf = (node: Element | null) => node?.closest(`[${FIND_LANE}]`) ?? null
  const lane = laneOf(target instanceof Element ? target : null)
  return shown.find((root) => laneOf(root) === lane) ?? shown.find((root) => laneOf(root) === null) ?? shown[0] ?? null
}

/** The way to the earlier page at the top of the list: read on as the reader
 * scrolls there, or by this button, which says when a read failed. */
function EarlierTrigger({ earlier }: { earlier: EarlierPage }) {
  return (
    <div className="chat-lane flex flex-wrap items-center justify-center gap-2 text-xs text-muted-foreground" style={{ paddingTop: LIST_TOP_PX }} data-testid="earlier-trigger">
      {earlier.failed && <span role="alert">{EARLIER_FAILED}</span>}
      <Button
        type="button"
        variant="ghost"
        size="sm"
        className="pointer-coarse:min-h-11"
        aria-disabled={earlier.reading}
        data-testid="load-earlier"
        onClick={() => earlier.reading || earlier.read()}
      >
        {earlier.reading ? LOADING_EARLIER : earlier.failed ? TRY_AGAIN : LOAD_EARLIER}
      </Button>
    </div>
  )
}

interface EndIntent {
  top: number
  distance: number
  until: number
  scrollbar: boolean
}

function inNestedScroller(target: EventTarget | null, scroller: HTMLElement | null): boolean {
  for (let node = target instanceof Element ? target : null; node && node !== scroller; node = node.parentElement) {
    if (/^(auto|scroll)$/.test(getComputedStyle(node).overflowY) && node.scrollTop + node.clientHeight < node.scrollHeight - AT_END_PX) return true
  }
  return false
}

/** Where the reader is: the topmost row in view, and how far its top is below
 * the view's. The list recycles its containers, so their order in the
 * document is not the order on screen. */
function readingPosition(scroller: HTMLElement | null | undefined): ReadingPosition | null {
  if (!scroller) return null
  const top = scroller.getBoundingClientRect().top
  let reading: ReadingPosition | null = null
  for (const row of scroller.querySelectorAll<HTMLElement>("[data-row-key]")) {
    const bounds = row.getBoundingClientRect()
    const offset = bounds.top - top
    if (bounds.bottom > top && (reading === null || offset < reading.offset)) reading = { row: row.dataset.rowKey!, offset }
  }
  return reading
}

/** Whether there are earlier rows to scroll to. The offset says nothing of
 * it: by the time a wheel is heard, the browser may have scrolled already. */
function overflows(scroller: HTMLElement | null): boolean {
  return scroller !== null && scroller.scrollHeight > scroller.clientHeight
}

/** Whether the browser scrolls toward earlier rows to show `target`, as it does for whatever takes focus. */
function isAbove(scroller: HTMLElement | null, target: Element): boolean {
  return scroller !== null && scroller !== target && scroller.contains(target) && target.getBoundingClientRect().top < scroller.getBoundingClientRect().top
}

function TurnJump({ id, index, go }: { id: string; index: number; go: () => void }) {
  const title = useTranscript((transcript) => {
    const item = transcript.entities[id]
    return item?.type === "message" ? item.text.slice(0, TURN_TITLE_CHARS) : ""
  })
  return (
    <button
      title={title}
      aria-label={turnLabel(index)}
      className="min-h-6 text-[10px] text-muted-foreground hover:bg-accent pointer-coarse:min-h-11 pointer-coarse:bg-background/80 pointer-coarse:bg-clip-content pointer-coarse:pl-5"
      onClick={go}
    >
      {index + 1}
    </button>
  )
}

/** The conversation as one virtual list. It draws again when a row is added,
 * removed, or reshaped, and when the reader's follow state changes; what a
 * row shows reaches the row itself. */
export const MessageList = memo(function MessageList({
  transcript,
  sessionId = "",
  rootSessionId = sessionId,
  scope = sessionId,
  label = CONVERSATION,
  running = false,
  turnFooter,
  footer,
  reveal,
  expand = false,
  onRevealed,
  earlier = null
}: {
  transcript: TranscriptSource
  sessionId?: string
  /** The saved session whose history and worktree hold this conversation's media, when it is a subagent's. */
  rootSessionId?: string
  /** Where the list keeps its follow state and density, when not with the session's own. */
  scope?: string
  label?: string
  running?: boolean
  /** What shows under the last row of the turn the prompt `messageId` started. */
  turnFooter?: (messageId: string) => ReactNode
  footer?: ReactElement
  /** Items to scroll to, the last one shown, and then to call `onRevealed`.
   * Where none is shown, the list reads up to `REVEAL_PAGES` earlier pages for
   * them, then says the call is unavailable and calls `onRevealed`. */
  reveal?: readonly string[]
  /** Whether the row scrolled to opens. A group always opens, and this opens its items in `reveal` too. */
  expand?: boolean
  onRevealed?: () => void
  /** The page before the first row, where there is one to read. Its rows never count as new. */
  earlier?: EarlierPage | null
}) {
  const rows = useRows(transcript)
  const [recent, setRecent] = useState<string[]>([])
  const retain = useCallback((key: string) => {
    setRecent((keys) => keys.at(-1) === key ? keys : [...keys.filter((k) => k !== key), key].slice(-RECENT_VISUALS))
  }, [])
  const visuals = useMemo(() => ({ keys: recent, retain }), [recent, retain])
  const density = useDensity(scope)
  const prompt = usePicked(transcript, (shown) => lastPrompt(shown.turns))
  const list = useRef<LegendListRef>(null)
  const root = useRef<HTMLDivElement>(null)
  const scroller = useRef<HTMLElement | null>(null)
  const [scrollRoot, setScrollRoot] = useState<HTMLElement | null>(null)
  const findInput = useRef<HTMLInputElement>(null)
  const [opened] = useState(() => remembered.get(scope) ?? FOLLOWING)
  const [state, setState] = useState(opened)
  const current = useRef(state)
  const seen = useRef({ prompt, rows: rows.length, last: rows.at(-1)?.key })
  const readingEarlier = useRef(false)
  const touchStart = useRef<number | null>(null)
  const endIntent = useRef<EndIntent | null>(null)
  const [finding, setFinding] = useState(false)
  const [query, setQuery] = useState("")
  const [hit, setHit] = useState(0)
  const dispatch = useCallback((event: FollowEvent) => {
    if (event.type === "released" || event.type === "resumed" || event.type === "sent") endIntent.current = null
    const next = follow(current.current, event)
    if (next === current.current) return
    current.current = next
    setState(next)
  }, [])
  const input = (direction: number, target: EventTarget, scrollbar = false) => {
    const node = scroller.current
    if (direction < 0 && !inCapturedWindow(target)) dispatch({ type: "released" })
    else {
      endIntent.current = null
      if (!node || current.current.mode !== "released" || inCapturedWindow(target) || inNestedScroller(target, node)) return
      const distance = node.scrollHeight - node.clientHeight - node.scrollTop
      if (direction > 0 && distance <= AT_END_PX) dispatch({ type: "resumed" })
      else endIntent.current = { top: node.scrollTop, distance, until: performance.now() + SCROLL_INPUT_MS, scrollbar }
    }
  }
  const search = useMemo(() => matchingRows(rows, transcript.get().entities, query), [query, rows, transcript])
  const turns = useMemo(() => turnStops(rows), [rows])
  const anchorIndex = useMemo(() => {
    if (state.anchor === null) return -1
    const index = rows.findIndex((row) => row.key === state.anchor)
    return rows.length - index > HELD_ROWS_MAX ? -1 : index
  }, [rows, state.anchor])
  const anchoredEndSpace = useMemo(() => {
    if (anchorIndex < 0) return undefined
    const letGo = (space: number) => {
      if (space === 0) dispatch({ type: "filled" })
    }
    return { anchorIndex, anchorOffset: LIST_TOP_PX, onSizeChanged: letGo, onReady: ({ size }: { size: number }) => letGo(size) }
  }, [anchorIndex, dispatch])
  const toEnd = useCallback(() => void list.current?.scrollToEnd({ animated: false }), [])
  const releaseOutput = useCallback(() => dispatch({ type: "released" }), [dispatch])
  const followOutput = useCallback(() => {
    if (current.current.mode === "following") toEnd()
  }, [toEnd])
  const goTo = useCallback(
    (index: number, offset = LIST_TOP_PX) => {
      dispatch({ type: "released" })
      void list.current?.scrollToIndex({ index, animated: false, viewPosition: 0, viewOffset: offset })
    },
    [dispatch]
  )
  const [revealedKey, setRevealedKey] = useState<string | null>(null)
  const settle = useCallback(() => setRevealedKey(null), [])
  const revealedRow = useMemo(() => ({ key: revealedKey, settle }), [revealedKey, settle])
  const [seeking, setSeeking] = useState(false)
  const [lost, setLost] = useState(false)
  const paging = useRef<{ keys: readonly string[] | undefined; pages: number }>({ keys: undefined, pages: 0 })
  useEffect(() => {
    if (!reveal?.length) {
      setSeeking(false)
      return
    }
    if (paging.current.keys !== reveal) {
      paging.current = { keys: reveal, pages: 0 }
      setLost(false)
    }
    const index = lastRowOf(rows, reveal)
    if (index < 0) {
      const reads = earlier !== null && !earlier.failed && paging.current.pages < REVEAL_PAGES
      setSeeking(reads)
      if (reads && !earlier.reading) {
        paging.current.pages += 1
        earlier.read()
      }
      if (reads || earlier?.reading) return
      setLost(true)
      onRevealed?.()
      return
    }
    setSeeking(false)
    const row = rows[index]!
    const opened = "ids" in row ? [row.key, ...row.ids.filter((id) => expand && reveal.includes(id))] : expand ? [row.key] : []
    for (const key of opened) openRow(`${sessionId}:${key}`)
    goTo(index, (scroller.current?.clientHeight ?? 0) * REVEAL_AT)
    setRevealedKey(row.key)
    onRevealed?.()
  }, [reveal, expand, rows, earlier, sessionId, goTo, onRevealed])
  useLayoutEffect(() => {
    readingEarlier.current = earlier?.reading === true
  }, [earlier])
  useLayoutEffect(() => {
    const was = seen.current.last === undefined ? -1 : rows.findIndex((row) => row.key === seen.current.last)
    const added = was < 0 ? rows.length - seen.current.rows : rows.length - 1 - was
    const local = prompt !== null && prompt !== seen.current.prompt && added > 0
    const sent = local ? transcript.get().entities[prompt] : undefined
    seen.current = { prompt, rows: rows.length, last: rows.at(-1)?.key }
    if (sent?.type === "message" && sent.local) dispatch({ type: "sent", row: prompt! })
    else if (current.current.mode === "released") dispatch({ type: "activity", rows: added, grew: false })
    else if (added > 0) toEnd()
  }, [rows, prompt, transcript, dispatch, toEnd])
  useLayoutEffect(() => {
    if (state.mode === "following") toEnd()
  }, [state.mode, state.anchor, toEnd])
  useLayoutEffect(() => {
    if (state.anchor !== null && anchorIndex < 0) dispatch({ type: "filled" })
  }, [state.anchor, anchorIndex, dispatch])
  useEffect(() => {
    if (state.mode !== "released") return
    let revision = transcript.get().revision
    return transcript.subscribe(() => {
      const next = transcript.get().revision
      if (next === revision) return
      revision = next
      if (!readingEarlier.current) dispatch({ type: "activity", rows: 0, grew: true })
    })
  }, [state.mode, transcript, dispatch])
  useLayoutEffect(() => {
    scroller.current = list.current?.getScrollableNode() ?? null
    setScrollRoot(scroller.current)
  })
  useEffect(() => {
    if (!scrollRoot) return
    const clear = () => { endIntent.current = null }
    const releasePointer = () => {
      if (endIntent.current?.scrollbar) clear()
    }
    const onScroll = () => {
      const intent = endIntent.current
      if (!intent || current.current.mode !== "released") return
      const { scrollTop, scrollHeight, clientHeight } = scrollRoot
      if (performance.now() > intent.until) {
        clear()
        return
      }
      const distance = scrollHeight - clientHeight - scrollTop
      const approaching = scrollTop > intent.top && distance < intent.distance
      if (approaching && distance <= AT_END_PX) dispatch({ type: "resumed" })
      else {
        if (approaching) intent.until = performance.now() + SCROLL_INPUT_MS
        intent.top = scrollTop
        intent.distance = distance
      }
    }
    scrollRoot.addEventListener("scroll", onScroll)
    window.addEventListener("resize", clear)
    window.addEventListener("blur", clear)
    window.addEventListener("pointerup", releasePointer)
    window.addEventListener("pointercancel", releasePointer)
    window.addEventListener("mouseup", releasePointer)
    window.addEventListener("lostpointercapture", releasePointer)
    return () => {
      scrollRoot.removeEventListener("scroll", onScroll)
      window.removeEventListener("resize", clear)
      window.removeEventListener("blur", clear)
      window.removeEventListener("pointerup", releasePointer)
      window.removeEventListener("pointercancel", releasePointer)
      window.removeEventListener("mouseup", releasePointer)
      window.removeEventListener("lostpointercapture", releasePointer)
    }
  }, [scrollRoot, dispatch])
  useLayoutEffect(
    () => () => {
      remembered.delete(scope)
      remembered.set(scope, follow(current.current, { type: "closed", position: readingPosition(scroller.current) }))
      if (remembered.size > MAX_REMEMBERED_SESSIONS) remembered.delete(remembered.keys().next().value!)
    },
    [scope]
  )
  useEffect(() => {
    const own = root.current!
    finders.add(own)
    const onKey = (event: KeyboardEvent) =>
      dispatchKey(
        event,
        [
          {
            id: "find",
            keys: "mod+f",
            label: FIND,
            when: (context) => !context.terminal && findOwner(event.target) === own,
            run: () => {
              setFinding(true)
              requestAnimationFrame(() => findInput.current?.focus())
            }
          }
        ],
        keyContext(event.target, true),
        /Mac/.test(navigator.platform)
      )
    document.addEventListener("keydown", onKey)
    return () => {
      finders.delete(own)
      document.removeEventListener("keydown", onKey)
    }
  }, [])
  const moveHit = (next: number) => {
    if (!search.length) return
    const index = (next + search.length) % search.length
    setHit(index)
    goTo(search[index])
  }
  const renderRow = useCallback(
    ({ item: row, index }: { item: TimelineRow; index: number }) => (
      <RowFrame row={row} index={index}>
        <TimelineItem row={row} />
        {row.footer !== null && turnFooter?.(row.footer)}
      </RowFrame>
    ),
    [turnFooter]
  )
  const unseen = unseenLabel(state)
  const restored = opened.mode === "released" && opened.position !== null ? rows.findIndex((row) => row.key === opened.position!.row) : -1
  return (
    <TranscriptContext value={transcript}><ConversationRunning value={running}><MediaProvider key={sessionId} transcripts={[transcript]} sessionId={rootSessionId}><FollowOutput value={followOutput}><ReleaseOutput value={releaseOutput}><NearRoot value={scrollRoot}><RecentVisuals value={visuals}><RevealedRow value={revealedRow}>
      <div
        ref={root}
        className="@container/timeline relative flex min-h-0 flex-1 flex-col"
        data-testid="timeline"
        data-cite={CITE_CONVERSATION}
        {...{ [MESSAGE_LIST]: true }}
        onCopy={(event) => copyAsMarkdown(event.nativeEvent, event.currentTarget)}
        data-follow={state.mode}
        data-density={density}
        onKeyDownCapture={(event) => {
          if (!event.currentTarget.contains(event.target as Node)) return
          if (keyContext(event.target, true).typing || inCapturedWindow(event.target) || (event.key === " " && (event.target as Element).closest(SPACE_CONTROLS))) {
            endIntent.current = null
            return
          }
          if (EARLIER_KEYS.includes(event.key) || (event.key === " " && event.shiftKey)) input(-1, event.target)
          else if (LATER_KEYS.includes(event.key) && !event.altKey && !event.ctrlKey && !event.metaKey) input(1, event.target)
          if (event.key !== END_KEY) return
          if (current.current.mode === "following") toEnd()
          else dispatch({ type: "resumed" })
        }}
        onFocusCapture={(event) => {
          if (!event.currentTarget.contains(event.target as Node)) return
          if (isAbove(scroller.current, event.target)) dispatch({ type: "released" })
        }}
        onWheelCapture={(event) => {
          if (!event.currentTarget.contains(event.target as Node)) return
          if (event.ctrlKey || event.deltaY === 0) {
            endIntent.current = null
            return
          }
          if (event.deltaY > 0 || overflows(scroller.current)) input(event.deltaY, event.target)
        }}
        onTouchStartCapture={(event) => {
          if (!event.currentTarget.contains(event.target as Node)) return
          endIntent.current = null
          touchStart.current = inCapturedWindow(event.target) ? null : event.touches[0]?.clientY ?? null
        }}
        onTouchMoveCapture={(event) => {
          if (!event.currentTarget.contains(event.target as Node)) return
          const at = event.touches[0]?.clientY
          if (touchStart.current !== null && at !== undefined && Math.abs(at - touchStart.current) > TOUCH_SLOP_PX) {
            input(touchStart.current - at, event.target)
            touchStart.current = at
          }
        }}
        onPointerDownCapture={(event) => {
          if (!event.currentTarget.contains(event.target as Node)) return
          if (event.pointerType !== "touch" && event.target === scroller.current && event.nativeEvent.offsetX >= scroller.current.clientWidth) {
            dispatch({ type: "released" })
            input(0, event.target, true)
          } else endIntent.current = null
        }}
        onWheel={settle}
        onTouchMove={settle}
        onPointerDown={settle}
        onKeyDown={settle}
      >
        {(seeking || lost) && (
          <div className="pointer-events-none absolute inset-x-0 top-2 z-10 flex justify-center px-4" data-testid="reveal-status">
            {lost ? (
              <div className="pointer-events-auto">
                <Notice
                  tone="info"
                  role="status"
                  action={
                    <Button type="button" size="icon-xs" variant="ghost" className="pointer-coarse:size-11" aria-label={DISMISS} title={DISMISS} onClick={() => setLost(false)}>
                      <XIcon aria-hidden />
                    </Button>
                  }
                >
                  {CALL_UNAVAILABLE}
                </Notice>
              </div>
            ) : (
              <p className="rounded-md bg-background/90 px-2 py-1 text-xs text-muted-foreground shadow-sm" role="status">{FINDING_CALL}</p>
            )}
          </div>
        )}
        {(reveal !== undefined || revealedKey !== null) && (
          <p className="sr-only" role="status">{revealedKey === null ? "" : SHOWING_CALL}</p>
        )}
        {finding && (
          <div
            className="timeline-find flex items-center gap-1 border-b px-3 py-1"
            role="search"
            aria-label={FIND}
          >
            <Input
              ref={findInput}
              value={query}
              aria-label={FIND}
              placeholder={FIND}
              onChange={(event) => {
                setQuery(event.target.value)
                setHit(0)
              }}
              onKeyDown={(event) => {
                if (event.key === "Escape") setFinding(false)
                if (event.key === "Enter") {
                  event.preventDefault()
                  moveHit(hit + (event.shiftKey ? -1 : 1))
                }
              }}
            />
            <span className="shrink-0 text-xs text-muted-foreground">
              {matchCount(hit, search.length)}
            </span>
            <Button
              size="icon-sm"
              variant="ghost"
              aria-label={PREVIOUS_MATCH}
              data-keeps-keyboard
              onClick={() => moveHit(hit - 1)}
            >
              <ChevronUpIcon aria-hidden />
            </Button>
            <Button
              size="icon-sm"
              variant="ghost"
              aria-label={NEXT_MATCH}
              data-keeps-keyboard
              onClick={() => moveHit(hit + 1)}
            >
              <ChevronDownIcon aria-hidden />
            </Button>
            <Button
              size="icon-sm"
              variant="ghost"
              aria-label={CLOSE_FIND}
              onClick={() => setFinding(false)}
            >
              <XIcon aria-hidden />
            </Button>
          </div>
        )}
        <LegendList
          ref={list}
          data={rows}
          alwaysRender={recent.length ? { keys: recent } : undefined}
          keyExtractor={rowKey}
          getItemType={rowSize}
          renderItem={renderRow}
          recycleItems={false}
          estimatedItemSize={ESTIMATED_ROW_PX}
          drawDistance={DRAW_DISTANCE_PX}
          maintainScrollAtEnd={state.mode === "following"}
          maintainVisibleContentPosition
          anchoredEndSpace={anchoredEndSpace}
          initialScrollAtEnd={restored < 0}
          initialScrollIndex={restored < 0 ? undefined : { index: restored, viewOffset: opened.position!.offset }}
          ListHeaderComponent={earlier === null ? LIST_TOP : <EarlierTrigger earlier={earlier} />}
          ListFooterComponent={footer}
          estimatedHeaderSize={earlier === null ? LIST_TOP_PX : EARLIER_HEADER_PX}
          onStartReached={earlier === null || earlier.reading || earlier.failed ? undefined : earlier.read}
          onStartReachedThreshold={1}
          className="isolate min-h-0 flex-1 overflow-y-auto"
          data-testid="message-list"
          {...TIMELINE_ROLE}
          aria-label={label}
          aria-busy={running}
        />
        {turns.length > 1 && (
          <nav
            aria-label={CONVERSATION_TURNS}
            className="absolute top-3 right-0 hidden max-h-48 w-6 flex-col gap-1 overflow-y-auto bg-background/80 lg:flex pointer-coarse:max-h-80 pointer-coarse:w-11 pointer-coarse:gap-0 pointer-coarse:bg-transparent"
          >
            {turns.map((turn, index) => (
              <TurnJump key={turn.id} id={turn.id} index={index} go={() => goTo(turn.index)} />
            ))}
          </nav>
        )}
        {state.mode === "released" && (
          <Button
            size="sm"
            variant="secondary"
            className="absolute bottom-3 left-1/2 -translate-x-1/2 shadow-sm"
            onClick={() => dispatch({ type: "resumed" })}
          >
            {JUMP_TO_LATEST}{unseen === null ? "" : ` · ${unseen}`}
          </Button>
        )}
      </div>
    </RevealedRow></RecentVisuals></NearRoot></ReleaseOutput></FollowOutput></MediaProvider></ConversationRunning></TranscriptContext>
  )
})
