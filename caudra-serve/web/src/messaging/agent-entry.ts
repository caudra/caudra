import type { Amount } from "#web/spaces/budget-entry"
import type { Entry, Lists, Said } from "#web/spaces/entry-field"
import { checkoutAt, type Project } from "@/projects/api"
import { GENERAL, type SpaceId } from "@/spaces/api"
import { READING_LIST } from "@/spaces/text"
import { validTopic } from "./memberships"

const NAME = /^[a-z\d][a-z\d-]{0,31}$/
const WHOLE = /^\d+$/
const BELOW = ".**"

/** What a field says, and whether the agent can be saved with what it holds. */
export interface Checked {
  said: Said
  ready: boolean
}
const say = (text: string, fixes: Said["fixes"] = []): Checked => ({ said: { text, fixes }, ready: true })
const wrong = (text: string, fixes: Said["fixes"] = []): Checked => ({ said: { text, fixes, wrong: true }, ready: false })
const use = (text: string) => ({ label: `Use ${text}`, take: text })

export function sayAgentName(text: string, taken: string[]): Checked {
  const name = text.trim().replace(/^@/, "")
  if (name === "") return say("Others write to it by this name. Without one they need its ID.")
  if (taken.includes(name)) return wrong(`Another agent is called @${name}.`)
  if (NAME.test(name)) return say(`Others write to it as @${name}.`)
  const right = name.toLowerCase().replace(/[^a-z\d]+/g, "-").replace(/^-|-$/g, "")
  return wrong("A name can have lowercase letters, digits and dashes.", NAME.test(right) ? [use(right)] : [])
}

const a = (name: string) => `${/^[aeiou]/i.test(name) ? "an" : "a"} ${name}`

/** What the folder at `text` means for an agent of the space `into`. `nameOf` names a space, null while there is only
 * General. `move` makes the agent in another space, null for one that has its space already. */
export function sayFolder(text: string, { projects, into, nameOf, move }: { projects: Project[]; into: SpaceId; nameOf: ((space: SpaceId) => string) | null; move: ((space: SpaceId) => void) | null }): Checked {
  const path = text.trim()
  if (path === "") return { ...say("Pick a project, or paste the path of a folder."), ready: false }
  if (!path.startsWith("/")) {
    const last = path.split("/").at(-1)
    const meant = projects.find(({ name }) => name === last)
    return meant ? wrong("Write the whole path of the folder.", [use(meant.root)]) : { ...say("Pick a project below, or write the whole path of a folder."), ready: false }
  }
  const project = checkoutAt(path, projects)?.project
  if (project === undefined) return say("This folder is in no project. The agent can still work there.")
  const [home = GENERAL] = project.spaces ?? []
  if (nameOf !== null && !(project.spaces ?? [GENERAL]).includes(into)) {
    return wrong(`This project belongs to ${nameOf(home)}.`, [
      { label: `Choose ${a(nameOf(into))} folder`, take: "" },
      ...(move ? [{ label: `Create in ${nameOf(home)} instead`, take: () => move(home) }] : []),
    ])
  }
  return say(path === project.root ? `The agent works in ${project.name}.` : `The agent works in a folder of ${project.name}.`)
}

/** What the model or the prompt profile `text` means. `none` says what an empty field does, and `about` what a known one is. */
export function sayChoice(text: string, { lists, thing, none, about, blocker }: { lists: Lists; thing: string; none: string; about: (entry: Entry) => string; blocker: (id: string) => string | undefined }): Checked {
  const id = text.trim()
  if (id === "") return say(none)
  if (!Array.isArray(lists)) return say(lists === "reading" ? READING_LIST : "")
  const known = lists.flatMap(({ entries }) => entries)
  const lower = id.toLowerCase()
  const entry = known.find((entry) => entry.id === id)
  const block = blocker(id)
  if (block !== undefined && entry) return wrong(`${block} blocks ${entry.name ?? id}.`)
  if (entry) return say(about(entry))
  const like = known.filter((entry) => entry.id.toLowerCase().includes(lower) || lower.startsWith(entry.id.toLowerCase()) || entry.name?.toLowerCase().includes(lower))
  const near = like.filter((entry) => blocker(entry.id) === undefined)
  const [other] = like
  if (near.length === 0) return wrong(other ? `${blocker(other.id)} blocks ${other.name ?? other.id}.` : `No ${thing} is called ${id}.`)
  return near.length === 1 ? wrong(`No ${thing} is called ${id}.`, near.map((entry) => use(entry.id))) : { ...say("Pick one below."), ready: false }
}

export const topicWords = (pattern: string) => (pattern.endsWith(BELOW) ? `All topics below ${pattern.slice(0, -BELOW.length)}` : pattern)

/** What the topic `text` means for an agent that listens to `topics`. A topic can stand for itself or for all below its
 * first words, which `add` takes. */
export function sayTopic(text: string, { topics, known, add }: { topics: string[]; known: string[]; add: (pattern: string) => void }): Checked {
  const topic = text.trim()
  if (topic === "") return say(topics.length > 0 ? "A post to one of these can start a run." : "Pick topics whose posts start it, or leave this empty.")
  const parent = topic.split(".").slice(0, -1).join(".")
  const ways = [
    { label: "This topic", pattern: topic },
    ...(parent && !topic.includes("*") ? [{ label: `All topics below ${parent}`, pattern: `${parent}${BELOW}` }] : []),
  ].filter(({ pattern }) => !topics.includes(pattern)).map(({ label, pattern }) => ({ label, take: () => add(pattern) }))
  if (!validTopic(topic, true)) {
    const right = topic.toLowerCase().replace(/[^a-z\d_-]+/g, ".").replace(/^\.|\.$/g, "")
    return wrong("Topics are lowercase words with dots between them.", validTopic(right) ? [use(right)] : [])
  }
  if (ways.length === 0) return { ...say("The agent already listens to this."), ready: false }
  if (topic.includes("*")) return { ...say("The agent listens to every topic that matches this, also to later ones.", [{ label: "Add it", take: () => add(topic) }]), ready: false }
  if (known.includes(topic)) return { ...say("What should it listen to?", ways), ready: false }
  if (known.some((name) => name.startsWith(topic))) return { ...say("Pick one below, or write the whole name."), ready: false }
  return { ...say("No topic has this name yet. The agent listens to it once there is one.", ways), ready: false }
}

/** The whole number in a field, undefined while it is empty and null while it holds anything else. */
export function readWhole(text: string, most = Number.MAX_SAFE_INTEGER): Amount {
  const written = text.trim()
  if (written === "") return { amount: undefined, said: null }
  if (!WHOLE.test(written) || Number(written) < 1) return { amount: null, said: { text: "Write a whole number, such as 20.", wrong: true } }
  return Number(written) > most ? { amount: null, said: { text: `This can be at most ${most}.`, wrong: true, fixes: [use(String(most))] } } : { amount: Number(written), said: null }
}
