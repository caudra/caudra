import { formatTokens } from "@/chat/turn/facts"
import type { LinkedNode } from "@/nodes/api"
import { PLACE_SEPARATOR } from "@/projects/api"
import { UNTITLED } from "@/sessions/send-to"
import { GENERAL, type Access, type AffectedSession, type Allowance, type ItemKind, type ItemSet, type LimitEdit, type Mode, type SpaceId, type SpacesView, type SpaceView } from "@/spaces/api"
import { divided, inherited, partOf, PARTS, pausedBy, SHELL, spaceOf, type Commands, type Part, type PartValues } from "@/spaces/model"
import type { BlockedCall, Budget, LimitPart, Period } from "@/spaces/refusal"

const LOCALE = "en"
const CENTS = new Intl.NumberFormat(LOCALE, { style: "currency", currency: "USD" })
const DOLLARS = new Intl.NumberFormat(LOCALE, { style: "currency", currency: "USD", maximumFractionDigits: 0 })
const COUNT = new Intl.NumberFormat(LOCALE)
/** A longer list names one less than this and counts the rest, unless it is asked for more. */
const MOST_NAMES = 3

export const CANCEL = "Cancel"
export const SAVE = "Save"
export const TRY_AGAIN = "Try again"
export const SPACE_CHANGED = "This space changed. Review it again before saving."
export const SPACE_GONE = "This space no longer exists."
export const WHO_THIS_AFFECTS = "Who this affects"
export const NOTHING_USED = "No open session has used anything this blocks."
export const HOLDS_FOR_OPEN = "This also holds for the sessions that are open now."
export const LINKED_SESSIONS = "Sessions on linked machines follow the same limits and are not listed here."
export const MACHINES_STOP = "Once you use spaces, this hub ends its sessions on these machines and opens no new ones, and its agents cannot use their computers:"
export const andMore = (count: number) => `and ${count} more`

export const SPACES = "Spaces"
export const SPACES_DETAIL = "What belongs to each space, what its agents may use, and what they spent."
export const BACK_TO_SPACES = "Back to spaces"
export const READING_SPACES = "Reading the spaces…"
export const SPACES_FAILED = "The spaces could not be loaded."
export const WHAT_SPACES_DO = "A space holds projects, notes and computers that belong together. Agents in it see nothing of other spaces, and you decide what they may use and spend."
export const everythingIn = (space: string) => `Everything is in ${space} until you create another space`
/** The limits of all spaces in one line, by their `summary`. `alone` is true while General is the only space. */
export const inEverySpace = (summary: string, alone: boolean) => `${summary || "Limits you set here hold"} in every space${alone ? ", including new ones" : ""}`
export const HOLDS_EVERYWHERE = "These limits hold in every space."
export const CHANGE_ON_HUB = "Change spaces on the hub that manages this machine."
export const managedBy = (hub: string) => `Managed by ${hub}`
export const CHOOSE_SPACE = "Choose a space"
/** Stands for the name of the picked space while the page does not hold it. */
export const PICKED_SPACE = "Picked space"
export const moreFor = (name: string) => `More actions for ${name}`

export const PAUSE = "Pause"
export const PAUSED = "Paused"
export const PAUSE_DETAIL = "This stops the work in it and in the spaces inside it. Nothing starts there until you resume it."
export const RESUME = "Resume"
export const pauseTitle = (space: string) => `Pause ${space}?`
export const pausedSpace = (space: string) => `Paused ${space}.`
export const pausedByText = (space: string) => `Paused by ${space}`
export const resumeNamed = (space: string) => `${RESUME} ${space}`
/** `around` is a paused space around `space`, which holds it still. */
export const resumedSpace = (space: string, around?: string) => `Resumed ${space}.${around === undefined ? "" : ` It stays paused while ${around} is.`}`
export const runningText = (count: number) => `${count} running`
export const waitingText = (count: number) => `${count} waiting`

