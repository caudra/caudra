import { lazy, memo, Suspense, useContext, useMemo } from "react"

import { askAbout, attend, attendCall } from "#web/chat/attention"
import { isOpen, isUnstarted } from "@/chat/calls"
import { DelegatedCall } from "#web/chat/children/delegated-call"
import { BATCH_TOOL, isTool } from "@/chat/child-calls"
import { DELEGATING_TOOL } from "@/chat/children/standing"
import { toolCiteLabel } from "#web/chat/cite-source"
import { foldsAway, standsOut, useDensity } from "#web/chat/density"
import { headerDecisions } from "@/chat/decisions"
import { OpenFull } from "#web/chat/file-link"
import { useFoldOutOfSight } from "#web/chat/near"
import { useRowDetailsKey } from "#web/chat/row-details"
import { ChatRowMenu } from "#web/chat/row-menu"
import { STICKY_SCOPE } from "#web/chat/sticky"
import { endsTimeline } from "@/chat/timeline"
import { opensOutput } from "@/chat/shell-view"
import { OpenShell, useShellOf } from "#web/chat/shells/open-shell"
import { CallBody } from "#web/chat/tools/bodies/call"
import { placeOf } from "#web/chat/tools/bodies/registry"
import { ToolHeader } from "#web/chat/tools/header"
import { useHeldHeight } from "#web/chat/tools/held-height"
import { useOutputBox } from "#web/chat/tools/output-box"
import { boxedHeader, boxesOutput } from "@/chat/output-box"
import { foldsWithWork, frameOf, headerOf, isFailure, rowName, tierOf, toolDetails, type Tier } from "@/chat/tools/model"
import { refusalsOf } from "@/chat/tools/nested"
import { Nest, useNestingDepth } from "#web/chat/tools/nesting"
import { useEver, useOpen } from "@/chat/tools/pins"
import { ProvenanceNote } from "#web/chat/tools/provenance"
import { toolIcons } from "#web/chat/tools/icons"
import { toolEntry } from "@/chat/tools/registry"
import { ServicesContext, TranscriptContext, useShownItem, useTranscript } from "@/chat/transcript"
import type { ToolItem } from "@/chat/types"
import { Button } from "#web/components/ui/button"
import { documentMedia, mediaKey } from "@/media/model"
import { MediaRow } from "#web/media/row"
import { andMore } from "@/spaces/text"

export const REVIEW_APPROVAL = "Review"
/** A snippet can run into many limits. Its call shows this many cards for them, and counts the rest. */
const MOST_REFUSALS = 3
const RefusalCard = lazy(() => import("#web/spaces/refusal-card"))

/** The frame a call of `tier` draws: a batch that went as asked is a line
 * over its calls, the way a run of calls is, since each call speaks for
 * itself; one that failed or changed its arguments keeps its box. */
function rowFrame(call: ToolItem["call"], tier: Tier, depth: number): Tier {
  return tier === "card" && isTool(call, BATCH_TOOL) && !isFailure(call) && !call.revised ? "row" : frameOf(tier, depth)
}

/** A call in its tier: a line that opens on request, a card that shows its
 * body, or a window over what a running call prints. The reader's choice of
 * open or closed outlives the row. A card open only because it ran as a
 * window, a todo list, and answered questions fold as the session's density says, once out of
 * view; one open for what it is (a write, a diff, a call that `standsOut`)
 * never does. Its line only opens and closes it; `Open full` takes its
 * file or change to the workbench. Until the call starts, its card says what
 * the tool may do, not what this call does, so a row open by then closes
 * again where the call only reads. While it runs, and after that for as long
 * as it is the last row, its body never gets shorter. Under another row, or
 * as a batch that went well, it draws no box (`rowFrame`). While a shell
 * command's output box shows, the box's status line tells its time and how it
 * ended, and the header does not. */
