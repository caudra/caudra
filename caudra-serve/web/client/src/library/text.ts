import { HUB_PREFIX, type Holder, type LibraryKind } from "@/library/api"

export const LIBRARY_TITLE = "Skills & prompts"
export const NODE_LIBRARY_DETAIL = "This node's skills, system prompts and commands. The hub's copies load beside its own as hub:<name>."
export const HUB_LIBRARY_DETAIL = "Skills, system prompts and commands this hub keeps and gives to nodes and to itself. A holder loads one as hub:<name>, beside its own of the same name."
export const LOADING_LIBRARY = "Loading skills and prompts…"
export const LIBRARY_UNSUPPORTED = "This node runs a Caudra too old to manage its skills and prompts from here."
export const LIBRARY_READ_ONLY = "This node lets this page read its skills and prompts but not change them."
export const STALE_LIBRARY = "The entry changed since this page read it, so nothing changed. The page shows it as it is now."
export const STALE_ENTRY = "This entry changed since you opened it, so nothing was saved. Reload to see it as it is now. Reloading drops your changes."

export const KIND_TITLES: Record<LibraryKind, string> = { skills: "Skills", profiles: "System prompts", commands: "Commands" }
export const KIND_NOUNS: Record<LibraryKind, string> = { skills: "skill", profiles: "system prompt", commands: "command" }
export const KIND_DETAILS: Record<LibraryKind, string> = {
  skills: "A skill is a folder with a SKILL.md and any files it uses.",
  profiles: "A system prompt profile replaces the prompt a session starts with.",
  commands: "A command is a prompt a session runs as /<name>.",
}
export const OWN_SECTION = "This node's own"
export const HUB_SECTION = "From the hub"
export const BUILTIN_SECTION = "Builtin"
export const NO_OWN = "None yet."
export const NO_HUB = "The hub gives this node none."
export const NO_BUILTIN = "None."
export const NO_HUB_ENTRIES = "None yet. Create one, or import one from a node."
export const NO_MATCH = "Nothing matches."
export const SEARCH_LIBRARY = "Search skills and prompts"
export const SYMLINK = "Linked"
export const SYMLINK_DETAIL = "It is or holds a symbolic link, so only the node changes it."
export const PROBLEM = "Not loaded"

export const NEW = "New"
export const EDIT = "Edit"
export const VIEW = "View"
export const DELETE = "Delete"
export const CANCEL = "Cancel"
export const SAVE = "Save"
export const SAVING = "Saving…"
export const RELOAD = "Reload"
export const REFRESH = "Refresh"
export const CONTINUE = "Continue"
export const COPY_TO_NODES = "Copy to nodes…"
export const ADD_TO_HUB = "Add to hub library"
export const ADD = "Add"
export const VIEW_ON_HUB = "View on hub"
export const IMPORT = "Import"
export const IMPORT_FROM_NODE = "Import from a node"
export const actionsFor = (name: string) => `Actions for ${name}`
export const newEntryTitle = (kind: LibraryKind) => `New ${KIND_NOUNS[kind]}`
export const editEntryTitle = (name: string) => `Edit ${name}`

export const NAME = "Name"
export const FILES = "Files"
export const FILE_PATH = "File path"
export const ADD_FILE = "Add file"
export const RENAME_FILE = "Path of the open file"
export const DELETE_FILE = "Delete file"
export const UPLOAD = "Upload"
export const DOWNLOAD = "Download"
export const EXECUTABLE = "Executable"
export const LOADING_ENTRY = "Loading the entry…"
export const binaryFile = (size: number) => `Binary file, ${size} bytes. Download it to look inside.`
export const fileActions = (path: string) => `Actions for ${path}`