export const HOW_SESSIONS_START = "How sessions start"
export const SESSIONS_START_IN = "New sessions start in"
export const MODE_NAMES: Record<Mode, string> = { ask: "Ask", auto: "Auto", yolo: "YOLO" }
export const MACHINE_DEFAULT = "The machine's default"
export const modeCapped = (machine: string, mode: Mode) => `${machine} limits this space to ${MODE_NAMES[mode]}.`
/** `space` is null while General is the only one. */
export const modeSaved = (space: string | null, mode: Mode | null) => `New sessions${space === null ? "" : ` in ${space}`} start in ${mode === null ? "the machine's default mode" : MODE_NAMES[mode]}.`

export const SAME_AS_ABOVE = "Same as above"
export const NO_LIMIT = "No limit"
export const CHANGE = "Change"
export const SHELL_GETS_AROUND = "An agent with shell on this machine runs as you and can get around its limits."
export const ALL_COMMANDS = "All commands"
export const ALL_COMMANDS_DETAIL = "Agents here can run any command except those you block below."
export const READ_ONLY_COMMANDS = "Read-only commands"
/** `several` is false while General is the only space, where every folder is open. */
export const readOnlyDetail = (several: boolean) => `Commands that only look, such as ls, cat, rg, git log and git diff${several ? ", in the folders this space may open" : ""}. Everything else is refused, also builds and tests.`
export const ONLY_READS_HERE = "Only read-only commands run here."
export const NO_COMMANDS = "No commands"
export const NO_COMMANDS_DETAIL = "Agents here cannot use shell on this machine. They can still run commands in computers."
const CHECKS_COMMANDS = "Caudra checks each command before it runs, but does not sandbox it."
export const READ_ONLY_GETS_AROUND = `${CHECKS_COMMANDS} Agents here can also change files on this machine, so they can still get around this limit.`
/** The projects that a limit of `space` on file changes means. The baseline means other ones in each space. */
function projectsHeldTo(view: SpacesView, space: SpaceView): string {
  if (!divided(view)) return "your projects"
  return space.parent === null ? "the projects of their space" : "the projects of this space"
}
export function readOnlyWarning(view: SpacesView, space: SpaceView): string | undefined {
  if (!space.writes) return undefined
  const limited = space.limits.changes_only_in_projects || inherited(view, space.id, "changes_only_in_projects").length > 0
  return limited ? `${CHECKS_COMMANDS} Agents here can also change files in ${projectsHeldTo(view, space)}, such as a script that you run later.` : READ_ONLY_GETS_AROUND
}

/** `outer` is a space around that allows no commands, which holds whatever is chosen here. */
export const stillNoCommands = (outer: string) => `${outer} allows no commands, so none run here either.`
/** A choice of commands takes the pattern `entry` from the tools, which `allowed` or blocked more of them than the shell. */
export const removesPattern = (entry: string, allowed: boolean) => `This removes ${entry} from ${partTitle("tools")}. Everything it ${allowed ? "allowed is blocked" : "blocked is allowed again"}.`
/** `calls` are the ones a space blocks one by one, which hold whatever else its commands may do. */
export const alsoBlocked = (calls: BlockedCall[]) => `Also blocked: ${listText(calls.map(commandText))}.`

export const ONLY_IN_PROJECTS = "Only in projects"
export const ONLY_IN_PROJECTS_HERE = "Agents here change files only in the projects of their space."
export const everywhereDetail = (several: boolean) => several ? "Agents here can change files in every folder this space may open." : "Agents can change files everywhere on this machine."
export const onlyInProjectsDetail = (view: SpacesView, space: SpaceView) =>
  `Agents${divided(view) && space.parent !== null ? " here" : ""} can change files only in ${projectsHeldTo(view, space)} and in the scratch directory. They can still read elsewhere.`
