import { useCallback, useEffect, useState } from "react"
import { ActivityIcon, DownloadIcon, SquareTerminalIcon } from "lucide-react"
import { toast } from "sonner"

import { StatusPill } from "#web/components/surfaces/status-pill"
import { Popover, PopoverBody, PopoverContent, PopoverDescription, PopoverHeader, PopoverTitle, PopoverTrigger } from "#web/components/ui/popover"
import { formatBytes } from "#web/lib/bytes"
import { downloadUrl, mediaError } from "#web/media/client"
import { relativeTime } from "@/apps/text"
import type { Capture } from "@/browser/schema"
import type { browserClient } from "./client"
import { Control } from "./control"
import { CAPTURE_KINDS, captureLine } from "./model"

export const CAPTURES = "Captures"
export const CAPTURES_KEPT = "What the agent recorded in this project's tabs. The browser keeps each for up to a day and deletes them all when it restarts."
export const DOWNLOAD_CAPTURE = "Download"
export const OPEN_TRACE = "Open in DevTools"
/** How often the list is asked again while the page shows. */
export const CAPTURES_POLL_MS = 5000

type Client = ReturnType<typeof browserClient>

/** What the user can do with a ready capture. `openTrace` says why it cannot when it is a string. */
export type CaptureActions = {
  download: (capture: Capture) => void
  openTrace: ((capture: Capture) => void) | string
}

export function capturesLabel(count: number) {
  return `${count} ${count === 1 ? "capture" : "captures"}`
}

/** The toolbar button with the count of the project's captures, which lists them. */
export function CapturesButton({ captures, actions, refresh }: { captures: Capture[]; actions: CaptureActions; refresh: () => void }) {
  return (
    <Popover onOpenChange={(open) => open && refresh()}>
      <PopoverTrigger className="browser-button browser-owner" aria-label={capturesLabel(captures.length)} title={CAPTURES} data-testid="browser-captures">
        <StatusPill size="sm" tone="muted" icon={ActivityIcon} label={String(captures.length)} />
      </PopoverTrigger>
      <PopoverContent align="end" className="w-96 max-w-[calc(100vw-1rem)]" showCloseButton data-testid="browser-captures-list">
        <PopoverHeader>
          <PopoverTitle>{CAPTURES}</PopoverTitle>
          <PopoverDescription className="text-xs">{CAPTURES_KEPT}</PopoverDescription>
        </PopoverHeader>
        <PopoverBody className="max-h-80">
          <ul className="flex flex-col gap-2">
            {captures.toReversed().map((capture) => (
              <CaptureRow key={capture.capture} capture={capture} actions={actions} />
            ))}
          </ul>
        </PopoverBody>
      </PopoverContent>
    </Popover>
  )
}

function CaptureRow({ capture, actions }: { capture: Capture; actions: CaptureActions }) {
  const line = captureLine(capture)
  const openTrace = actions.openTrace
  return (
    <li className="flex flex-col gap-1" data-testid="browser-capture">
      <div className="flex min-w-0 items-baseline gap-2">
        <span className="min-w-0 flex-1 truncate text-sm">{CAPTURE_KINDS[capture.kind]}</span>
        <span className="shrink-0 text-xs text-muted-foreground">
          {capture.state === "ready" && `${formatBytes(capture.bytes)} · `}
          {relativeTime(capture.created)}
        </span>
      </div>
      <div className="truncate font-mono text-xs text-muted-foreground" title={capture.tab}>{capture.tab}</div>
      {line && <div className="truncate text-xs" title={line} data-testid="browser-capture-line">{line}</div>}
      {capture.state === "ready" && (
        <div className="flex flex-wrap items-center gap-1">
          <button className="browser-button" onClick={() => actions.download(capture)}>
            <DownloadIcon />
            {DOWNLOAD_CAPTURE}
          </button>
          {capture.kind === "trace" && (
            <Control unavailable={typeof openTrace === "string" ? openTrace : null} onClick={() => typeof openTrace !== "string" && openTrace(capture)}>
              <SquareTerminalIcon />
              {OPEN_TRACE}
            </Control>
          )}
        </div>
      )}
    </li>
  )
}

/** The captures of `client`'s project, asked for again every [`CAPTURES_POLL_MS`] while `live`.
 * A failed ask keeps the list it had. */
export function useCaptures(client: Client, live: boolean) {
  const [captures, setCaptures] = useState<Capture[]>([])
  const refresh = useCallback(() => {
    client.captures().then(setCaptures, () => undefined)
  }, [client])
  useEffect(() => {
    if (!live) return
    refresh()
    const timer = setInterval(refresh, CAPTURES_POLL_MS)
    return () => clearInterval(timer)
  }, [live, refresh])
  return { captures, refresh }
}

/** What the user can do with the captures of `client`'s project. `show` puts the trace viewer
 * at its URL where DevTools shows, or `showBlocked` says why it cannot. */
export function captureActions(client: Client, show: (url: string) => void, showBlocked: string | null): CaptureActions {
  const run = (action: () => Promise<unknown>) => {
    action().catch((error: unknown) => toast.error(mediaError(error)))
  }
  return {
    download: (capture) => run(async () => downloadUrl(await client.captureLink(capture.capture))),
    openTrace: showBlocked ?? ((capture) => run(async () => show(await client.traceViewer(capture.capture)))),
  }
}
