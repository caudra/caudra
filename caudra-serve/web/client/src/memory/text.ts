import type { BulkOutcome, MemberOutcome, MemoryCollection, MemoryTarget, NoteOrigin } from "@/memory/api"

export const MEMORY_TITLE = "Memory"
export const HUB_MEMORY_DETAIL = "The learner and dreams file notes into these collections on their own. Use this page to check what they kept, correct notes, and choose which nodes sync each shared collection."
export const NODE_MEMORY_DETAIL = "This node's memory: the shared collections it keeps or mirrors from the hub, and each project's own."
export const LOADING_MEMORY = "Loading memory…"
export const LOADING_COLLECTION = "Loading the collection…"
export const LOADING_NOTE = "Loading the note…"
export const MEMORY_UNSUPPORTED = "This node runs a Caudra too old to manage its memory from here."
export const MEMORY_READ_ONLY = "This node lets this page read its memory but not change it."

export const SHARED_SECTION = "Shared"
export const SHARED_DETAIL = "Collections that hold beyond one project. A session sees each one shown everywhere or targeting its project."
export const LOCAL_SECTION = "Local"
export const LOCAL_DETAIL = "Each project's own memory. It never leaves its machine."
export const NO_SHARED = "No shared collection yet."
export const NO_LOCAL = "No project has notes of its own yet."
export const NO_NOTES = "No notes yet."
export const NO_MATCH = "No note matches."

export const EVERYWHERE = "Everywhere"
export const NOWHERE = "No project"
export const SENSITIVE = "Sensitive"
export const LOCAL_BADGE = "Local"
export const SYNCED_FROM_HUB = "Synced from hub"
export const SYNCED_DETAIL = "The hub owns what this collection says. Its notes change here and sync."
export const OFFLINE_MEMBER = "offline"
export const NO_MEMORY_GRANT = "no memory grant"
export const noteCount = (count: number) => (count === 1 ? "1 note" : `${count} notes`)
export const byteSize = (bytes: number) => (bytes < 1024 ? `${bytes} B` : bytes < 1024 * 1024 ? `${(bytes / 1024).toFixed(1)} KiB` : `${(bytes / 1024 / 1024).toFixed(1)} MiB`)
export const targetText = (target: MemoryTarget) => (target.subpath ? `${target.project}/${target.subpath}` : target.project)
export const whereShown = (collection: Pick<MemoryCollection, "everywhere" | "targets">) =>
  collection.everywhere ? EVERYWHERE : collection.targets.length === 0 ? NOWHERE : collection.targets.map(targetText).join(", ")
const CREATORS: Record<string, string> = { learner: "the learner", dreamer: "a dream", operator: "you", agent: "a session", system: "Caudra" }
export const createdBy = (collection: Pick<MemoryCollection, "created_by" | "origin_node">, node: (id: string) => string) =>
  `Created by ${CREATORS[collection.created_by] ?? collection.created_by}${collection.origin_node ? ` on ${node(collection.origin_node)}` : ""}`
/** A project's display name from its state directory name, `<folder>-<hash>`. */
export const projectName = (project: string) => project.replace(/-[0-9a-f]{16}$/, "")

const ORIGINS: Record<NoteOrigin["kind"], string> = {
  session: "Session",
  external: "Edited outside Caudra",
  import: "Imported",
  learner: "Learner",
  dream: "Dream",
  revert: "Revert",
  synced: "Synced",
}
export const originLabel = (origin: NoteOrigin) => ORIGINS[origin.kind]

export const NEW_COLLECTION = "New collection"
export const NEW_COLLECTION_DETAIL = "A shared collection lives on this hub. Choose which nodes sync it once it exists."
export const NEW_NOTE = "New note"
export const MANAGE_NODES = "Manage nodes"
export const SHARE_DEFAULT_TITLE = "Share default with nodes?"
export const SHARE_DEFAULT_DETAIL = "Every node keeps a default collection of its own. A node you add sends the notes in its default to this hub, which passes them to every other node that syncs default. Move notes out of default on a node first if they should stay on that machine."
export const CONTINUE = "Continue"
export const REFRESH = "Refresh"
export const SAVE = "Save"
export const SAVING = "Saving…"
export const CREATE = "Create"
export const CANCEL = "Cancel"
export const DELETE = "Delete"
export const EDIT = "Edit"
export const VIEW = "View"
export const RELOAD = "Reload"
export const BACK_TO_MEMORY = "All collections"
export const CLEAR_SELECTION = "Clear"
export const MOVE_TO = "Move to…"
export const MOVE = "Move"
export const MOVING = "Moving…"
export const BACK = "Back"
export const DONE = "Done"
export const REVIEW = "Review"