export const projectsOf = (space: string | null) => space === null ? "Your projects" : `Projects of ${space}`
const HOW_A_PROJECT_STARTS = "A repository becomes a project when you start a session in it. You can make any other folder one on the Projects page."
export const WHAT_IS_A_PROJECT = `Their worktrees count too. ${HOW_A_PROJECT_STARTS}`
export const noProjects = (space: string | null) => `${space === null ? "You have no project yet" : `${space} has no project`}, so agents can change files only in the scratch directory. ${HOW_A_PROJECT_STARTS}`
export const COMMANDS_CHANGE_ELSEWHERE = "Commands, MCP servers and plugins are not held to this. An agent with shell can still change files elsewhere, unless you also limit its commands."
export const SERVERS_CHANGE_ELSEWHERE = "MCP servers and plugins are not held to this."

export const limitsSaved = (space: string) => `Saved the limits of ${space}.`

export const ALLOW = "Allow"
export const BLOCK = "Block"
export const ALLOWED = "Allowed"
export const BLOCKED_HERE = "Blocked here"
export const ACCESS_FAILED = "Caudra could not check which spaces have access."
export const CHAT_MODELS_FAILED = "The chat models could not be loaded."
export function allowedIn(count: number, spaces: number): string {
  if (count === spaces) return "Allowed in every space"
  return count === 0 ? "Blocked in every space" : `Allowed in ${count} of ${spaces} spaces`
}
export const FOR_EVERY_SESSION = "This changes the limits for every session in this space and its inner spaces."
/** The button that allows `thing` again. The one for read-only commands says so, as it stands beside the one for all. */
export const allowIn = (space: string, thing?: Allowance) => `${ALLOW} ${thing && "read_only_commands" in thing ? `${inSentence(READ_ONLY_COMMANDS)} ` : ""}in ${space}`
export const blockIn = (space: string) => `${BLOCK} in ${space}`
export const BLOCKS_THE_TOOL = "This blocks the shell tool, not only this command."
export const openNamed = (space: string) => `Open ${space}`
export const blockedBy = (space: string) => `Blocked by ${space}`
export const removesEntry = (entry: string) => `This removes the entry ${entry}. Everything it blocked is allowed again.`

export const ONLY_THESE = "Only these"
export const ONLY_THESE_DETAIL = "Everything else is blocked, also what is added later."
export const ALL_EXCEPT_THESE = "All except these"
export const ALL_EXCEPT_THESE_DETAIL = "Everything else is allowed, also what is added later."
export const IN_THIS_LIMIT = "In this limit"
export const SEARCH_OR_TYPE = "Search or type a name"
export const TYPE_A_NAME = "Type a name"
export const SEARCH_OR_PASTE = "Search or paste a link"
export const PASTE_OR_TYPE = "Paste a link or type a website"
export const coveredBy = (entry: string) => `Covered by ${entry}`
export const alreadyCovers = (entry: string, name: string) => (entry === name ? `${name} is in the list already.` : `${entry} already covers ${name}.`)
export const READING_LIST = "Reading the list…"
export const LIST_FAILED = "The list could not be loaded."
export const TYPE_INSTEAD = "You can type names."

export const TOOL = "Tool"

export const IN_DOLLARS = "Dollars"
export const IN_TOKENS = "Tokens"
export const PER = "Per"
export const PERIOD_NAMES: Record<Period, string> = { day: "Day", week: "Week", month: "Month" }
export const NO_BUDGET_HERE = "Leave both empty for no budget here."
export const SLIGHTLY_OVER = "Replies that are already running may finish, so a space can go slightly over."
export const OFFLINE_SPENDING = "An offline machine can spend what remained when it last synced. Other machines can spend that amount too. Replies already running can finish."
export const NOT_DOLLARS = "Write the dollars as a number, such as 20 or 7.50."
export const NOT_TOKENS = "Write the tokens as a whole number, such as 5,000,000."
export const NO_TOKENS = "No model can run here."
export const NO_DOLLARS = "Only models that cost nothing can run here."

