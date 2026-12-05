import { useContext, useEffect, useEffectEvent, useLayoutEffect, useMemo, useRef, useState } from "react"
import { ExternalLinkIcon, MaximizeIcon, MinimizeIcon, PanelRightIcon, RefreshCwIcon } from "lucide-react"

import { FollowOutput } from "#web/chat/follow-output"
import { usePanel } from "#web/router"
import { Refused } from "@/lib/api"
import { ARTIFACTS_PANEL, artifactId, CLEARED_ARTIFACT_CHOICE } from "@/media/artifacts"
import { mediaKey, type HtmlMedia } from "@/media/model"
import { mediaError } from "./client"
import { useMediaTarget, useMediaWorktree, useMediaWorktreeKey } from "./context"
import { Download } from "./download"
import { FRAME_DEFAULT_HEIGHT, RESIZE_CORNER } from "./frame-messages"
import { keepPage, mintPage, pageFile, releasePage, updateDraft, type Page, type PageFile, type PageSource } from "./page-client"
import { embed, pageMessage, restoreScroll, scrollTo, type ParentMessage } from "./page-messages"
import type { PreviewSync } from "./preview-sync"
import { useRemoteContent } from "./remote-content"
import { RemoteContentBar, RemoteContentShield } from "./remote-content-bar"

/** How long edits rest before the page shows them. */
export const DRAFT_DELAY_MS = 400
export const KEEP_ALIVE_MS = 5 * 60 * 1000
const VIEWPORTS = ["fit", 1280, 768, 390] as const
const LOADING_PAGE = "Loading preview…"
const PAGE_FAILED = "Could not load the preview. Try reloading it."
const NOT_FOUND = 404
const NOTHING_BLOCKED: Blocked = { frame: "", blocked: 0, hosts: [], fetch: 0 }

type Viewport = (typeof VIEWPORTS)[number]
type PageState = { status: "loading" } | { status: "ready"; page: Page } | { status: "failed"; message: string }
type Resolved = { file: PageFile; error?: never } | { file?: never; error: string }
type Scrolled = { path: string; x: number; y: number }
type Blocked = { frame: string; blocked: number; hosts: readonly string[]; fetch: number }
/** A frame that loaded, which stays on screen until the next one has. */
type ShownFrame = { key: string; url: string }

export type PageFrameProps = {
  item: HtmlMedia & { source: PageSource }
  /** The document as the editor holds it, which the page shows in place of the saved file. */
  contents?: string
  /** Whether the page fills a panel rather than sizing itself in the chat. */
  panel: boolean
  sync?: PreviewSync
  /** Opens a worktree file a link in the page names, at its `fragment`. */
  onOpenFile?: (path: string, fragment: string | null) => void
}

function viewportLabel(viewport: Viewport): string {
  return viewport === "fit" ? "Fit" : String(viewport)
}

/** A worktree HTML file in a sandboxed frame, which loads what it links to from the worktree
 * through a capability the node minted for this view alone. */