export const NAME = "Name"
export const NAME_HINT = "Lowercase letters, digits and -, at most 64 bytes."
export const DESCRIPTION = "Description"
export const BELONGS = "What belongs"
export const EXCLUDES = "What stays out"
export const SENSITIVE_HINT = "Sessions see it only in folders you bound to their project yourself. Only you can clear it."
export const SHOWN = "Shown to"
export const SHOWN_EVERYWHERE = "Every project"
export const SHOWN_TARGETS = "Chosen projects"
export const PROJECT_ID = "Project id"
export const PROJECT = "Project"
export const CHOOSE_PROJECT = "Choose a project"
/** A stored target whose project this hub no longer lists. */
export const missingProject = (id: string) => `${id} (not found)`
export const SUBPATH = "Folder (optional)"
export const ADD_TARGET = "Add project"
export const REMOVE_TARGET = "Remove"
export const LOCAL_TEXT_ONLY = "A project's own memory takes only text: it never syncs and every session in the project sees it."
export const FILTER_NOTES = "Filter notes"
export const NOTE_COLUMNS = { name: "Name", size: "Size", updated: "Updated", origin: "Written by" } as const
export const SETTINGS = "Settings"
export const NOTE_NAME = "Note name"
export const NOTE_TEXT = "Note"
export const NOTE_NAME_HINT = "A file name such as deploy.md, with / for a folder."

const COLLECTION_NAME = /^[a-z0-9-]{1,64}$/
const LOCAL_COLLECTION = "local"
const PROJECT_ID_PREFIX = "prj_"
export const INVALID_NAME = "Use 1 to 64 lowercase letters, digits or -."
export const RESERVED_NAME = "local names each project's own memory. Choose another name."
export const INVALID_PROJECT = "A project id starts with prj_."
export const PROJECT_REQUIRED = "Choose a project."
export const INVALID_SUBPATH = "Use a folder relative to the checkout, with / between parts, and no . or .. parts."
export const NOTE_NAME_REQUIRED = "Enter a relative name without empty, .. or hidden parts."
export const collectionNameProblem = (name: string) => (name === LOCAL_COLLECTION ? RESERVED_NAME : COLLECTION_NAME.test(name) ? null : INVALID_NAME)
export const projectProblem = (project: string) =>
  project === "" ? PROJECT_REQUIRED : project.startsWith(PROJECT_ID_PREFIX) && project.length > PROJECT_ID_PREFIX.length ? null : INVALID_PROJECT
export function subpathProblem(subpath: string): string | null {
  if (subpath === "") return null
  const parts = subpath.replace(/\/$/, "").split("/")
  return subpath.startsWith("/") || subpath.includes("\\") || parts.some((part) => part === "" || part === "." || part === "..") ? INVALID_SUBPATH : null
}
export function noteNameProblem(name: string): string | null {
  const parts = name.split("/")
  return name === "" || name.startsWith("/") || parts.some((part) => part === "" || part === ".." || part.startsWith(".")) ? NOTE_NAME_REQUIRED : null
}

export const STALE_COLLECTION = "This collection changed since you opened it, so nothing was saved. Reload to see it as it is now. Reloading drops your changes."
export const STALE_NOTE = "This note changed since you opened it, so nothing was saved. Reload to see it as it is now. Reloading drops your changes."
export const NOTE_TAKEN = "The collection has a note of this name already."
export const STALE_CATALOG = "The collections changed since this page read them, so nothing changed. The page shows them as they are now. Try again."
export const created = (name: string) => `Created ${name}.`
export const saved = (name: string) => `Saved ${name}.`
export const deleted = (name: string) => `Deleted ${name}.`