export const NEW_SPACE = "New space"
export const NEW_SPACE_INSIDE = "New space inside"
export const NAME = "Name"
export const INSIDE = "Inside"
export const INSIDE_HINT = "It follows the limits of the space it is in."
export const THEIR_SESSIONS_COME = "Their sessions, boards and notes come along, and so do memory collections that show only in them."
export const COMPUTERS_ONLY = "Commands only in computers"
export const COMPUTERS_ONLY_DETAIL =
  "Blocks the shell, the tools that change files on this machine, and MCP servers that run here or that you add later. Agents can still read files and make documents here, and run commands in computers."
export const COMPUTERS_ONLY_FAILED = `"${COMPUTERS_ONLY}" could not be loaded.`
export const PREFERENCES = "Include your general preferences"
export const PREFERENCES_DETAIL = "Agents here can read the notes in your default memory. They cannot change them."
export const STARTS_IN_YOLO = "New sessions here start in YOLO. You can change this in the limits."
export const CREATE_SPACE = "Create space"
export const createdSpace = (space: string) => `Created ${space}.`

export const RENAME = "Rename"
export const renameTitle = (space: string) => `${RENAME} ${space}`
export const renamedSpace = (before: string, after: string) => `Renamed ${before} to ${after}.`
export const MOVE = "Move"
export const MOVE_SPACE = "Move into another space…"
export const moveSpaceTitle = (space: string) => `${MOVE} ${space} into`
export const movedSpace = (space: string, into: string) => `Moved ${space} into ${into}.`
export const DELETE = "Delete…"
export const DELETE_SPACE = "Delete space"
export const DELETE_DETAIL = "Its projects, sessions, inner spaces and everything else in it move to the space you choose. Its limits and its budget go away. You cannot undo this."
export const MOVE_EVERYTHING_TO = "Move everything to"
export const deleteTitle = (space: string) => `Delete ${space}?`
export const deletedSpace = (space: string) => `Deleted ${space}.`

export const KIND_NAMES: Record<ItemKind, string> = {
  project: "Projects",
  memory: "Memory collections",
  computer: "Computers",
  browser_profile: "Browser profiles",
  agent: "Agents",
  topic: "Topics",
  app: "Apps",
  secret: "Saved secrets",
}
export const sharedWith = (spaces: string[]) => `Shared with ${listText(spaces)}`
export const COMPUTERS_AWAY = "The computers in this space are listed here once their machine is connected."
export const READING_CONTENTS = "Reading the contents…"
export const CONTENTS_FAILED = "The contents could not be loaded."
export const ADD = "Add"
export const ADD_ITEMS = "Add items"
export const addTitle = (space: string) => `Add to ${space}`
export const MOVE_OR_SHARE = "Move or share"
export const ADD_WAYS = { move: "Move here", share: "Share here" }
export const SEARCH_ITEMS = "Search items"
export const NO_ITEM = "No item matches."
export const NOTHING_TO_ADD = { move: "There is nothing to move here.", share: "There is nothing to share here." }
export const MOVE_ITEM = "Move to another space…"
export const moveItemTitle = (item: string) => `${MOVE} ${item} to`
export const movedItems = (items: string[], space: string) => `Moved ${listText(items)} to ${space}.`
export const ITS_SESSIONS_COME = "Its sessions, boards and notes come along, and so do memory collections that show only in it."
export const SHARE = "Share"
export const SHARE_ITEM = "Share with another space…"
export const ACCESS = "Access"
export const ACCESS_NAMES: Record<Access, string> = { use: "Can use", read: "Read only" }
export const notReadOnly = (kind: ItemKind) => `${KIND_NAMES[kind]} cannot be shared read only.`
export const SHARES_BROWSER = "Sharing a project also shares its own browser profile, with everything you are signed in to there."
export const shareItemTitle = (item: string) => `${SHARE} ${item} with`
export const sharedItems = (items: string[], space: string) => `Shared ${listText(items)} with ${space}.`
export const STOP_SHARING = "Stop sharing"
export const stopSharingTitle = (item: string, space: string) => `${STOP_SHARING} ${item} with ${space}?`
export const stoppedSharing = (item: string, space: string) => `Stopped sharing ${item} with ${space}.`
export const stopSharingWith = (space: string) => `${STOP_SHARING} with ${space}`

