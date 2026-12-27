import { Button } from "#web/components/ui/button"
import { spaceBlock, type Answer, type PermissionAsk } from "@/headless/asks"
import { spaceOf } from "@/spaces/model"
import { blockIn, blockWords, spaceLabel } from "@/spaces/text"
import { spacesOn, useApp } from "@/store"

/** Offers to block the tool of `ask` in the whole space of its chat. Once that is saved, the call is rejected too. There is
 * no button where this server does not decide over that space. */
export function BlockInSpace({ sessionId, ask, answer }: { sessionId: string; ask: PermissionAsk; answer: Answer }) {
  const view = useApp((state) => spacesOn(state, state.sessions[sessionId]?.node))
  const askAboutLimit = useApp((state) => state.askAboutLimit)
  const block = spaceBlock(ask.toolCall)
  const reject = ask.options.find(({ kind }) => kind === "reject_once")
  const space = view?.managed_by === null && block ? spaceOf(view, block.space) : undefined
  if (!view || !block || !reject || !space) return null
  const action = blockIn(spaceLabel(view, space.id)!)
  const start = () => askAboutLimit({
    edit: { kind: "block", id: space.id, part: "tool", item: block.tool },
    words: blockWords(view, space, block.tool),
    saved: () => answer(ask.requestId, { outcome: { outcome: "selected", optionId: reject.optionId } }),
  })
  return (
    <Button size="sm" variant="outline" className="max-w-full @md:max-w-[50cqw]" title={action} onClick={start} data-testid="ask-block">
      <span className="truncate">{action}</span>
    </Button>
  )
}
