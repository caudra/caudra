import { LegendList, type LegendListRef } from "@legendapp/list/react"
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from "react"

import { CITE_CONVERSATION } from "@/chat/cite-source"
import { FollowOutput } from "@/chat/follow"
import { NearRoot } from "@/chat/near"
import { promptMessageId, timelineProjection, rowText, type TimelineRow } from "@/chat/timeline"
import { TimelineItem } from "@/chat/timeline-row"
import type { ChatItem } from "@/chat/types"
import { Button } from "@/components/ui/button"
import { Input } from "@/components/ui/input"
import { dispatchKey, keyContext } from "@/lib/keybindings"
import { MediaProvider } from "@/media/context"
import "@/chat/timeline.css"

const NEAR_BOTTOM_PX = 80
const VIRTUALIZE_AFTER = 100
const ESTIMATED_ROW_PX = 90
const MAX_SCROLL_POSITIONS = 50
const scrollPositions = new Map<string, { offset: number; following: boolean }>()
type FollowState = "following" | "reading" | "anchored"
const rowKey = (row: TimelineRow) => row.key
const isPrompt = (row: TimelineRow) =>
  row.kind === "message" && row.item.type === "message" && row.item.role === "user"
/** `TurnAnnouncer` announces turns, so the streamed text stays silent. */
const TIMELINE_ROLE = { role: "log", "aria-label": "Conversation", "aria-live": "off" } as const