/** The field that asks for the space of a new thing. */
export const SPACE = "Space"
const ACCESS_SAID: Record<Access, string> = { use: "can use", read: "read only" }
/** Where a thing in a list is from: the space that shares it, or its own space and those it is shared with. */
export const fromSpace = (space: string, access: Access) => `From ${space}, ${ACCESS_SAID[access]}`
export const inAndSharedWith = (space: string, others: string[]) => (others.length === 0 ? space : `${space}, shared with ${listText(others)}`)
export const alsoInside = (space: string) => `Also inside ${space}:`
export const countIn = (count: number, space: string) => `${countText(count)} in ${space}`
export const moreElsewhere = (count: number) => `${countText(count)} more in other spaces`

export const USED_SO_FAR = "Used so far"
export const NOTHING_USED_YET = "No session has used anything here yet."
export const READING_USED = "Reading what was used and blocked…"
export const USED_FAILED = "What was used and blocked could not be loaded."
export const PAGES_OPENED = "Pages agents opened or fetched. What a page loads by itself is not listed."
export const INSIDE_COMPUTERS = "Sessions inside computers follow the same limits. What they used is not listed here."
export const notCounted = (machines: string[]) => `Work on ${listText(machines)} is not counted, so Caudra suggests no limits here.`
export const sessionsText = (count: number) => `${countText(count)} ${count === 1 ? "session" : "sessions"}`
export const FIRST_USED_IN = "First used in"
export const showAll = (count: number) => `Show all ${countText(count)}`
export const LATEST_COMMANDS = "Latest shell commands"
export const COMMANDS_NEVER_LIMIT = "These commands are shown for information. They never become a limit."
export const BLOCKED_LATELY = "Blocked lately"
export const NOTHING_BLOCKED = "No recent call is blocked here."
/** Stands before how long ago that was. */
export const LAST_ACTIVE = "last active"

export const REVIEW_LIMITS = "Review limits"
export const NOT_NOW = "Not now"
export const limitToUsed = (space: string) => `Limit ${space} to the tools it used?`
export const noNewTool = (space: string) => `The last five sessions in ${space} needed no new tool.`
/** `count` is never one, as Caudra's own tools are among them. */
export const suggestedTools = (count: number) => `The ${countText(count)} tools that Caudra suggests are at the top of the list. They include the tools that the apps of the space may call, and those Caudra needs to find other tools and to learn from your sessions.`
export const LIMITS_ONLY_TOOLS = "The list limits only tools. Other limits stay as they are. You can change them in Limits."
export const STOP_ASKING = "Stop asking (YOLO)"
export const stopAskingDetail = (space: string) => `New sessions in ${space} start in YOLO and use these tools without asking. Open sessions keep their mode.`

export const CHANGES = "Changes"
export const NO_CHANGES = "Nothing was changed here yet."
export const READING_CHANGES = "Reading the changes…"
export const CHANGES_FAILED = "The changes could not be loaded."
export const CHANGE_FAILED = "This change could not be loaded."
export const SHOW_OLDER = "Show older"
export const UNDO = "Undo"
export const UNDO_CHANGE = "Undo this change?"
export const UNDID = "Undid the change."