const PROFILE_NAME = /^[A-Za-z0-9_-]{1,64}$/
const RESERVED_PROFILE = "builtin"
const MAX_NAME_BYTES = 128
const REFUSED_CHARACTERS = /[/\\:\p{Cc}]/u
const encoder = new TextEncoder()
export const NAME_REQUIRED = "Enter a name."
export const INVALID_PROFILE_NAME = "Use 1 to 64 letters, digits, - or _. The name builtin is taken."
export const INVALID_ENTRY_NAME = "Use at most 128 bytes, without / \\ or :, not starting with . and not ending in a space or ."
export const PATH_REQUIRED = "Enter a path."
export const INVALID_PATH = "Use a relative path without empty, . or .. parts, \\ or :."
export const PATH_TAKEN = "Another file has this path."
export const SKILL_FILE_REQUIRED = "A skill needs its SKILL.md."

/** Why `name` cannot name an entry of `kind`, or null when it may. The node checks again on save. */
export function nameProblem(kind: LibraryKind, name: string): string | null {
  if (name === "") return NAME_REQUIRED
  if (kind === "profiles") return PROFILE_NAME.test(name) && name !== RESERVED_PROFILE ? null : INVALID_PROFILE_NAME
  const fits = encoder.encode(name).length <= MAX_NAME_BYTES && !REFUSED_CHARACTERS.test(name) && !name.startsWith(".") && !/[ .]$/.test(name)
  return fits ? null : INVALID_ENTRY_NAME
}

/** Why `path` cannot be a skill file's path beside `others`, or null when it may. */
export function pathProblem(path: string, others: readonly string[]): string | null {
  if (path === "") return PATH_REQUIRED
  const parts = path.split("/")
  if (path.startsWith("/") || /[\\:]/.test(path) || parts.some((part) => part === "" || part === "." || part === "..")) return INVALID_PATH
  return others.some((other) => other === path || other.startsWith(`${path}/`) || path.startsWith(`${other}/`)) ? PATH_TAKEN : null
}

/** The name an entry's frontmatter or path starts with for a new entry of each kind. */
export const NEW_NAMES: Record<LibraryKind, string> = { skills: "new-skill", profiles: "new-profile", commands: "new-command" }
export const SKILL_FILE = "SKILL.md"
const TEMPLATES: Record<LibraryKind, (name: string) => string> = {
  skills: (name) => `---\nname: ${name}\ndescription: What this skill does and when to use it.\n---\n\nThe steps the agent follows.\n`,
  profiles: () => "---\ndescription: What this system prompt is for.\n---\n\nYou are a careful coding agent.\n",
  commands: () => "---\ndescription: What this command does.\n---\n\nThe prompt this command sends. $ARGUMENTS\n",
}
/** The one file a new entry of `kind` starts with. */
export const templateText = (kind: LibraryKind) => TEMPLATES[kind](NEW_NAMES[kind])
export const templatePath = (kind: LibraryKind) => (kind === "skills" ? SKILL_FILE : `${NEW_NAMES[kind]}.md`)

