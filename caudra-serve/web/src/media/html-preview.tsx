import { useContext, useEffect, useEffectEvent, useLayoutEffect, useRef, useState, type ReactNode } from "react"
import {
  CheckIcon,
  CodeIcon,
  ExternalLinkIcon,
  LinkIcon,
  MaximizeIcon,
  MinimizeIcon,
  PanelRightIcon,
  RefreshCwIcon
} from "lucide-react"

import { usePanel } from "#web/router"
import { FollowOutput } from "#web/chat/follow-output"
import { useMediaSession, useMediaTarget } from "./context"
import { frameTicket, mediaError, mediaRequest, UNAVAILABLE } from "./client"
import { CLEARED_ARTIFACT_CHOICE } from "@/media/artifacts"
import { previewLink, type HtmlMedia, type StoredSource } from "@/media/model"
import { mediaUrl } from "@/media/schema"
import { frameHeight, frameTheme, FRAME_DEFAULT_HEIGHT, RESIZE_CORNER } from "./frame-messages"
import { useCopied } from "#web/hooks/use-copied"
import PageFrame, { type PageFrameProps } from "./page-frame"

type FrameState =
  { status: "loading" } | { status: "ready"; url: string } | { status: "failed"; message: string }
type StoredPage = HtmlMedia & { source: StoredSource }

/** An HTML page: one an agent rendered and the media store keeps, or a worktree file, which a
 * page frame serves with what it loads from the worktree. */
export default function HtmlPreview({
  item,
  panel = false,
  inlineActions,
  ...shown
}: Omit<PageFrameProps, "item" | "panel"> & { item: HtmlMedia; panel?: boolean; inlineActions?: ReactNode }) {
  const { source } = item
  return source.type === "media"
    ? <StoredHtmlPreview item={{ ...item, source }} panel={panel} inlineActions={inlineActions} />
    : <PageFrame {...shown} item={{ ...item, source }} panel={panel} />
}