const PART_TITLES: Record<Part, string> = {
  tools: "Tools",
  commands: "Commands",
  changes_only_in_projects: "File changes",
  mcp_servers: "MCP servers",
  skills: "Skills",
  profiles: "Prompt profiles",
  websites: "Websites",
  connections: "Connections",
  repositories: "Repositories",
  "models.chat": "Chat models",
  "models.decisions": "Decision models",
  "models.embeddings": "Embedding models",
  "models.images": "Image models",
  provider_accounts: "Provider accounts",
  effort: "Highest effort",
  budget: "Budget",
}
/** The parts whose use an open session records, so the server knows who loses something. */
const RECORDED_PARTS: ReadonlySet<Part> = new Set(["tools", "mcp_servers", "models.chat", "models.decisions", "models.embeddings", "models.images"])
const PERIOD_NOW: Record<Period, string> = { day: "today", week: "this week", month: "this month" }

/** How the names of a part are written, where its list does not show it. */
const SPELLINGS: Partial<Record<Part, string>> = {
  tools: "Use * for any text, as in browser:*. A tool of an MCP server is written as mcp:github.list_issues.",
  websites: "example.com also covers docs.example.com.",
  "models.images": "Write a model with its provider, as in openai/gpt-image-2.5-flare. Use * for any text, as in openai/*.",
}

export const partTitle = (part: Part) => PART_TITLES[part]
export const spellingText = (part: Part) => SPELLINGS[part]
export const partInSpace = (part: Part, space: string) => `${partTitle(part)} in ${space}`
/** What the button that changes `part` is called, as every row has one. */
export const changePart = (part: Part) => `${CHANGE} ${partTitle(part)}`

/** What stands under a limit whose change takes nothing from an open session. */
export const quietText = (part: Part) => (RECORDED_PARTS.has(part) ? NOTHING_USED : HOLDS_FOR_OPEN)

/** `names` as "a, b and c", or as "a, b and 9 more" when there are more than `most`. */
export function listText(names: string[], most = MOST_NAMES): string {
  const words = names.length > most ? [...names.slice(0, most - 1), `${names.length - most + 1} more`] : names
  return words.length < 2 ? words.join() : `${words.slice(0, -1).join(", ")} and ${words.at(-1)}`
}

const dollars = (usd: number) => (Number.isInteger(usd) ? DOLLARS : CENTS).format(usd)
export const countText = (count: number) => COUNT.format(count)

function budgetText({ usd, tokens, per }: Budget): string {
  const amounts = [usd !== undefined && dollars(usd), tokens !== undefined && `${countText(tokens)} tokens`]
  return `${amounts.filter(Boolean).join(" or ")} a ${per}`
}

function setText(set: ItemSet, most?: number): string {
  if ("only" in set) return set.only.length === 0 ? "Nothing" : `Only ${listText(set.only, most)}`
  return set.except.length === 0 ? "Everything" : `All except ${listText(set.except, most)}`
}

const callText = ({ tool, scope }: BlockedCall) => `${tool} ${scope}`
/** A call under the title of the commands, which needs no word for the shell. */
const commandText = (call: BlockedCall) => (call.tool === SHELL ? call.scope : callText(call))
/** One thing a space blocks, as its limits write it: "shell", or "shell git push *". */
const thingText = (thing: Allowance) => ("read_only_commands" in thing ? inSentence(READ_ONLY_COMMANDS) : "call" in thing ? callText(thing.call) : thing.item)

function commandsText({ runs, blocked }: Commands, most?: number): string {
  if (runs === "none") return NO_COMMANDS
  const but = blocked.length > 0 && listText(blocked.map(commandText), most)
  if (runs === "all") return `All except ${but}`
  return but ? `${READ_ONLY_COMMANDS}, except ${but}` : READ_ONLY_COMMANDS
}

/** What one part of the limits says, in words. It names at most `most` entries. */
export function partWords(value: PartValues[Part], most?: number): string {
  if (typeof value === "string") return value
  if (value === true) return ONLY_IN_PROJECTS
  if ("runs" in value) return commandsText(value, most)
  return "per" in value ? budgetText(value) : setText(value, most)
}

