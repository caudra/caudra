import type { Participant, Reaction, ReactionGroup, ViewedState } from "@/integrations/schema"

export const REACTIONS: { reaction: Reaction; emoji: string; name: string }[] = [
  { reaction: "thumbs_up", emoji: "👍", name: "Thumbs up" },
  { reaction: "thumbs_down", emoji: "👎", name: "Thumbs down" },
  { reaction: "laugh", emoji: "😄", name: "Laugh" },
  { reaction: "hooray", emoji: "🎉", name: "Hooray" },
  { reaction: "confused", emoji: "😕", name: "Confused" },
  { reaction: "heart", emoji: "❤️", name: "Heart" },
  { reaction: "rocket", emoji: "🚀", name: "Rocket" },
  { reaction: "eyes", emoji: "👀", name: "Eyes" },
]
export const VIEWED_BATCH_MS = 400

export type Overlay<T> = { signature: string; value: T }
export function overlayValue<T>(server: T, overlay: Overlay<T> | null): T {
  return overlay?.signature === JSON.stringify(server) ? overlay.value : server
}

export function toggleReaction(groups: ReactionGroup[], reaction: Reaction, login?: string): ReactionGroup[] {
  const current = groups.find(group => group.reaction === reaction)
  const on = !current?.viewer_reacted
  const next: ReactionGroup = {
    reaction, count: Math.max(0, (current?.count ?? 0) + (on ? 1 : -1)), viewer_reacted: on,
    users: login ? on ? [login, ...(current?.users ?? []).filter(user => user !== login)].slice(0, 3) : (current?.users ?? []).filter(user => user !== login) : current?.users ?? [],
  }
  return [...groups.filter(group => group.reaction !== reaction), next].filter(group => group.count > 0)
}

export function reactionTooltip(group: ReactionGroup, name: string, login?: string): string {
  const people = group.users.filter(user => user !== login).slice(0, group.viewer_reacted ? 2 : 3)
  if (group.viewer_reacted) people.unshift("You")
  const others = Math.max(0, group.count - people.length)
  if (others) people.push(`${others} ${others === 1 ? "other" : "others"}`)
  const names = people.length > 1 ? `${people.slice(0, -1).join(", ")}${people.length > 2 ? "," : ""} and ${people.at(-1)}` : people[0] ?? "Someone"
  return `${names} reacted with ${name}`
}

export function mergeCandidates(current: Participant[], candidates: Participant[], author: string | undefined, query: string): Participant[] {
  const unique = new Map<string, Participant>()
  for (const person of [...current, ...candidates]) {
    const key = `${person.team}:${person.login}`
    if (person.login !== author && !unique.has(key)) unique.set(key, person)
  }
  const needle = query.trim().toLocaleLowerCase()
  return [...unique.values()].filter(person => `${person.login} ${person.name ?? ""}`.toLocaleLowerCase().includes(needle))
}

export function labelColors(color: string | null) {
  if (!color || !/^[\da-f]{6}$/i.test(color)) return undefined
  const rgb = [0, 2, 4].map(offset => parseInt(color.slice(offset, offset + 2), 16) / 255).map(value => value <= 0.04045 ? value / 12.92 : ((value + 0.055) / 1.055) ** 2.4)
  const luminance = rgb[0]! * 0.2126 + rgb[1]! * 0.7152 + rgb[2]! * 0.0722
  return { backgroundColor: `#${color}`, color: luminance > 0.179 ? "#000000" : "#ffffff" }
}

export function viewedRange(paths: string[], last: string | null, path: string, shift: boolean): string[] {
  const start = last === null ? -1 : paths.indexOf(last)
  const end = paths.indexOf(path)
  return shift && start >= 0 && end >= 0 ? paths.slice(Math.min(start, end), Math.max(start, end) + 1) : [path]
}

export type ViewedEdit = { version: number; viewed: boolean }
export function settleViewed(edits: Record<string, ViewedEdit>, batch: Record<string, ViewedEdit>): Record<string, ViewedEdit> {
  return Object.fromEntries(Object.entries(edits).filter(([path, edit]) => batch[path]?.version !== edit.version))
}
export function viewedValue(server: ViewedState | undefined, edit: ViewedEdit | undefined): ViewedState {
  return edit ? edit.viewed ? "viewed" : "unviewed" : server ?? "unviewed"
}

export function toggleTask(text: string, offset: number): string {
  if (!Number.isInteger(offset) || offset < 0 || !/^\[[ xX]\]/.test(text.slice(offset))) return text
  return text.slice(0, offset + 1) + (text[offset + 1] === " " ? "x" : " ") + text.slice(offset + 2)
}
