import type { ChatItem, NoticeItem } from "@/chat/types"

/** The tag the harness wraps what it shows a model in, which a reader does not need. */
const FRAMING = /^<\/?system-reminder>$/
const HEADING = /^#+\s*/
/** How many titles a stack of notices names before it counts the rest. */
const STACK_TITLES = 3
export const NOTICE_NOUN = "notice"
export const NOTICES_NOUN = "notices"
export const TITLE_SEPARATOR = ", "

/** An observation's lines without the harness's framing. */
function lines(text: string): string[] {
  return text.split("\n").filter((line) => !FRAMING.test(line.trim()))
}

/** An observation as a reader skims it: its first line, unmarked, then the rest. */
export function observationParts(text: string): { title: string; body: string } {
  const kept = lines(text)
  const first = kept.findIndex((line) => line.trim() !== "")
  if (first < 0) return { title: "", body: "" }
  return { title: kept[first].trim().replace(HEADING, ""), body: kept.slice(first + 1).join("\n").trim() }
}

/** Whether `item` is an observation with nothing to call out, which stacks
 * with the ones beside it: not toned, not carrying decisions, and closing no turn. */
export function quietObservation(item: ChatItem): item is NoticeItem {
  return item.type === "notice" && !!item.observation && (item.tone ?? "info") === "info" && !item.decisions?.length && item.ended === undefined
}

/** A stack of notices as its line reads: how many, the first few titles, and how many more. */
export function noticeStackSummary(titles: readonly string[]): { count: string; titles: string; more: number } {
  return {
    count: `${titles.length} ${titles.length === 1 ? NOTICE_NOUN : NOTICES_NOUN}`,
    titles: titles.slice(0, STACK_TITLES).join(TITLE_SEPARATOR),
    more: Math.max(0, titles.length - STACK_TITLES),
  }
}