/** What a space around another sets for a part of the limits: "Caudra: All except shell". */
export const setBy = ({ name }: SpaceView, value: PartValues[Part], most?: number) => `${name}: ${partWords(value, most)}`

/** `title` as it stands inside a sentence. "MCP servers" stays as it is. */
const inSentence = (title: string) => title.replace(/^[A-Z](?=[a-z])/, (letter) => letter.toLowerCase())

/** What a space holds and sets itself, in one line: the names of its projects, how sessions start and which parts it
 * limits. Its budget is left out, as what it spent stands beside this. */
export function spaceSummary({ limits, default_mode }: SpaceView, projects: string[]): string {
  const limited = PARTS.filter((part) => part !== "budget" && partOf(limits, part) !== undefined).map((part) => inSentence(partTitle(part)))
  return [listText(projects), default_mode && `starts in ${MODE_NAMES[default_mode]}`, limited.length > 0 && `limits ${limited.join(", ")}`].filter(Boolean).join(PLACE_SEPARATOR)
}

/** What a space spent of its budget, or this month without one: in dollars or, if that is zero, in tokens. */
export function spendText({ spent, limits: { budget } }: SpaceView): string {
  const usd = CENTS.format(spent.usd)
  const amounts = budget
    ? [budget.usd !== undefined && `${usd} of ${dollars(budget.usd)}`, budget.tokens !== undefined && `${countText(spent.tokens)} of ${countText(budget.tokens)} tokens`]
    : [spent.usd > 0 || spent.tokens === 0 ? usd : `${formatTokens(spent.tokens)} tokens`]
  return `${amounts.filter(Boolean).join(", ")} ${PERIOD_NOW[spent.per]}`
}

/** What `space` sets itself, which no space beside it gets. Null when it sets nothing. */
export function onlyIn(space: SpaceView): string | null {
  const own = [spaceSummary(space, []), space.limits.budget && spendText(space)].filter(Boolean)
  return own.length === 0 ? null : `Only in ${space.name}: ${own.join(PLACE_SEPARATOR)}`
}

/** What a space spent, of its budget where it has one, without the period. */
export function spentShort({ spent, limits: { budget } }: SpaceView): string {
  if (budget?.usd === undefined && budget?.tokens !== undefined) return `${formatTokens(spent.tokens)} of ${formatTokens(budget.tokens)}`
  const usd = spent.usd < 100 ? CENTS.format(spent.usd) : dollars(Math.round(spent.usd))
  return `${usd}${budget?.usd === undefined ? "" : ` of ${dollars(budget.usd)}`}`
}

/** What a change takes from an open session in the space at `path`, which a space still to be made does not have. */
export function affectedText({ name, loses, stops }: AffectedSession, path?: string): string {
  const session = `${name || UNTITLED}${path === undefined ? "" : ` in ${path}`}`
  return stops ? `${session} stops.` : `${session} loses ${listText(loses)}.`
}

type NamedPart = Exclude<LimitPart, "tool">
const NOUNS: Record<Extract<NamedPart, string>, string> = {
  website: "website",
  provider_account: "provider account",
  profile: "prompt profile",
  skill: "skill",
  mcp_server: "MCP server",
  connection: "connection",
  repository: "repository",
}
/** What a thing of `part` is called, as in the sentence of its refusal. */
const nounOf = (part: NamedPart) => (typeof part === "string" ? NOUNS[part] : "model")

/** One thing a space blocks, as a sentence names it: "the connection github", but only "shell" for a tool. */
export const namedThing = (thing: Allowance) => ("part" in thing && thing.part !== "tool" ? `the ${nounOf(thing.part)} ${thing.item}` : thingText(thing))