export const deleteTitle = (name: string) => `Delete ${name}?`
export const deleteCollectionDetail = (members: readonly string[]) =>
  members.length === 0 ? "No node syncs it." : `${members.join(", ")} drop${members.length === 1 ? "s" : ""} their copy.`
export const deleteNotesToo = (count: number) => (count === 1 ? "Delete its 1 note too" : `Delete its ${count} notes too`)
export const NOTES_TOO_REQUIRED = "It holds notes. Confirm that they go too."
export const UNDELETABLE = "Every project sees default, so it cannot be deleted."
export const DELETE_NOTE_DETAIL = "The delete syncs to every node that keeps the collection."
export const deleteNotesTitle = (count: number) => (count === 1 ? "Delete 1 note?" : `Delete ${count} notes?`)

export const selectNote = (name: string) => `Select ${name}`
export const selectAllNotes = "Select every note shown"
export const selectedCount = (count: number) => `${count} selected`
export const moveTitle = (count: number) => (count === 1 ? "Move 1 note" : `Move ${count} notes`)
export const MOVE_DETAIL = "Each note leaves this collection and lands in the one you choose, under the same name."
export const MOVE_TARGET = "Target collection"
export const COLLISIONS = "Already in the target, so these stay where they are:"
export const gainAccess = (labels: readonly string[]) => `Nodes that gain these notes: ${labels.join(", ")}.`
export const loseAccess = (labels: readonly string[]) => `Nodes that lose these notes: ${labels.join(", ")}.`
export const SAME_NODES = "The same nodes keep these notes."
export const BULK_OUTCOMES: Record<BulkOutcome, string> = { moved: "Moved", deleted: "Deleted", stale: "Changed since read", taken: "Name taken", missing: "Gone", refused: "Refused" }
export const bulkSummary = (outcomes: readonly BulkOutcome[]) => {
  const counts = new Map<BulkOutcome, number>()
  for (const outcome of outcomes) counts.set(outcome, (counts.get(outcome) ?? 0) + 1)
  return [...counts].map(([outcome, count]) => `${count} ${BULK_OUTCOMES[outcome].toLowerCase()}`).join(", ")
}

export const manageTitle = (name: string) => `Nodes that sync ${name}`
export const MANAGE_DETAIL = "A node added mirrors the collection the next time it links. A node removed deletes its copy."
export const LOADING_NODES = "Loading nodes…"
export const NO_NODES = "No node is paired with this server yet."
export const NO_GRANT_DETAIL = "This server does not grant it the memory scope. Change its scopes on the Nodes page."
export const WHEN_ONLINE = "Offline now. It gets the change when it links."
export const adds = (labels: readonly string[]) => `Add: ${labels.join(", ")}`
export const removes = (labels: readonly string[]) => `Remove: ${labels.join(", ")}`
export const NOTHING_TO_SAVE = "Nothing to change."
export const MEMBER_OUTCOMES: Record<MemberOutcome, string> = { added: "Added", removed: "Removed", unchanged: "Unchanged", refused: "Refused" }
const MEMBER_REASONS: Record<string, string> = {
  unknown_collection: "The collection is gone.",
  local_collection: "A project's own memory never leaves its machine.",
  unknown_node: "No such node is paired.",
  no_memory_grant: NO_GRANT_DETAIL,
  mirrored: "This server mirrors the collection from a hub of its own.",
  unsupported: "Memory sync runs on Linux and macOS only.",
}
export const memberReason = (reason: string | undefined) => (reason === undefined ? undefined : (MEMBER_REASONS[reason] ?? reason))

const REFUSALS: Record<string, string> = {
  memory_off: "This server shares no memory collections.",
  name_taken: "A collection of this name exists already.",
  cap_reached: "This server keeps the most shared collections it may.",
  read_only: "The hub owns what this collection says.",
  undeletable: UNDELETABLE,
  not_empty: NOTES_TOO_REQUIRED,
  local_collection: "A project's own memory is never deleted, though its notes may be.",
  unavailable: "The collection's folder is missing, so its notes cannot change now.",
  no_collection: "No such collection.",
  no_note: "The collection has no note of this name.",
}
/** What the user reads of a refusal kind the server's own words say less plainly. */
export const refusalWords = (kind: string | undefined) => (kind === undefined ? undefined : REFUSALS[kind])
