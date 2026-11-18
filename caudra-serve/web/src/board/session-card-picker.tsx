import { nodeOf } from "@/lib/node"
import type { Worktree } from "@/projects/api"
import { useWorkbenchClient } from "#web/workbench/use-worktree"
import { CardPicker } from "./card-picker"

/** Picks a card of `tree`'s board to link session `session` to. */
export default function SessionCardPicker({ tree, session, close }: { tree: Worktree; session: string; close: () => void }) {
  const client = useWorkbenchClient(tree.id, nodeOf(tree), tree.instance)
  return <CardPicker client={client} title="Link session to card" description="The card lists the session and the commits it makes."
    linked={card => card.sessions.some(link => link.session === session)} link={(api, card) => api.linkSession(card.id, session)} close={close} />
}