/** What the dialog says that allows or blocks one thing in a space. */
export interface ItemWords {
  /** The thing, as the limits write it. */
  item: string
  title: string
  action: string
  /** What the link to the limits says, where only a change of them helps. */
  link: string
  warning?: string
  saved: string
  /** Stands for `saved` when the limits said so already. */
  unchanged: string
}

const ALLOWING = { action: ALLOW, does: "allows", ofShell: SHELL_GETS_AROUND }
const BLOCKING = { action: BLOCK, does: "blocks", ofShell: BLOCKS_THE_TOOL }

/** What to know before `thing` is allowed or blocked. */
function warningOf(thing: Allowance, ofShell: string, view: SpacesView, space: SpaceView): string | undefined {
  if ("read_only_commands" in thing) return readOnlyWarning(view, space)
  return "part" in thing && thing.part === "tool" && thing.item === SHELL ? ofShell : undefined
}

function itemWords({ action, does, ofShell }: typeof ALLOWING, view: SpacesView, space: SpaceView, thing: Allowance): ItemWords {
  const item = thingText(thing)
  const named = namedThing(thing)
  const label = spaceLabel(view, space.id) ?? space.name
  return {
    item,
    title: `${action} ${named} in ${space.path}?`,
    action,
    link: openNamed(label),
    warning: warningOf(thing, ofShell, view, space),
    saved: `${label} ${does} ${named} now.`,
    unchanged: `${label} ${does} this already.`,
  }
}

export const allowWords = (view: SpacesView, space: SpaceView, allowance: Allowance) => itemWords(ALLOWING, view, space, allowance)
export const blockWords = (view: SpacesView, space: SpaceView, tool: string) => itemWords(BLOCKING, view, space, { part: "tool", item: tool })
export const limitWords = (view: SpacesView, space: SpaceView, edit: LimitEdit) => (edit.kind === "allow" ? allowWords(view, space, edit.allowance) : itemWords(BLOCKING, view, space, { part: edit.part, item: edit.item }))

/** What keeps the linked `machine` from following the space `id` as the hub has it: why it opens no sessions, and a pause
 * it has not heard of. */
export function machineNotes(view: SpacesView, id: SpaceId, { label, online, spaces }: LinkedNode): string[] {
  if (!spaces) return []
  const notes = spaces.blocked === null ? [] : [spaces.blocked]
  const paused = pausedBy(view, id)
  if (paused === null || (spaces.confirmed ?? 0) >= paused.revision) return notes
  return [...notes, online ? `Caudra is pausing this space. ${label} has not confirmed revision ${paused.revision} yet.` : `${label} is offline. It pauses this space when it connects.`]
}

const WEB_ACTOR = "web:"
const ACTORS: Record<string, string> = { cli: "Command line", tui: "Terminal" }

/** Who changed the spaces: a signed-in browser by its name, the user's own terminal, or Caudra itself. */
export function actorName(actor: string): string {
  return actor.startsWith(WEB_ACTOR) ? actor.slice(WEB_ACTOR.length) : (ACTORS[actor] ?? "Caudra")
}

/** What the space `id` is called: its name, or its path where another space has the same name. */
export function spaceLabel(view: SpacesView, id: SpaceId): string | undefined {
  const space = spaceOf(view, id)
  return space && (view.spaces.some((other) => other.id !== id && other.name === space.name) ? space.path : space.name)
}

/** What stands before a place in the space `space`: its label, or null for `unnamed` and for a space that is not known. */
export function spaceBefore(view: SpacesView | null, space: SpaceId | null | undefined, unnamed: SpaceId = GENERAL): string | null {
  return (view !== null && space && space !== unnamed && spaceLabel(view, space)) || null
}

/** `place` after the label of its space, as {@link spaceBefore} has it. */
export function placeInSpace(view: SpacesView | null, space: SpaceId | null | undefined, place: string): string {
  const label = spaceBefore(view, space)
  return label === null ? place : `${label}${PLACE_SEPARATOR}${place}`
}
