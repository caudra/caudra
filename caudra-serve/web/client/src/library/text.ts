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

/** `text` with its frontmatter `name` changed from `from` to `to`, which only a name still `from` follows. */
export function renamedFrontmatter(text: string, from: string, to: string): string {
  if (from === to) return text
  const [fence, ...lines] = text.split("\n")
  if (fence?.trimEnd() !== "---") return text
  let start = fence.length + 1
  for (const line of lines) {
    const content = line.trimEnd()
    if (content === "---") break
    if (content.startsWith("name:") && content.slice(5).trim().replace(/^["']+|["']+$/g, "") === from) {
      return `${text.slice(0, start)}name: ${to}${text.slice(start + content.length)}`
    }
    start += line.length + 1
  }
  return text
}

export const HOLDER_LABELS: Record<Holder["status"], string> = { current: "Current", pending: "Pending", failed: "Failed", offline: "Offline", withheld: "Withheld" }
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
export const KIND_LABEL = "Kind"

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
  own_entry: "This hub uses its own copy already.",
  skill_command_clash: "A skill and a command in the hub library cannot share a name.",
  stale_revision: "It changed since this page read it.",
  too_many: "The hub library is full.",
  too_large: "It is past the size limit.",
}
/** What the user reads of a refusal kind the server's own words say less plainly. */
export const refusalWords = (kind: string | undefined) => (kind === undefined ? undefined : REFUSALS[kind])

export const SOURCE_LABELS = { own: "Hub's own", library: "Library" } as const
export const SOURCE_DETAILS = {
  own: "One of this hub's own files. Editing it here edits the file.",
  library: "A copy the hub library keeps.",
} as const
export const ALL_NODES = "All managed nodes"
export const ALL_NODES_DETAIL = "Every node this hub manages gets it, nodes that link later too."
export const ALL_NODES_ON = "All managed nodes is on"
export const shareOwnTitle = (name: string) => `Send ${name} to all managed nodes?`
export const SHARE_OWN_DETAIL = "This is one of the hub's own entries. Every managed node will get a copy, including nodes that link later."
export const shareOwnCount = (count: number) => `This selection includes ${count} of the hub's own entries.`
export const THROUGH_ALL_NODES = "Through All managed nodes:"
export const allNodesSwitched = (name: string, on: boolean) => (on ? `${name} goes to every managed node.` : `${name} goes only to the nodes it was given.`)
export const STALE_SWITCH = "The library changed since this page read it, so the switch did not change. The page shows it as it is now. Try again."
const PROBLEMS: Record<string, string> = {
  symlink: "It is or holds a symbolic link, so the hub sends it to no node.",
  too_large: "It is past the size limit, so the hub sends it to no node.",
  invalid: "It does not load, so the hub sends it to no node.",
  name_clash: "The library keeps another entry of this name, which nodes get instead. Rename one to send this one.",
  skill_command_clash: "A skill and a command share this name, so the hub sends neither. Rename one.",
}
/** What a listed entry's problem says, short. */
export const problemWords = (problem: { kind: string; message: string }) => PROBLEMS[problem.kind] ?? problem.message
export const SHOW_CLASH = "Show the other entry"
export const DELETES_OWN_FILE = "Deletes its file on this hub."
export const deleteOwnHubDetail = (holders: readonly string[]) => `${DELETES_OWN_FILE} ${deleteHubDetail(holders)}`

export const selectEntry = (name: string) => `Select ${name}`
export const selectAllOf = (title: string) => `Select all ${title.toLowerCase()}`
export const selectedCount = (count: number) => `${count} selected`
export const CLEAR_SELECTION = "Clear"
export const IMPORT_FROM_NODES = "Import from nodes…"
export const UPLOAD_ENTRIES = "Upload…"
export const ADD_ALL_TO_HUB = "Add all to hub library…"

/** What a bulk action's button, dialog title, run button and detail say. */
export const BULK_WORDS = {
  assign: { button: "Assign…", title: "Assign entries", run: "Assign", detail: "The nodes you choose get each entry." },
  unassign: { button: "Unassign…", title: "Unassign entries", run: "Unassign", detail: "The nodes you choose lose each entry they were given." },
  all_nodes_on: { button: "All nodes on", title: "All managed nodes on", run: "Turn on", detail: "Every node this hub manages gets each entry." },
  all_nodes_off: { button: "All nodes off", title: "All managed nodes off", run: "Turn off", detail: "Each entry goes only to the nodes it was given." },
  delete: { button: "Delete…", title: "Delete entries", run: "Delete", detail: "Each holder loses each entry now." },
} as const
export const CHOOSE_HOLDERS = "Choose at least one node."
export const WORKING = "Working…"
export const BULK_WAIT = "This stays open until the hub answers."
export const STALE_BULK = "The library changed since this page read it, so nothing changed. The page shows it as it is now. Try again."
export const FILE_DELETED = "Its file on this hub is deleted."
export const BULK_OUTCOMES = { done: "Done", failed: "Failed" } as const
export const bulkSummary = (done: number, failed: number) => [done > 0 ? `${done} done` : "", failed > 0 ? `${failed} failed` : ""].filter(Boolean).join(", ")
export const NO_MANAGED_NODES = "This hub manages no node yet."
export const NOT_MANAGED_NODE = "This hub does not manage this node."

export const IMPORT_TITLE = "Import from nodes"
export const IMPORT_WIZARD_DETAIL = "The hub library keeps a copy of each entry you choose. Each node keeps its own."
export const IMPORT_STEPS = { nodes: "Nodes", entries: "Entries", clashes: "Clashes", options: "Options", results: "Results" } as const
export const NO_LIBRARY_READ = "This node's Caudra cannot list its skills and prompts from here."
export const READING_NODES = "Reading each node…"
export const CHECKING = "Checking…"
export const SEARCH_ENTRIES = "Search entries"
export const IN_LIBRARY = "In the library"
export const NO_OWN_ENTRIES = "None of its own."
export const NO_CLASHES = "No clashes. Every entry keeps its name."
export const CLASH_CHOICES = { skip: "Skip", replace: "Replace", rename: "Rename" } as const
export const FOR_EVERY_CLASH = "For every clash"
export const NEW_NAME = "New name"
export const clashWithLibrary = (name: string) => `The hub library has ${name}.`
export const clashWithOwn = (name: string) => `This hub has its own ${name}.`
export const clashWithNode = (label: string, name: string) => `${label} also has ${name}.`
export const NAME_IN_TARGET = "There is already an entry of this name."
export const NAME_IN_BATCH = "Another entry here has this name."
export const REPLACED_TWICE = "Only one entry can replace it."
export const REPLACE_OTHER_KIND = "Only an entry of the same kind can replace it."
export const ALSO_ASSIGN = "Also assign to"
export const ASSIGN_TO = "Assign to"
export const ALSO_ASSIGN_DETAIL = "Once the entries are in, these get each one."
export const ASSIGN_AFTER_DETAIL = "Once the entries are in, the hub library gives each to these."
export const importCount = (count: number) => (count === 1 ? "Import 1 entry" : `Import ${count} entries`)
export const RUN_WAIT = "This stays open until every entry is done."
export const RUN_STOPPED = "Stopped before this entry."
export const RUN_OUTCOMES = { created: "Added", replaced: "Replaced", skipped: "Skipped", failed: "Failed" } as const
export type RunOutcome = keyof typeof RUN_OUTCOMES
export const runSummary = (counts: Partial<Record<RunOutcome, number>>) =>
  Object.entries(counts).filter(([, count]) => count !== undefined && count > 0).map(([outcome, count]) => `${count} ${RUN_OUTCOMES[outcome as RunOutcome].toLowerCase()}`).join(", ")
export const RUNNING = "Running…"
export const ASSIGNMENTS = "Assignments"
export const NEXT = "Next"

export const UPLOAD_TITLE = "Upload skills and prompts"
export const UPLOAD_DETAIL = "Upload files, a folder, or a .zip. Nothing is saved until you review it."
export const UPLOAD_STEPS = { pick: "Files", review: "Review", results: "Results" } as const
export const DROP_HERE = "Drop files, a folder or a .zip here"
export const CHOOSE_FILES = "Choose files"
export const CHOOSE_FOLDER = "Choose folder"
export const UNPACKING = "Reading the upload…"
export const NOTHING_UNPACKED = "The upload holds no skill, system prompt or command."
export const SAVE_TO = "Save to"
export const HUB_LIBRARY_TARGET = "Hub library"
export const nodeTarget = (label: string) => `${label}, its own`
export const includeEntry = (name: string) => `Include ${name}`
export const GUESSED = "Kind guessed"
export const skippedFiles = (count: number) => (count === 1 ? "1 file not used" : `${count} files not used`)
export const REPLACE_IT = "Replace it"
export const saveCount = (count: number) => (count === 1 ? "Save 1 entry" : `Save ${count} entries`)