function StoredHtmlPreview({ item, panel, inlineActions }: { item: StoredPage; panel: boolean; inlineActions?: ReactNode }) {
  const { setPanel, sessionId } = usePanel()
  const target = useMediaTarget(sessionId)
  const session = useMediaSession()
  const node = item.source.node ?? target.node
  const frame = useRef<HTMLIFrameElement>(null)
  const box = useRef<HTMLDivElement>(null)
  const manualHeight = useRef(false)
  const [height, setHeight] = useState(FRAME_DEFAULT_HEIGHT)
  const follow = useContext(FollowOutput)
  const [state, setState] = useState<FrameState>({ status: "loading" })
  const [loaded, setLoaded] = useState(false)
  const [generation, setGeneration] = useState(0)
  const [source, setSource] = useState<string | null>(null)
  const [sourceOpen, setSourceOpen] = useState(false)
  const [interacting, setInteracting] = useState(false)
  const copied = useCopied()
  const [fullscreen, setFullscreen] = useState(false)
  const hash = item.source.sha256
  const theme = () => frame.current?.contentWindow?.postMessage(frameTheme(), "*")
  useLayoutEffect(follow, [follow, height])
  useEffect(() => {
    let pending: number | null = null
    const receive = (event: MessageEvent) => {
      const next = frameHeight(event, frame.current?.contentWindow ?? null)
      if (next === null || manualHeight.current) return
      if (pending !== null) cancelAnimationFrame(pending)
      pending = requestAnimationFrame(() => {
        pending = null
        if (!manualHeight.current) setHeight(next)
      })
    }
    window.addEventListener("message", receive)
    return () => {
      window.removeEventListener("message", receive)
      if (pending !== null) cancelAnimationFrame(pending)
    }
  }, [])
  useEffect(() => {
    const controller = new AbortController()
    setState({ status: "loading" })
    setLoaded(false)
    setInteracting(false)
    manualHeight.current = false
    setHeight(FRAME_DEFAULT_HEIGHT)
    if (box.current && !panel) box.current.style.height = `${FRAME_DEFAULT_HEIGHT}px`
    void frameTicket(hash, controller.signal, mediaRequest, node, session)
      .then((url) => {
        if (!controller.signal.aborted) setState({ status: "ready", url })
      })
      .catch((error) => {
        if (!controller.signal.aborted) setState({ status: "failed", message: mediaError(error) })
      })
    return () => controller.abort()
  }, [hash, generation, node, session])
  const askAgainIfUnavailable = useEffectEvent(() => {
    if (state.status === "failed" && state.message === UNAVAILABLE) setGeneration((value) => value + 1)
  })
  // A page a running call shows is stored once the call settles, which hands this view a new item.
  useEffect(() => askAgainIfUnavailable(), [item])
  useEffect(() => {
    const change = () => {
      const entered = document.fullscreenElement === box.current
      setFullscreen(entered)
      if (entered) setInteracting(true)
    }
    document.addEventListener("fullscreenchange", change)
    return () => document.removeEventListener("fullscreenchange", change)
  }, [])
  useEffect(() => {
    const observer = new MutationObserver(theme)
    observer.observe(document.documentElement, { attributes: true, attributeFilter: ["class"] })
    return () => observer.disconnect()
  }, [])
  useEffect(() => {
    if (!sourceOpen) return
    const controller = new AbortController()
    setSource(null)
    void mediaRequest(mediaUrl(hash, node), { signal: controller.signal })
      .then((response) => response.text())
      .then((text) => {
        if (!controller.signal.aborted) setSource(text)
      })
      .catch((error) => {
        if (!controller.signal.aborted) setSource(mediaError(error))
      })
    return () => controller.abort()
  }, [hash, sourceOpen, node])
  return (
    <section
      aria-label={item.title}
      className={`media-html flex min-h-0 flex-1 flex-col ${panel ? "overflow-hidden" : ""}`}
      data-testid="html-preview"
    >
      <div className="media-toolbar">
        <span className="media-html-title min-w-0 flex-1 truncate text-sm" title={item.title}>
          {!panel && item.title}
          {!inlineActions && <span className="block text-xs text-muted-foreground">
            {item.source.bytes.toLocaleString()} bytes
          </span>}
        </span>
        <button
          className="media-action"
          aria-label="Reload preview"
          onClick={() => setGeneration((value) => value + 1)}
        >
          <RefreshCwIcon className="size-4" />
        </button>
        {inlineActions ?? <>
        <button
          className="media-action"
          aria-label="View source"
          aria-pressed={sourceOpen}
          onClick={() => setSourceOpen(!sourceOpen)}
        >
          <CodeIcon className="size-4" />
        </button>
        <button
          className="media-action"
          aria-label={copied.said ?? "Copy preview link"}
          title={copied.said ?? undefined}
          onClick={() => void copied.copy(new URL(previewLink(location.pathname, hash), location.origin).href, "Preview link")}
        >
          {copied.said ? <CheckIcon className="size-4" /> : <LinkIcon className="size-4" />}
        </button>
        <a
          className="media-action"
          aria-label="Open preview in new tab"
          href={previewLink(location.pathname, hash)}
          target="_blank"
          rel="noopener noreferrer"
        >
          <ExternalLinkIcon className="size-4" />
        </a>
        {!panel && document.fullscreenEnabled && (
          <button
            className="media-action"
            aria-label="Enter fullscreen"
            onClick={() => void box.current?.requestFullscreen().catch(() => {})}
          >
            <MaximizeIcon className="size-4" />
          </button>
        )}
        {!panel && (
          <button
            className="media-action"
            aria-label="Open in Artifacts"
            onClick={() => setPanel("preview", { ...CLEARED_ARTIFACT_CHOICE, media: hash })}
          >
            <PanelRightIcon className="size-4" />
          </button>
        )}
        </>}
        {interacting && (
          <button
            className="media-action media-frame-release"
            onClick={() => setInteracting(false)}
          >
            Scroll chat
          </button>
        )}
      </div>
      {sourceOpen && (
        <pre
          className="max-h-64 overflow-auto border-b p-3 text-xs whitespace-pre-wrap"
          aria-label="HTML source"
        >
          {source ?? "Loading source…"}
        </pre>
      )}
      <div
        ref={box}
        className={`media-frame-box ${panel ? "media-frame-fill" : "shrink-0"}`}
        style={panel ? undefined : { height }}
        onPointerDown={(event) => {
          const bounds = event.currentTarget.getBoundingClientRect()
          if (
            event.clientX >= bounds.right - RESIZE_CORNER &&
            event.clientY >= bounds.bottom - RESIZE_CORNER
          )
            manualHeight.current = true
        }}
      >
        {state.status === "ready" && (
          <iframe
            key={state.url}
            ref={frame}
            src={state.url}
            title={item.title}
            sandbox="allow-scripts"
            referrerPolicy="no-referrer"
            onLoad={() => {
              setLoaded(true)
              theme()
            }}
            onError={() =>
              setState({
                status: "failed",
                message: "Could not load the preview. Try reloading it."
              })
            }
          />
        )}
        {state.status === "failed" ? (
          <p className="media-placeholder" role="status">
            {state.message}
          </p>
        ) : (
          !loaded && (
            <p className="media-placeholder" role="status">
              Loading preview…
            </p>
          )
        )}
        {fullscreen && (
          <button
            className="media-action media-frame-exit"
            onClick={() => void document.exitFullscreen().catch(() => {})}
          >
            <MinimizeIcon className="size-4" />
            Exit fullscreen
          </button>
        )}
        {loaded && !interacting && (
          <button className="media-touch-cover" onClick={() => setInteracting(true)}>
            <span>Tap to interact</span>
          </button>
        )}
      </div>
    </section>
  )
}