export const ToolView = memo(function ToolView({ item }: { item: ToolItem }) {
  const { sessionId = "" } = useContext(ServicesContext)
  const depth = useNestingDepth()
  const transcript = useContext(TranscriptContext)
  const { call } = item
  const box = useOutputBox(boxesOutput(call), call.execution, item.id)
  const live = tierOf(call)
  const ranAsWindow = useEver(`${sessionId}:${item.key}:window`, live === "window") && live !== "window"
  const tier = ranAsWindow ? "card" : live
  const density = useDensity(sessionId)
  const folds = ((ranAsWindow && live === "row") || foldsWithWork(call)) && !standsOut(call)
  const { ref: awayRef, folded } = useFoldOutOfSight(useTranscript((state) => folds && foldsAway(state.turns, state.turns.owner[item.key], density)))
  const [open, setOpen] = useOpen(`${sessionId}:${item.key}`, tier !== "row", folded, !isUnstarted(call.execution))
  const boxed = open && box.held
  const header = useMemo(() => headerOf(call), [call])
  const parts = boxed ? boxedHeader(header) : header
  const last = useTranscript((state) => endsTimeline(state, item.key))
  const held = useHeldHeight(isOpen(call.execution) || last, call.attempt)
  const entry = toolEntry(call.structured?.card?.family, call.toolName)
  const output = call.structured?.output
  const place = open && output && !("deferred" in output) ? placeOf(output) : null
  const details = toolDetails(call, item.id)
  const shows = useShellOf(item.id) !== null && depth === 0 && opensOutput(call)
  const detailsKey = useRowDetailsKey(details, true)
  return (
    <section
      ref={awayRef}
      className={`tool ${STICKY_SCOPE}`}
      data-tier={tier}
      data-frame={rowFrame(call, tier, depth)}
      data-nested={depth > 0 || undefined}
      data-open={open}
      data-testid="tool-card"
      data-cite={toolCiteLabel(call.toolName)}
      data-tool={call.toolName ?? ""}
      data-status={call.execution}
      data-provenance={call.provenance}
      {...detailsKey.row}
    >
      <ToolHeader
        parts={parts}
        decisions={headerDecisions(item)}
        icon={toolIcons[entry.icon]}
        open={open}
        onToggle={() => setOpen(!open)}
        details={<ChatRowMenu rowKey={item.key} {...details} label={rowName(parts)} placement={depth === 0 ? "gutter" : "trailing"} {...detailsKey.control} />}
        action={
          call.execution === "awaitingApproval" ? (
            <Button type="button" size="xs" variant="outline" className="tool-action pointer-coarse:min-h-11" onClick={() => {
                const requestId = askAbout(transcript.get(), item.id)
                if (requestId === undefined) attendCall(item.id)
                else attend(requestId)
              }}>
              {REVIEW_APPROVAL}
            </Button>
          ) : (
            (shows || place) && (
              <>
                {shows && <OpenShell callId={item.id} />}
                {place && <OpenFull place={place} />}
              </>
            )
          )
        }
      />
      <Nest>
        {open && (
          <div ref={held} className="tool-body">
            <CallBody item={item} tier={tier} box={box} qualifier={header.qualifier} />
            <ProvenanceNote call={call} />
          </div>
        )}
      </Nest>
    </section>
  )
})

/** The call `id` names in the transcript around it, or the card of the child
 * it started, with what a space refused of it and the documents it made. */
export const ToolRow = memo(function ToolRow({ id }: { id: string }) {
  const item = useShownItem(id)
  if (item?.type !== "tool") return null
  const refused = refusalsOf(item.call)
  return (
    <>
      <DelegatedCall callId={item.call.toolName === DELEGATING_TOOL ? item.id : null} item={item}>
        <ToolView item={item} />
      </DelegatedCall>
      {refused.length > 0 && (
        <Suspense fallback={null}>
          {refused.slice(0, MOST_REFUSALS).map(({ refusal, text }) => <RefusalCard key={JSON.stringify(refusal)} refusal={refusal} text={text} />)}
          {refused.length > MOST_REFUSALS && <p className="px-2.5 text-xs text-muted-foreground" data-testid="refusals-more">{andMore(refused.length - MOST_REFUSALS)}</p>}
        </Suspense>
      )}
      {documentMedia(item.call.structured?.documents).map((document) => (
        <MediaRow key={mediaKey(document)} item={document} />
      ))}
    </>
  )
})
