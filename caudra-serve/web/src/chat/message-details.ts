import { formatElapsed } from "@/chat/clock"
import type { CountFact, RowFacts } from "@/chat/count-facts"
import { DETAIL_LABELS } from "@/chat/tools/model"
import { TURN_LABELS } from "@/chat/turn/facts"
import type { MessageItem } from "@/chat/types"

/** What a reply's or a thought's ⋮ says, each fact only where it is known:
 * the model that wrote it, its thinking level, and how long it took. */
export function messageDetails({ model, thinking }: Pick<MessageItem, "model" | "thinking">, tookMs?: number): RowFacts {
  const facts: CountFact[] = []
  if (model) facts.push({ label: TURN_LABELS.model, value: model })
  if (thinking) facts.push({ label: TURN_LABELS.thinking, value: thinking })
  if (tookMs !== undefined) facts.push({ label: DETAIL_LABELS.took, value: formatElapsed(tookMs) })
  return { facts }
}
