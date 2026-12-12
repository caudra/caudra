import { UNTITLED } from "@/sessions/send-to"
import { SHORT_HASH } from "@/workbench/model"
import type { Board, BoardCard, BoardLane, CardCommit, CardRef } from "@/board/api"
import { boardSessions, filtering, LINK_HOW, shows, type BoardFilter } from "./model"

/** What copies of a card and of the board name, in the toast they share. */
export const COPIED_CARD = "Card"
export const COPIED_CARDS = "Cards"
export const COPIED_BOARD = "Board"
export const COPY_SOURCE = "board"
const SEPARATOR = " · "
const INDENT = "  "
const BLANK = ""

const sessionTitle = (title: string) => title || UNTITLED
const shortHash = (commit: string) => `\`${commit.slice(0, SHORT_HASH)}\``
const text = (lines: string[]) => lines.join("\n")

function refText(ref: CardRef): string {
  switch (ref.kind) {
    case "commit": return `commit ${shortHash(ref.value)}`
    case "branch": return `branch \`${ref.value}\``
    case "change_request": return ref.value
  }
}

/** The commits `made` in linked sessions, newest first, then those only pinned. */
function commitLines(card: BoardCard, made: CardCommit[]): string[] {
  const pinned = card.refs.filter(ref => ref.kind === "commit").map(ref => ref.value)
  const madeHere = new Set(made.map(item => item.commit))
  return [
    ...made.map(item => `- ${shortHash(item.commit)} ${pinned.includes(item.commit) ? "pinned, " : ""}made in ${sessionTitle(item.title)}`),
    ...pinned.filter(commit => !madeHere.has(commit)).map(commit => `- ${shortHash(commit)} pinned`),
  ]
}

function section(title: string, lines: string[]): string[] {
  return lines.length === 0 ? [] : [`### ${title}`, BLANK, ...lines]
}

/** `card` as Markdown, to paste into a chat, an issue, or a document. Only
 * the commits in `made` are listed as made in linked sessions, so a caller
 * that has not read them leaves them out. */
export function cardMarkdown(card: BoardCard, lanes: BoardLane[], made: CardCommit[] = []): string {
  const lane = lanes.find(item => item.id === card.lane)?.name
  const facts = [
    ...lane === undefined ? [] : [`Lane: ${lane}`],
    ...card.labels.length === 0 ? [] : [`Labels: ${card.labels.join(", ")}`],
    ...card.archivedAt === null ? [] : ["Archived"],
  ]
  const description = card.description.trimEnd()
  const blocks = [
    [`## ${card.title}`],
    facts.length === 0 ? [] : [facts.join(SEPARATOR)],
    description.trim() === "" ? [] : [description],
    section("Sessions", card.sessions.map(link => `- ${sessionTitle(link.title)} (${LINK_HOW[link.how].toLowerCase()})`)),
    section("Commits", commitLines(card, made)),
    section("References", card.refs.filter(ref => ref.kind !== "commit").map(ref => `- ${refText(ref)}`)),
  ]
  return `${blocks.filter(block => block.length > 0).map(text).join("\n\n")}\n`
}

/** Each of `cards` as {@link cardMarkdown} writes it, one after another. */
export function cardsMarkdown(cards: BoardCard[], lanes: BoardLane[]): string {
  return cards.map(card => cardMarkdown(card, lanes)).join("\n")
}

/** What `filter` keeps, in words, or null when it shows every card. */
function filterLine(filter: BoardFilter, cards: BoardCard[]): string | null {
  if (!filtering(filter)) return null
  const query = filter.query.trim()
  const session = boardSessions(cards).find(link => link.session === filter.session)
  const parts = [
    ...filter.labels.length === 0 ? [] : [`${filter.labels.length === 1 ? "label" : "labels"} ${filter.labels.join(", ")}`],
    ...query === "" ? [] : [`query "${query}"`],
    ...filter.session === null ? [] : [`session ${sessionTitle(session?.title ?? "")}`],
    ...filter.working ? ["working now"] : [],
    ...filter.archived ? ["including archived"] : [],
  ]
  return `Filtered: ${parts.join(SEPARATOR)}`
}

/** Every line of `block` indented to nest under a list item, blank lines left empty. */
function nested(block: string): string {
  return block.split("\n").map(line => line.trim() === "" ? BLANK : `${INDENT}${line}`).join("\n")
}

function boardCardItem(card: BoardCard): string {
  const labels = card.labels.length === 0 ? "" : ` [${card.labels.join(", ")}]`
  const archived = card.archivedAt === null ? "" : " (archived)"
  const links = [
    ...card.sessions.length === 0 ? [] : [`Sessions: ${card.sessions.map(link => sessionTitle(link.title)).join(", ")}`],
    ...card.refs.length === 0 ? [] : [`References: ${card.refs.map(refText).join(", ")}`],
  ].join(SEPARATOR)
  const blocks = [card.description.trimEnd(), links].filter(block => block.trim() !== "")
  return text([`- **${card.title}**${labels}${archived}`, ...blocks.flatMap(block => [BLANK, nested(block)])])
}

/** The cards of `board` that `filter` shows, by lane, as Markdown. Lanes
 * that show no card are left out while a filter hides cards. */
export function boardMarkdown(board: Board, name: string, filter: BoardFilter, working: (session: string) => boolean): string {
  const line = filterLine(filter, board.cards)
  const lanes = board.lanes.flatMap(lane => {
    const cards = board.cards.filter(card => card.lane === lane.id && shows(filter, card, working))
    return line !== null && cards.length === 0 ? [] : [[`## ${lane.name} (${cards.length})`, ...cards.map(boardCardItem)].join("\n\n")]
  })
  return `${[`# ${name} board`, ...line === null ? [] : [line], ...lanes].join("\n\n")}\n`
}