export default function PageFrame({ item, contents, panel, sync, onOpenFile }: PageFrameProps) {
  const { setPanel, sessionId } = usePanel()
  const worktree = useMediaWorktree(sessionId)
  const treeKey = useMediaWorktreeKey(sessionId)
  const { node, instance } = useMediaTarget(sessionId)
  const key = mediaKey(item)
  const source = useRef(item.source)
  source.current = item.source
  const resolved = useMemo<Resolved>(() => {
    try {
      return { file: pageFile(source.current, worktree(), node, instance) }
    } catch (error) {
      return { error: mediaError(error) }
    }
  }, [key, treeKey, worktree, node, instance])
  const file = resolved.file ?? null
  const [state, setState] = useState<PageState>({ status: "loading" })
  const page = state.status === "ready" ? state.page : null
  const remote = useRemoteContent(file, page?.remote ?? null)
  const [generation, setGeneration] = useState(0)
  const [nonce, setNonce] = useState(0)
  const [shownFrame, setShownFrame] = useState<ShownFrame | null>(null)
  const [blocked, setBlocked] = useState<readonly Blocked[]>([])
  const [viewport, setViewport] = useState<Viewport>("fit")
  const [height, setHeight] = useState(FRAME_DEFAULT_HEIGHT)
  const [interacting, setInteracting] = useState(false)
  const [fullscreen, setFullscreen] = useState(false)
  const [notice, setNotice] = useState<string | null>(null)
  const frame = useRef<HTMLIFrameElement>(null)
  const box = useRef<HTMLDivElement>(null)
  const manualHeight = useRef(false)
  const latestContents = useRef(contents)
  latestContents.current = contents
  const sentDraft = useRef<string | undefined>(undefined)
  const flushDraft = useRef<(() => Promise<void>) | null>(null)
  const remoteChoice = useRef(remote.choice)
  remoteChoice.current = remote.choice
  const retried = useRef(false)
  const shownPath = useRef<string | null>(null)
  const scrolled = useRef<Scrolled | null>(null)
  const follow = useContext(FollowOutput)
  const frameKey = page ? `${page.url}#${nonce}` : ""
  const ready = shownFrame?.key === frameKey && frameKey !== ""
  const failure = resolved.error ?? (state.status === "failed" ? state.message : null)
  const previous = failure === null && !ready ? shownFrame : null
  const shownBlocked = blocked.find((entry) => entry.frame === (previous?.key ?? frameKey)) ?? NOTHING_BLOCKED
  const frames = [
    ...(previous ? [{ ...previous, live: false }] : []),
    ...(page ? [{ key: frameKey, url: page.url, live: true }] : [])
  ]

  const post = (message: ParentMessage) => frame.current?.contentWindow?.postMessage(message, "*")
  const frameLoaded = () => page && setShownFrame({ key: frameKey, url: page.url })
  const mintAgain = () => {
    if (retried.current) return false
    retried.current = true
    setGeneration((value) => value + 1)
    return true
  }

  useLayoutEffect(follow, [follow, height])
  useEffect(() => {
    scrolled.current = null
    retried.current = false
    setShownFrame(null)
  }, [key])
  useEffect(() => {
    if (!file) return
    const controller = new AbortController()
    const draft = latestContents.current
    let minted: Page | null = null
    setState({ status: "loading" })
    setNotice(null)
    mintPage(file, { draft, remote: remoteChoice.current }, controller.signal).then(
      (next) => {
        if (controller.signal.aborted) return releasePage(next)
        minted = next
        sentDraft.current = draft
        setState({ status: "ready", page: next })
      },
      (error: unknown) => {
        if (!controller.signal.aborted) setState({ status: "failed", message: mediaError(error) })
      }
    )
    return () => {
      controller.abort()
      if (minted) releasePage(minted)
    }
  }, [file, generation, remote.version])
  useEffect(() => {
    if (!page) return
    const controller = new AbortController()
    const { signal } = controller
    const failed = (error: unknown) => {
      if (signal.aborted) return
      if (error instanceof Refused && error.status === NOT_FOUND) {
        controller.abort()
        setGeneration((value) => value + 1)
      } else setNotice(mediaError(error))
    }
    let writing = false
    flushDraft.current = async () => {
      if (writing) return
      writing = true
      try {
        while (!signal.aborted) {
          const desired = latestContents.current
          if (desired === undefined || desired === sentDraft.current) break
          try {
            await updateDraft(page, desired, signal)
          } catch (error) {
            failed(error)
            if (latestContents.current === desired) break
            continue
          }
          if (signal.aborted) break
          sentDraft.current = desired
          setNotice(null)
          if (desired === latestContents.current) setNonce((value) => value + 1)
        }
      } finally {
        writing = false
      }
    }
    const timer = setInterval(() => void keepPage(page, signal).catch(failed), KEEP_ALIVE_MS)
    return () => {
      clearInterval(timer)
      controller.abort()
      flushDraft.current = null
    }
  }, [page])
  useEffect(() => {
    if (!page || contents === undefined || contents === sentDraft.current) return
    const timer = setTimeout(() => void flushDraft.current?.(), DRAFT_DELAY_MS)
    return () => clearTimeout(timer)
  }, [contents, page])
  const receive = useEffectEvent((event: MessageEvent) => {
    const message = pageMessage(event, frame.current?.contentWindow ?? null)
    if (!message) return
    switch (message.kind) {
      case "ready": {
        post(embed(!!onOpenFile))
        shownPath.current = message.path
        retried.current = false
        frameLoaded()
        const last = scrolled.current
        if (last?.path === message.path) post(restoreScroll(last.x, last.y))
        return
      }
      case "height":
        if (!panel && !manualHeight.current) setHeight(message.height)
        return
      case "scroll":
        if (shownPath.current !== null) scrolled.current = { path: shownPath.current, x: message.x, y: message.y }
        sync?.report({ fraction: message.fraction })
        return
      case "blocked":
        setBlocked((known) => [
          ...known.filter((entry) => entry.frame !== frameKey).slice(-1),
          { frame: frameKey, blocked: message.remote, hosts: message.hosts, fetch: message.fetch }
        ])
        return
      case "open":
        onOpenFile?.(message.path, message.fragment)
        return
      case "external":
        window.open(message.url, "_blank", "noopener,noreferrer")
    }
  })
  useEffect(() => {
    const listener = (event: MessageEvent) => receive(event)
    window.addEventListener("message", listener)
    return () => window.removeEventListener("message", listener)
  }, [])
  const scrollAsked = useEffectEvent(() => {
    if (sync?.request) post(scrollTo(sync.request.position.fraction))
  })
  useEffect(() => scrollAsked(), [sync?.request?.nonce])
  useEffect(() => {
    const change = () => {
      const entered = document.fullscreenElement === box.current
      setFullscreen(entered)
      if (entered) setInteracting(true)
    }
    document.addEventListener("fullscreenchange", change)
    return () => document.removeEventListener("fullscreenchange", change)
  }, [])

  const openInTab = () => {
    if (!file) return
    setNotice(null)
    mintPage(file, { draft: latestContents.current, remote: remote.choice }).then(
      ({ url }) => void window.open(url, "_blank", "noopener,noreferrer"),
      (error: unknown) => setNotice(mediaError(error))
    )
  }
  const artifact = artifactId(item)
  return (
    <section
      aria-label={item.title}
      className={`media-html flex min-h-0 flex-1 flex-col ${panel ? "overflow-hidden" : ""}`}
      data-testid="page-preview"
    >
      <div className="media-toolbar">
        <span className="media-html-title min-w-0 flex-1 truncate text-sm" title={item.source.path}>
          {item.title}
        </span>
        <button className="media-action" aria-label="Reload preview" onClick={() => setGeneration((value) => value + 1)}>
          <RefreshCwIcon className="size-4" />
        </button>
        <div className="flex items-center" role="group" aria-label="Viewport width">
          {VIEWPORTS.map((width) => (
            <button
              key={width}
              className="media-action text-xs"
              aria-pressed={viewport === width}
              onClick={() => setViewport(width)}
            >
              {viewportLabel(width)}
            </button>
          ))}
        </div>
        <RemoteContentShield remote={remote} />
        {document.fullscreenEnabled && (
          <button
            className="media-action"
            aria-label="Enter fullscreen"
            onClick={() => void box.current?.requestFullscreen().catch(() => {})}
          >
            <MaximizeIcon className="size-4" />
          </button>
        )}
        <button className="media-action" aria-label="Open preview in new tab" disabled={!file} onClick={openInTab}>
          <ExternalLinkIcon className="size-4" />
        </button>
        <Download source={item.source} title={item.title} contents={contents} />
        {!panel && artifact !== null && (
          <button
            className="media-action"
            aria-label="Open in Artifacts"
            onClick={() => setPanel(ARTIFACTS_PANEL, { ...CLEARED_ARTIFACT_CHOICE, artifact })}
          >
            <PanelRightIcon className="size-4" />
          </button>
        )}
        {!panel && interacting && (
          <button className="media-action media-frame-release" onClick={() => setInteracting(false)}>
            Scroll chat
          </button>
        )}
      </div>
      <RemoteContentBar blocked={shownBlocked.blocked} hosts={shownBlocked.hosts} fetch={shownBlocked.fetch} remote={remote} />
      {notice && (
        <p role="status" className="border-b px-3 py-2 text-xs text-destructive">
          {notice}
        </p>
      )}
      <div
        ref={box}
        className={`media-frame-box ${panel ? "media-frame-fill" : "shrink-0"}`}
        style={panel ? undefined : { height }}
        onPointerDown={(event) => {
          const bounds = event.currentTarget.getBoundingClientRect()
          if (event.clientX >= bounds.right - RESIZE_CORNER && event.clientY >= bounds.bottom - RESIZE_CORNER)
            manualHeight.current = true
        }}
      >
        {frames.length > 0 && (
          <div className="media-page-stage">
            {frames.map(({ key, url, live }) => (
              <iframe
                key={key}
                ref={live ? frame : undefined}
                src={url}
                title={item.title}
                sandbox="allow-scripts allow-popups"
                referrerPolicy="no-referrer"
                className={live ? undefined : "media-page-previous"}
                inert={!live}
                data-viewport={viewport}
                style={viewport === "fit" ? undefined : { width: viewport }}
                onLoad={live ? frameLoaded : undefined}
                onError={
                  live
                    ? () => {
                        if (!mintAgain()) setState({ status: "failed", message: PAGE_FAILED })
                      }
                    : undefined
                }
              />
            ))}
          </div>
        )}
        {failure !== null ? (
          <p className="media-placeholder" role="status">
            {failure}
          </p>
        ) : (
          !ready &&
          !previous && (
            <p className="media-placeholder" role="status">
              {LOADING_PAGE}
            </p>
          )
        )}
        {fullscreen && (
          <button className="media-action media-frame-exit" onClick={() => void document.exitFullscreen().catch(() => {})}>
            <MinimizeIcon className="size-4" />
            Exit fullscreen
          </button>
        )}
        {!panel && ready && !interacting && (
          <button className="media-touch-cover" onClick={() => setInteracting(true)}>
            <span>Tap to interact</span>
          </button>
        )}
      </div>
    </section>
  )
}
