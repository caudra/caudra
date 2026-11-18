import { useCallback, useState } from "react"
import { KanbanIcon, LinkIcon, PinIcon } from "lucide-react"

import { Button } from "#web/components/ui/button"
import { usePhoneLayout } from "#web/hooks/use-mobile"
import { nodeOf } from "@/lib/node"
import type { Worktree } from "@/projects/api"
import { usePanel } from "#web/router"
import { projectsOf, sessionNode, useApp } from "@/store"
import type { workbenchClient } from "@/workbench/client"
import { selectedWorktree } from "@/workbench/model"
import { useWorkbenchClient, worktreeRefOf } from "#web/workbench/use-worktree"
import { boardApi, type NamedCards } from "@/board/api"
import { CardPicker } from "./card-picker"
import { useNamedCards } from "./use-board"

/** Opens `tree`'s board with a card open, showing it on a phone. */
function useOpenBoardCard(tree: Worktree) {
  const openBoardCard = useApp(state => state.openBoardCard)
  const phone = usePhoneLayout()
  const { setPanel } = usePanel()
  return (card: string) => {
    openBoardCard(worktreeRefOf(tree), card)
    if (phone) setPanel("chat")
  }
}

function CardChips({ named, tree }: { named: NamedCards; tree: Worktree }) {
  const open = useOpenBoardCard(tree)
  return named.cards.map(card => <button key={card.id} type="button" data-testid="linked-card" title={card.pinned ? `Pinned on ${card.title}` : `Linked to ${card.title}`}
    aria-label={`Open card ${card.title}`} onClick={() => open(card.id)}
    className="flex h-5 max-w-48 min-w-0 shrink items-center gap-1 rounded-full border px-1.5 text-[11px] leading-none text-muted-foreground hover:bg-accent hover:text-foreground">
    {card.pinned ? <PinIcon aria-hidden className="size-3 shrink-0" /> : <KanbanIcon aria-hidden className="size-3 shrink-0" />}
    <span className="truncate">{card.title}</span>
  </button>)
}

/** The cards a session is linked to, in its chat's header: none outside a worktree. */
export function SessionCards({ sessionId }: { sessionId: string }) {
  const tree = useApp(state => {
    const session = state.sessions[sessionId]
    return selectedWorktree(projectsOf(state, sessionNode(state, sessionId)), sessionId, session?.cwd ?? null, session?.instance)
  })
  return tree && <TreeSessionCards key={tree.id} tree={tree} sessionId={sessionId} />
}

function TreeSessionCards({ tree, sessionId }: { tree: Worktree; sessionId: string }) {
  const client = useWorkbenchClient(tree.id, nodeOf(tree), tree.instance)
  const read = useCallback(() => boardApi(client).sessionCards(sessionId), [client, sessionId])
  const named = useNamedCards(read, nodeOf(tree))
  if (!named?.cards.length) return null
  return <div className="flex min-w-0 shrink items-center gap-1" data-testid="session-cards"><CardChips named={named} tree={tree} /></div>
}

type CommitCardsProps = { client: ReturnType<typeof workbenchClient>; tree: Worktree; commit: string }

function useCommitCards({ client, tree, commit }: CommitCardsProps) {
  const read = useCallback(() => boardApi(client).commitCards(commit), [client, commit])
  return useNamedCards(read, nodeOf(tree))
}

/** The cards that pin `commit` or are linked to the session that made it, as
 * a line of a commit's hover card: none when there are none. */
export function CommitCardLine(props: CommitCardsProps) {
  const named = useCommitCards(props)
  if (!named?.cards.length) return null
  return <p className="flex flex-wrap items-center gap-1 text-muted-foreground" data-testid="commit-cards">Cards <CardChips named={named} tree={props.tree} /></p>
}

/** The cards that pin `commit` or are linked to the session that made it,
 * and a button to pin it on another, as a row of a commit's details. */
export function CommitCards(props: CommitCardsProps) {
  const { client, commit } = props
  const named = useCommitCards(props)
  const [picking, setPicking] = useState(false)
  const pinned = (id: string) => named?.cards.some(card => card.id === id && card.pinned) ?? false
  return <>
    <dt className="text-muted-foreground">Cards</dt>
    <dd className="flex min-w-0 flex-wrap items-center gap-1">
      {named && <CardChips named={named} tree={props.tree} />}
      <Button variant="ghost" size="xs" onClick={() => setPicking(true)}><LinkIcon />Link to card…</Button>
      {picking && <CardPicker client={client} title="Link commit to card" description="The card lists the commit under Pinned commits."
        linked={card => pinned(card.id)} link={(board, card) => board.addRef(card.id, { kind: "commit", value: commit })} close={() => setPicking(false)} />}
    </dd>
  </>
}