export function MessageList({
  items,
  sessionId = "",
  running = false,
  turnFooter
}: {
  items: ChatItem[]
  sessionId?: string
  running?: boolean
  /** What shows under the last row of the turn the prompt `messageId` started. */
  turnFooter?: (messageId: string) => ReactNode
}) {
  const derive = useMemo(timelineProjection, [sessionId])
  const rows = useMemo(() => derive(items), [derive, items])
  const virtual = rows.length > VIRTUALIZE_AFTER
  const list = useRef<LegendListRef>(null)
  const scroller = useRef<HTMLDivElement>(null)
  const root = useRef<HTMLDivElement>(null)
  const [scrollRoot, setScrollRoot] = useState<Element | null>(null)
  const findInput = useRef<HTMLInputElement>(null)
  const saved = useRef(scrollPositions.get(sessionId))
  const lastOffset = useRef(saved.current?.offset ?? 0)
  const [followState, setFollowState] = useState<FollowState>(
    saved.current?.following === false ? "reading" : "following"
  )
  const state = useRef(followState)
  const seen = useRef(items.length)
  const [unseen, setUnseen] = useState(0)
  const [anchorSpace, setAnchorSpace] = useState(0)
  const [finding, setFinding] = useState(false)
  const [query, setQuery] = useState("")
  const [hit, setHit] = useState(0)
  const lastPromptItem = items.findLast((item) => item.type === "message" && item.role === "user")
  const lastPrompt = lastPromptItem?.key
  const previousPrompt = useRef({ key: lastPrompt, length: items.length })
  const search = useMemo(
    () =>
      query.trim()
        ? rows
            .map((row, index) =>
              rowText(row).toLocaleLowerCase().includes(query.toLocaleLowerCase()) ? index : -1
            )
            .filter((index) => index >= 0)
        : [],
    [query, rows]
  )
  const turns = useMemo(
    () =>
      rows.flatMap((row, index) =>
        row.kind === "message" &&
        "item" in row &&
        row.item.type === "message" &&
        row.item.role === "user"
          ? [{ index, title: row.item.text, key: row.key }]
          : []
      ),
    [rows]
  )
  /** The prompt each turn's last row ends, by that row's key. */
  const turnEnds = useMemo(() => {
    const ends = new Map<string, string>()
    if (!turnFooter) return ends
    let messageId: string | null = null
    rows.forEach((row, index) => {
      if (isPrompt(row)) messageId = promptMessageId(row.key)
      const next = rows[index + 1]
      if (messageId && (!next || isPrompt(next))) ends.set(row.key, messageId)
    })
    return ends
  }, [rows, turnFooter])
  const setFollow = useCallback((next: FollowState) => {
    state.current = next
    setFollowState(next)
  }, [])
  const follow = useCallback(() => {
    if (state.current !== "following") return
    if (list.current) void list.current.scrollToEnd({ animated: false })
    else if (scroller.current) scroller.current.scrollTop = scroller.current.scrollHeight
  }, [])
  const scrollToRow = useCallback((index: number) => {
    if (list.current) void list.current.scrollToIndex({ index, animated: false, viewPosition: 0 })
    else {
      const element = scroller.current?.querySelector<HTMLElement>(`[data-row-index="${index}"]`)
      if (element && scroller.current)
        scroller.current.scrollTop +=
          element.getBoundingClientRect().top - scroller.current.getBoundingClientRect().top
    }
  }, [])
  const goTo = useCallback(
    (index: number) => {
      setFollow("reading")
      scrollToRow(index)
    },
    [setFollow, scrollToRow]
  )
  useLayoutEffect(() => {
    if (lastPromptItem?.type === "message" && lastPromptItem.local && lastPrompt !== previousPrompt.current.key && items.length > previousPrompt.current.length) {
      const index = rows.findIndex((row) => row.key === lastPrompt)
      const prompt = root.current?.querySelector<HTMLElement>(`[data-row-index="${index}"]`)
      setAnchorSpace(
        Math.max(
          0,
          (root.current?.clientHeight ?? 0) -
            (prompt?.getBoundingClientRect().height ?? ESTIMATED_ROW_PX)
        )
      )
      setFollow("anchored")
    }
    previousPrompt.current = { key: lastPrompt, length: items.length }
    if (state.current === "following") {
      seen.current = items.length
      setUnseen(0)
    } else setUnseen(Math.max(0, items.length - seen.current))
  }, [items, rows, lastPrompt, lastPromptItem, setFollow])
  useLayoutEffect(() => {
    if (followState === "anchored") {
      const index = rows.findIndex((row) => row.key === lastPrompt)
      if (index >= 0) scrollToRow(index)
    } else follow()
  }, [followState, anchorSpace, lastPrompt, rows, scrollToRow, follow])
  useEffect(() => {
    if (state.current === "anchored" && !running) {
      setFollow("following")
    }
  }, [running, setFollow])
  useLayoutEffect(() => {
    setScrollRoot(list.current?.getScrollableNode() ?? scroller.current)
  }, [virtual])
  useEffect(() => {
    if (saved.current && scroller.current) scroller.current.scrollTop = saved.current.offset
    return () => {
      if (scrollPositions.size > MAX_SCROLL_POSITIONS)
        scrollPositions.delete(scrollPositions.keys().next().value!)
    }
  }, [])
  const recordScroll = useCallback(
    (offset: number, height: number, viewport: number) => {
      if (state.current !== "anchored") {
        const nearEnd = height - offset - viewport < NEAR_BOTTOM_PX
        if (!virtual && !nearEnd) setFollow("reading")
        else if (nearEnd && (state.current === "following" || offset > lastOffset.current))
          setFollow("following")
      }
      lastOffset.current = offset
      if (state.current === "following") {
        seen.current = items.length
        setUnseen(0)
      }
      scrollPositions.set(sessionId, { offset, following: state.current === "following" })
    },
    [sessionId, items.length, setFollow, virtual]
  )
  useEffect(() => {
    const onKey = (event: KeyboardEvent) =>
      dispatchKey(
        event,
        [
          {
            id: "find",
            keys: "mod+f",
            label: "Find in conversation",
            when: (context) =>
              !context.terminal && !context.dialog && !!root.current?.getClientRects().length,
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
    return () => document.removeEventListener("keydown", onKey)
  }, [])
  const moveHit = (next: number) => {
    if (!search.length) return
    const index = (next + search.length) % search.length
    setHit(index)
    goTo(search[index])
  }
  const renderRow = useCallback(
    ({ item: row, index }: { item: TimelineRow; index: number }) => {
      const ended = turnEnds.get(row.key)
      return (
        <div className="timeline-row px-4 pb-3" data-row-key={row.key} data-row-index={index}>
          <TimelineItem row={row} />
          {ended && turnFooter?.(ended)}
        </div>
      )
    },
    [turnEnds, turnFooter]
  )
  return (
    <MediaProvider key={sessionId} items={items} sessionId={sessionId}><FollowOutput value={follow}><NearRoot value={scrollRoot}>
      <div
        ref={root}
        className="relative flex min-h-0 flex-1 flex-col"
        data-testid="timeline"
        data-cite={CITE_CONVERSATION}
        onKeyDownCapture={(event) => {
          if (
            ["PageUp", "Home", "ArrowUp"].includes(event.key) &&
            !keyContext(event.target, true).typing
          )
            setFollow("reading")
        }}
        onWheel={(event) => {
          if (event.deltaY < 0) setFollow("reading")
        }}
        onTouchStart={() => setFollow("reading")}
      >
        {finding && (
          <div
            className="timeline-find flex items-center gap-1 border-b px-3 py-1"
            role="search"
            aria-label="Find in conversation"
          >
            <Input
              ref={findInput}
              value={query}
              aria-label="Find in conversation"
              placeholder="Find in conversation"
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
              {search.length ? `${hit + 1}/${search.length}` : "0 matches"}
            </span>
            <Button
              size="sm"
              variant="ghost"
              aria-label="Previous match"
              data-keeps-keyboard
              onClick={() => moveHit(hit - 1)}
            >
              ↑
            </Button>
            <Button
              size="sm"
              variant="ghost"
              aria-label="Next match"
              data-keeps-keyboard
              onClick={() => moveHit(hit + 1)}
            >
              ↓
            </Button>
            <Button
              size="sm"
              variant="ghost"
              aria-label="Close find"
              onClick={() => setFinding(false)}
            >
              ×
            </Button>
          </div>
        )}
        {virtual ? (
          <LegendList
            ref={list}
            data={rows}
            keyExtractor={rowKey}
            renderItem={renderRow}
            recycleItems={false}
            estimatedItemSize={ESTIMATED_ROW_PX}
            drawDistance={400}
            maintainScrollAtEnd={followState === "following"}
            maintainVisibleContentPosition
            contentInsetEndAdjustment={followState === "anchored" ? anchorSpace : 0}
            initialScrollAtEnd={!saved.current || saved.current.following}
            initialScrollOffset={saved.current?.offset}
            className="min-h-0 flex-1 overflow-y-auto pt-4"
            data-testid="message-list"
            {...TIMELINE_ROLE}
            aria-busy={running}
            onScroll={({ nativeEvent }) =>
              recordScroll(
                nativeEvent.contentOffset.y,
                nativeEvent.contentSize.height,
                nativeEvent.layoutMeasurement.height
              )
            }
          />
        ) : (
          <div
            ref={scroller}
            className="min-h-0 flex-1 overflow-y-auto pt-4"
            data-testid="message-list"
            {...TIMELINE_ROLE}
            aria-busy={running}
            onScroll={(event) =>
              recordScroll(
                event.currentTarget.scrollTop,
                event.currentTarget.scrollHeight,
                event.currentTarget.clientHeight
              )
            }
          >
            {rows.map((row, index) => (
              <div key={row.key}>{renderRow({ item: row, index })}</div>
            ))}
            {followState === "anchored" && <div aria-hidden style={{ height: anchorSpace }} />}
          </div>
        )}
        {turns.length > 1 && (
          <nav
            aria-label="Conversation turns"
            className="absolute top-3 right-0 hidden max-h-48 w-6 flex-col gap-1 overflow-y-auto bg-background/80 lg:flex"
          >
            {turns.map((turn, index) => (
              <button
                key={turn.key}
                title={turn.title.slice(0, 200)}
                aria-label={`Go to turn ${index + 1}`}
                className="min-h-6 text-[10px] text-muted-foreground hover:bg-accent"
                onClick={() => goTo(turn.index)}
              >
                {index + 1}
              </button>
            ))}
          </nav>
        )}
        {followState !== "following" && (
          <Button
            size="sm"
            variant="secondary"
            className="absolute bottom-3 left-1/2 -translate-x-1/2 shadow-sm"
            onClick={() => {
              setFollow("following")
              seen.current = items.length
              setUnseen(0)
              follow()
            }}
          >
            Jump to latest{unseen > 0 ? ` · ${unseen} new` : ""}
          </Button>
        )}
      </div>
    </NearRoot></FollowOutput></MediaProvider>
  )
}
