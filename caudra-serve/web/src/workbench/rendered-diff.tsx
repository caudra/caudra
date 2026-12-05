import { useEffect, useMemo, useRef, useState } from "react"

import { ToggleGroup, ToggleGroupItem } from "#web/components/ui/toggle-group"
import { useSmallScreen } from "#web/hooks/use-mobile"
import MarkdownPreview from "#web/media/markdown-preview"
import PageFrame from "#web/media/page-frame"
import type { PreviewSync, SyncPosition } from "#web/media/preview-sync"
import type { FileSource, RevisionSource } from "@/media/model"
import { WORKING_TREE } from "@/workbench/compare"
import { SHORT_HASH } from "@/workbench/model"
import type { DiffQuery } from "@/workbench/schema"
import type { HostedWorkbench } from "./editors"
import { TOGGLE_OPTION, type RenderedKind } from "./rendered-diff-setting"

export const BEFORE = "Before"
export const AFTER = "After"
export const NO_FILE = "No file on this side."
export const SHOWN_SIDE = "Side shown"
const INDEX = "Index"
const STAGED = "Staged"
const HEAD = "HEAD"
const PARENT = "^"
const LABEL_SEPARATOR = " · "
/** How many frames after the last scroll of one side the other side's scrolls count as echoes. */
const SETTLE_FRAMES = 3
const SIDES = ["old", "new"] as const

type Side = (typeof SIDES)[number]
type Client = Pick<HostedWorkbench["client"], "worktreeId" | "node" | "instance">
type PaneSource = FileSource | RevisionSource
type RenderedDiffProps = {
  kind: RenderedKind
  client: Client
  query: DiffQuery
  old: string
  next: string
  /** The working file as its open editor holds it, which the After side shows. */
  draft: string | null
}

const shortSide = (id: string | undefined) => id?.slice(0, SHORT_HASH) ?? WORKING_TREE

/** What each side of the diff `query` names holds, as short as the toolbar names it. */
export function sideLabels(query: DiffQuery): Record<Side, string> {
  switch (query.target) {
    case "commit":
      return { old: `${shortSide(query.revision)}${PARENT}`, new: shortSide(query.revision) }
    case "range":
    case "compare":
      return { old: shortSide(query.base), new: shortSide(query.revision) }
    case "staged":
      return { old: HEAD, new: STAGED }
    default:
      return { old: INDEX, new: WORKING_TREE }
  }
}

/** Where `side` of the diff `query` names is read: the worktree file for the working tree's
 * After side, else the revision, the Before side at the path a rename left. */
export function sideSource(client: Client, query: DiffQuery, side: Side): PaneSource {
  const target = query.target ?? "working"
  const routing = { worktreeId: client.worktreeId, node: client.node, instance: client.instance }
  if (side === "new" && target === "working") return { type: "file", path: query.path, ...routing }
  return {
    type: "revision", ...routing, side, target,
    path: side === "old" ? query.from ?? query.path : query.path,
    revision: "revision" in query ? query.revision : undefined,
    base: "base" in query ? query.base : undefined,
  }
}

/** Which side the person scrolls: the other side's scrolls, the echoes of following it, count
 * for nothing until `SETTLE_FRAMES` frames pass without the leader moving. */
function leaderGuard() {
  let leader: { side: Side; frames: number } | null = null
  let frame = 0
  const tick = () => {
    if (leader === null || --leader.frames <= 0) {
      leader = null
      frame = 0
    } else frame = requestAnimationFrame(tick)
  }
  return {
    lead: (side: Side) => {
      if (leader !== null && leader.side !== side) return false
      leader = { side, frames: SETTLE_FRAMES }
      if (frame === 0) frame = requestAnimationFrame(tick)
      return true
    },
    dispose: () => cancelAnimationFrame(frame),
  }
}

/** Keeps the two sides scrolled to the same share of their height, whichever the person scrolls. */
function usePaneSync(): Record<Side, PreviewSync> {
  const [guard] = useState(leaderGuard)
  const [requests, setRequests] = useState<Record<Side, PreviewSync["request"]>>({ old: null, new: null })
  useEffect(() => guard.dispose, [guard])
  return useMemo(() => {
    const report = (from: Side) => ({ fraction }: SyncPosition) => {
      if (!guard.lead(from)) return
      const to: Side = from === "old" ? "new" : "old"
      setRequests(previous => ({ ...previous, [to]: { position: { fraction }, nonce: (previous[to]?.nonce ?? 0) + 1 } }))
    }
    return { old: { report: report("old"), request: requests.old }, new: { report: report("new"), request: requests.new } }
  }, [guard, requests])
}

/** A Markdown or HTML file's diff as each side renders, Before beside After, or one of them at a
 * time on a small screen. */
export default function RenderedDiff({ kind, client, query, old, next, draft }: RenderedDiffProps) {
  const small = useSmallScreen()
  const [shown, setShown] = useState<Side>("new")
  const sync = usePaneSync()
  const latest = useRef(query)
  latest.current = query
  const key = JSON.stringify(query)
  const sources = useMemo<Record<Side, PaneSource>>(
    () => ({ old: sideSource(client, latest.current, "old"), new: sideSource(client, latest.current, "new") }),
    [client, key]
  )
  const labels = sideLabels(query)
  const working = (query.target ?? "working") === "working"
  const title = query.path.split("/").at(-1) || query.path
  const texts: Record<Side, string> = { old, new: working ? draft ?? next : next }
  const pane = (side: Side) => (
    <RenderedPane
      key={side}
      kind={kind}
      title={title}
      label={`${side === "old" ? BEFORE : AFTER}${LABEL_SEPARATOR}${labels[side]}`}
      source={sources[side]}
      text={texts[side]}
      draft={side === "new" && working ? draft ?? undefined : undefined}
      sync={small ? undefined : sync[side]}
    />
  )
  if (small)
    return (
      <div className="flex min-h-0 flex-1 flex-col" data-testid="rendered-diff">
        <div className="flex shrink-0 justify-center border-b p-1">
          <ToggleGroup
            type="single"
            role="radiogroup"
            aria-label={SHOWN_SIDE}
            variant="outline"
            spacing={0}
            value={shown}
            onValueChange={(value) => {
              const chosen = SIDES.find((side) => side === value)
              if (chosen) setShown(chosen)
            }}
          >
            <ToggleGroupItem value="old" className={TOGGLE_OPTION}>{BEFORE}</ToggleGroupItem>
            <ToggleGroupItem value="new" className={TOGGLE_OPTION}>{AFTER}</ToggleGroupItem>
          </ToggleGroup>
        </div>
        {pane(shown)}
      </div>
    )
  return (
    <div className="flex min-h-0 flex-1" data-testid="rendered-diff">
      {pane("old")}
      <div className="w-px shrink-0 bg-border" />
      {pane("new")}
    </div>
  )
}

function RenderedPane({ kind, title, label, source, text, draft, sync }: {
  kind: RenderedKind
  title: string
  label: string
  source: PaneSource
  text: string
  draft: string | undefined
  sync: PreviewSync | undefined
}) {
  return (
    <section aria-label={label} className="flex min-h-0 min-w-0 flex-1 flex-col">
      <p className="shrink-0 truncate border-b px-3 py-1 text-xs text-muted-foreground">{label}</p>
      {text === "" ? (
        <p className="wb-empty">{NO_FILE}</p>
      ) : kind === "markdown" ? (
        <MarkdownPreview item={{ kind, title, source }} contents={text} sync={sync} />
      ) : (
        <PageFrame item={{ kind, title, source }} contents={draft} panel sync={sync} />
      )}
    </section>
  )
}
