import { useCallback, useMemo } from "react"
import { Text } from "react-native"
import { fetchOverview } from "@/home/api"
import { dirty, NOTES, readCheckout, readReview, type Checkout } from "@/receipt/review"
import { useApp } from "@/store"
import { workbenchClient } from "@/workbench/client"
import { summarized } from "@/workbench/summary"
import type { Worktree } from "@/projects/api"
import type { NodeId } from "@/lib/node"
import type { ServerConnection } from "~/servers/connection"
import { DetailRow } from "~/ui/detail-row"
import { Notice } from "~/ui/notice"
import { ReceiptFile } from "./files"
import { useRead } from "./read"
import { reviewSections } from "./review"
import type { ScreenSection } from "~/ui/section-scroll"

const RECENT_COMMITS = 20
const FACTS = { branch: "Branch", revision: "Revision", upstream: "Upstream", commit: "Session commit" }

function sameCheckout(a: Checkout, b: Checkout) {
  return !!a.head && a.head === b.head && a.branch === b.branch && b.status.branch === a.branch
}

function GroupFiles({ git, local, draft }: { git: ReturnType<typeof workbenchClient>; local: Checkout; draft: (text: string) => void }) {
  const { status } = local
  async function verifyHead() {
    if (!local.head) throw new Error(NOTES.noRevision)
    if (!sameCheckout(local, await readCheckout(git))) throw new Error(NOTES.moved)
  }
  return <>
    <Text className="text-muted-foreground">{dirty(status) ? NOTES.working : NOTES.none}</Text>
    {(["conflicts", "staged", "unstaged", "untracked"] as const).map(group => status[group].map(file =>
      <ReceiptFile key={`${group}:${file.path}`} path={file.path} label={`${file.path} · ${group}`} revision={`${local.head}, uncommitted, ${group}`} draft={draft} load={async () => {
        await verifyHead()
        const query = { target: group === "staged" ? "staged" as const : "working" as const, path: file.path, from: file.from }
        if (summarized(file.path)) {
          const { text } = await git.summary(query)
          await verifyHead()
          return { edits: [], incomplete: false, summary: text }
        }
        const { value } = await git.diff(query)
        await verifyHead()
        return { edits: value.structure ? [{ before: value.old, after: value.new, structure: value.structure }] : [], incomplete: !value.structure }
      }} />))}
    {status.truncated && <Notice tone="warning" text={NOTES.truncated} />}
  </>
}

export function useCheckoutSections({ connection, tree, node, session, revision, draft }: {
  connection: Pick<ServerConnection, "request">; tree: Worktree | null; node: NodeId; session: string; revision: string; draft: (text: string) => void
}): ScreenSection[] {
  const id = tree?.id
  const instance = tree?.instance
  const git = useMemo(() => id ? workbenchClient(id, { node, instance, fetch: connection.request, token: () => null }) : null, [connection, node, instance, id])
  const forge = useApp(state => state.integrationsClient)
  const snapshot = useRead(useCallback(async () => git && readCheckout(git), [git, revision]))
  const overview = useRead(useCallback(async () => id ? fetchOverview(connection.request, { node, instance }, { worktree: id }, RECENT_COMMITS) : null, [connection, node, instance, id, revision]))
  const commit = overview?.value?.commits.find(commit => commit.origin?.session === session)
  const local = snapshot?.value
  const verified = useRead(useCallback(async () => {
    if (!local || !git) return null
    const review = await readReview(forge, local)
    if (!review.checks?.length) return { review, local }
    const current = await readCheckout(git)
    if (!sameCheckout(local, current)) {
      return { review: { ...review, stale: NOTES.moved }, local }
    }
    return { review: dirty(current.status) ? { ...review, stale: NOTES.edits } : review, local: current }
  }, [forge, git, local]))
  if (!git) return []
  if (!local) return [{ key: "checkout", title: NOTES.checkout, body: <Notice tone={snapshot?.error ? "danger" : "info"} text={snapshot?.error ? `${NOTES.unknownCheckout} · ${snapshot.error}` : NOTES.loadingCheckout} /> }]
  const current = verified?.value?.local ?? local
  const { upstream } = current
  return [{ key: "checkout", title: NOTES.checkout, body: <>
    <DetailRow label={FACTS.branch} value={local.branch ?? NOTES.detached} />
    <DetailRow label={FACTS.revision} value={local.head ?? NOTES.noRevision} />
    <DetailRow label={FACTS.upstream} value={upstream ? `${upstream.ahead} ahead, ${upstream.behind} behind ${upstream.name}` : NOTES.noUpstream} />
    {commit && <DetailRow label={FACTS.commit} value={`${commit.id} · ${commit.summary}`} />}
  </> }, { key: "uncommitted", title: NOTES.uncommitted, body: <GroupFiles key={`${id}:${revision}`} local={current} git={git} draft={draft} /> },
  ...(verified?.value ? reviewSections(verified.value.review, draft) : [{ key: "pr", title: NOTES.pr, body: <Notice tone={verified?.error ? "danger" : "info"} text={verified?.error ? `${NOTES.checks}: ${NOTES.unknown} · ${verified.error}` : NOTES.loadingPr} /> }])]
}