const FRONTMATTER_NAME = /^(---\r?\n(?:.*\r?\n)*?)name:[ \t]*(.*?)[ \t]*(\r?\n)/
/** `text` with its frontmatter `name` changed from `from` to `to`, which only a name still `from` follows. */
export function renamedFrontmatter(text: string, from: string, to: string): string {
  const match = FRONTMATTER_NAME.exec(text)
  if (match === null || /\n---/.test(match[1]!.slice(3)) || match[2]!.replace(/^["']|["']$/g, "") !== from) return text
  return `${match[1]}name: ${to}${match[3]}${text.slice(match[0].length)}`
}

export const HOLDER_LABELS: Record<Holder["status"], string> = { current: "Current", pending: "Pending", failed: "Failed", offline: "Offline" }
export const THIS_HUB = "This hub"
export const holderText = (label: string, holder: Holder) => `${label}: ${HOLDER_LABELS[holder.status]}${holder.error ? `. ${holder.error}` : ""}`
export const heldBy = (count: number) => (count === 0 ? "No holder" : count === 1 ? "1 holder" : `${count} holders`)
export const hubName = (name: string) => `${HUB_PREFIX}${name}`
/** What This hub's row of Manage nodes says of one library entry. */
export const hubLibraryWords = (name: string) => ({
  review: { on: `Give ${name} to this hub`, off: `Take ${name} off this hub` },
  result: { on: "On this hub", off: "Off this hub" },
})
/** The holders a change gave the entry that keep their own of its kind and name too. */
export const sameNameWarning = (holder: string, name: string) => `${holder} also has its own ${name}; both stay, the hub copy is ${hubName(name)}.`

export const deleteTitle = (name: string) => `Delete ${name}?`
export const DELETE_OWN_DETAIL = "Its files are gone from the node, and new sessions no longer find it."
export const deleteHubDetail = (holders: readonly string[]) =>
  holders.length === 0 ? "No node holds it." : `${holders.join(", ")} lose${holders.length === 1 ? "s" : ""} it now.`
export const created = (name: string) => `Created ${name}.`
export const saved = (name: string) => `Saved ${name}.`
export const deleted = (name: string) => `Deleted ${name}.`
export const imported = (name: string) => `Added ${name} to the hub library.`

export const FIRST_SKILL_TITLE = "Start a skills folder?"
export const firstSkillDetail = (path: string | null) =>
  `This node has no ${path ?? "skills folder of its own"} yet. Saving makes it, and from then on the node reads its own skills only from there. Skills it read from .claude/skills or .agents/skills stop loading, so move any you keep there first.`

export const ADD_TO_HUB_DETAIL = "The hub keeps a copy it can give to nodes and to itself. This node keeps its own."
export const HUB_NAME_LABEL = "Name in the hub library"
export const IMPORT_DETAIL = "The hub keeps a copy of one of the node's own entries. The node keeps its own."
export const NODE_LABEL = "Node"
export const KIND_LABEL = "Kind"
export const ENTRY_LABEL = "Entry"
export const NOTHING_TO_IMPORT = "This node has none of its own."
export const CHOOSE_ENTRY = "Choose an entry."

export const copyTitle = (name: string) => `Copy ${name} to nodes`
export const COPY_DETAIL = "Each node gets a copy of its own. Where a node has its own entry of this name, the copy replaces it."
export const COPY_STEPS = { targets: "Nodes", review: "Review", results: "Results" } as const
export const WILL_REPLACE = "Replaces its own"
export const WILL_CREATE = "New on this node"
export const COPY = "Copy"
export const COPYING = "Copying…"
export const COPY_WAIT = "This stays open until every node answers."
export const COPY_STOPPED = "The copy stopped before it reached this node."
export const BACK = "Back"
export const DONE = "Done"
export const READING_TARGETS = "Reading each node…"
export const NO_TARGETS = "No other node is paired with this server."
export const NO_LIBRARY_WRITE = "This node's Caudra cannot change its skills and prompts from here."
export const NEW_SKILLS_FOLDER = "Starts its skills folder, so skills it read from .claude/skills or .agents/skills stop loading."
export const COPY_OUTCOMES = { created: "Created", replaced: "Replaced", failed: "Failed", skipped: "Skipped" } as const
export const copySummary = (counts: Partial<Record<keyof typeof COPY_OUTCOMES, number>>) =>
  Object.entries(counts).filter(([, count]) => count !== undefined && count > 0).map(([outcome, count]) => `${count} ${COPY_OUTCOMES[outcome as keyof typeof COPY_OUTCOMES].toLowerCase()}`).join(", ")

const REFUSALS: Record<string, string> = {
  exists: "An entry of this name already exists.",
  name_conflict: "The hub library already keeps one of this kind and name.",
  hub_entry: "The hub keeps this entry. Change it in the hub library.",
  not_managing: "This server does not manage this node.",
  unknown_entry: "The hub library no longer keeps this entry.",
  node_reply: "The node answered with an entry the hub could not read.",
}
/** What the user reads of a refusal kind the server's own words say less plainly. */
export const refusalWords = (kind: string | undefined) => (kind === undefined ? undefined : REFUSALS[kind])
