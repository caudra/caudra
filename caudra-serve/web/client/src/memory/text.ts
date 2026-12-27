import { LOCAL_PREFIX, type ActivityWriter, type BulkOutcome, type MemberOutcome, type MemoryActivityEntry, type MemoryCollection, type NoteOrigin, type PlacementStatus } from "@/memory/api"

const COUNT = new Intl.NumberFormat("en")
const COMPACT = new Intl.NumberFormat("en", { notation: "compact", maximumFractionDigits: 1 })

export const MEMORY_TITLE = "Memory"
export const LOADING_MEMORY = "Loading memory…"
export const LOADING_COLLECTION = "Loading the collection…"
export const LOADING_NOTE = "Loading the note…"
export const MEMORY_UNSUPPORTED = "This node doesn't let the hub read its memory."
export const MEMORY_READ_ONLY = "This node lets this page read its memory but not change it."

export const SHARED_SECTION = "Collections"
export const SHARED_DETAIL = "A collection can appear in several projects. Only the hub can change which nodes sync it."
export const LOCAL_SECTION = "Project notes"
export const LOCAL_DETAIL = "Each project has its own notes on this machine. They never sync."
export const NO_SHARED = "No collections here yet."
export const NO_LOCAL = "No project here has notes of its own yet."
export const LOCAL_UNPLACED = "The page could not read this machine's projects, so it cannot tell which project notes belong to this space. Reload the page to try again."
export const NO_NOTES = "No notes yet."
export const NO_MATCH = "No note matches."

export const EVERYWHERE = "Every project"
export const NOWHERE = "No project"
export const SENSITIVE = "Sensitive"
export const LOCAL_BADGE = LOCAL_SECTION
/** A project's own memory whose project this page cannot name. */
export const PROJECT_MEMORY = "A project's own memory"
export const SYNCED_FROM_HUB = "Synced from hub"
export const SYNCED_DETAIL = "The hub owns what this collection says. Its notes change here and sync."
export const OFFLINE_MEMBER = "offline"
export const NO_MEMORY_GRANT = "no memory grant"
export const noteCount = (count: number) => (count === 1 ? "1 note" : `${COUNT.format(count)} notes`)
/** An estimate of the tokens a note or collection takes in a prompt, such as ~1.2k or ~1.5M, for a column that says
 * the unit. */
export const approxTokens = (tokens: number) => `~${COMPACT.format(tokens).replace("K", "k")}`
export const tokenCount = (tokens: number) => `${approxTokens(tokens)} ${tokens === 1 ? "token" : "tokens"}`
/** A project the machine's registry does not list. */
export const UNKNOWN_PROJECT = "Unknown project"
/** A project of a machine whose project list the page could not read. */
export const PROJECT_NAME_UNAVAILABLE = "Project name unavailable"
export const LOADING_PROJECT = "Loading project name…"
const firstLine = (text: string) => text.split("\n", 1)[0]!.trim()
/** Labels for items that share a name: each one's detail when every one has a different detail, else an ordinal in
 * `key` order. Items whose name no other shares keep it as it is. */
export function distinctNames<T>(items: readonly T[], key: (item: T) => string, name: (item: T) => string, detail: (item: T) => string = () => ""): Map<string, string> {
  const byName = new Map<string, T[]>()
  for (const item of items) byName.set(name(item), [...(byName.get(name(item)) ?? []), item])
  const labels = new Map<string, string>()
  for (const [shared, twins] of byName) {
    const details = twins.map((twin) => firstLine(detail(twin)))
    const described = twins.length > 1 && details.every((line) => line !== "" && line !== shared) && new Set(details).size === twins.length
    const ordered = twins.map(key).sort()
    twins.forEach((twin, at) => labels.set(key(twin), twins.length === 1 ? shared : `${shared} (${described ? details[at] : ordered.indexOf(key(twin)) + 1})`))
  }
  return labels
}
/** A project's name, with the folder a target narrows it to. */
export const targetText = (name: string, subpath?: string) => (subpath ? `${name} · ${subpath}` : name)
/** Where a collection shows, each project by `name`. */
export const whereShown = (collection: Pick<MemoryCollection, "everywhere" | "targets">, name: (project: string) => string) =>
  collection.everywhere ? EVERYWHERE : collection.targets.length === 0 ? NOWHERE : collection.targets.map((target) => targetText(name(target.project), target.subpath)).join(", ")
const CREATORS: Record<string, string> = { learner: "the learner", dreamer: "a dream", operator: "you", agent: "a session", system: "Caudra" }
export const createdBy = (collection: Pick<MemoryCollection, "created_by" | "origin_node">, node: (id: string) => string) =>
  `Created by ${CREATORS[collection.created_by] ?? collection.created_by}${collection.origin_node ? ` on ${node(collection.origin_node)}` : ""}`
/** A project's display name from its state directory name, `<folder>-<hash>`. */
export const projectName = (project: string) => project.replace(/-[0-9a-f]{16}$/, "")
type TitledCollection = Pick<MemoryCollection, "id" | "kind" | "project">
/** A project's own memory by its project's name, numbered when another project in `among` has the same name. */
export function localName(collection: TitledCollection, among: readonly TitledCollection[] = []): string {
  if (collection.project === undefined) return PROJECT_MEMORY
  const local = [collection, ...among.filter((other) => other.kind === "local" && other.project !== undefined && other.id !== collection.id)]
  return distinctNames(local, (other) => other.id, (other) => projectName(other.project!)).get(collection.id)!
}
/** A collection's title: a shared one's name, or a project's own memory by its project's name as `among` tells it
 * apart. */
export const collectionTitle = (collection: TitledCollection, among: readonly TitledCollection[] = []) =>
  collection.kind === "shared" ? collection.id : collection.project === undefined ? PROJECT_MEMORY : `${localName(collection, among)} (${LOCAL_BADGE})`
/** The title of collection `id` as `collections` list it. A project's own memory they lack shows without its id. */
export function collectionLabel(id: string, collections: readonly MemoryCollection[]): string {
  const listed = collections.find((collection) => collection.id === id)
  return listed ? collectionTitle(listed, collections) : id.startsWith(LOCAL_PREFIX) ? PROJECT_MEMORY : id
}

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

export const ACTIVITY = "Activity"
export const ACTIVITY_TITLE = "Memory activity"
export const ACTIVITY_DETAIL = "Each note created, edited, moved or deleted, newest first, with who did it."
export const LOADING_ACTIVITY = "Loading activity…"
export const NO_ACTIVITY = "No note has changed yet."
export const NO_MATCHING_ACTIVITY = "No change matches these filters."
export const NONE_READ_YET = "No matching change in the entries read so far."
export const ACTION_FILTER = "Action"
export const WRITER_FILTER = "By"
export const ALL = "All"
export const WRITERS: Record<ActivityWriter, string> = { learner: "Learner", dream: "Dream", placement: "Placement review", session: "Session", operator: "You", synced: "Synced" }
/** A collection the catalog no longer lists, by its name, or for a project's own memory without its id. */
export const deletedCollection = (id: string) => `${id.startsWith(LOCAL_PREFIX) ? PROJECT_MEMORY : id} (deleted)`
export const ACTIVITY_UNSUPPORTED = "This node runs a Caudra too old to show memory activity."
export const SHOW_MORE = "Show more"
export const ACTIVITY_ACTIONS: Record<MemoryActivityEntry["action"], string> = { created: "Created", edited: "Edited", deleted: "Deleted", moved: "Moved" }
export const ACTIVITY_IN = "in"
export const ACTIVITY_FROM = "from"
export const ACTIVITY_TO = "to"
const ACTORS: Record<NoteOrigin["kind"], string> = { ...ORIGINS, external: "You", import: "You" }
/** Who made an activity entry's change, with the model that wrote it when one did. */
export function activityActor(entry: Pick<MemoryActivityEntry, "origin" | "model" | "placement">): string {
  const who = entry.placement ? "Placement review" : entry.origin.kind === "dream" && entry.origin.run !== undefined ? `Dream run ${entry.origin.run}` : ACTORS[entry.origin.kind]
  return entry.model ? `${who} · ${entry.model}` : who
}

export const REVIEW_PLACEMENT = "Review note placement"
export const PLACEMENT_STATES: Record<NonNullable<PlacementStatus["review"]>["status"], string> = {
  queued: "Placement review queued",
  running: "Placement review running",
  completed: "Placement review complete",
  stale: "Placement review out of date. Start a new one.",
  superseded: "Placement review replaced by a newer one",
}
export const PLACEMENT_UP_TO_DATE = "Note placement is up to date"
export const PLACEMENT_STALE = "The collection changed twice while the review was starting. Start the review again."
export const PLACEMENT_BUSY = "A review was already running, so this shows its progress."
export const CHOOSE_CHECKOUT = "Several checkouts see this collection. Pick the one whose notes to review."
export const NO_CHECKOUT = "No checkout on this machine sees this collection, so no review can run."
export const CHECKOUT = "Checkout"
export const START_REVIEW = "Start review"
export const STARTING = "Starting…"
export function placementProgress(review: NonNullable<PlacementStatus["review"]>): string {
  const counts = [`${COUNT.format(review.reviewed)} of ${COUNT.format(review.total)} reviewed`, `${COUNT.format(review.moved)} moved`]
  for (const [count, label] of [[review.proposed, "proposed"], [review.skipped, "skipped"], [review.failed, "failed"]] as const) if (count > 0) counts.push(`${COUNT.format(count)} ${label}`)
  return counts.join(" · ")
}
export const placementWaiting = (checkout: string) => `Waiting for an idle session in ${checkout} with learning and shared memory enabled.`

export const NEW_COLLECTION = "New collection"
export const NEW_COLLECTION_DETAIL = "A collection is stored on this hub. A note placement review starts once you create it. Choose which nodes sync it on its page."
export const NEW_NOTE = "New note"
export const MANAGE_NODES = "Manage nodes"
export const SHARE_DEFAULT_DETAIL = "Every node keeps a default collection of its own. A node you add sends the notes in its default to this hub, which passes them to every other node that syncs default. Move notes out of default on a node first if they should stay on that machine."
export const ACTIONS = "Actions"
export const actionsFor = (name: string) => `Actions for ${name}`
export const REFRESH = "Refresh"
export const SAVE = "Save"
export const SAVING = "Saving…"
export const CREATE = "Create"
export const CANCEL = "Cancel"
export const DELETE = "Delete"
export const EDIT = "Edit"
export const RELOAD = "Reload"
export const BACK_TO_MEMORY = "All collections"
export const CLEAR_SELECTION = "Clear"
export const MOVE_TO = "Move to…"
export const MOVE = "Move"
export const MOVING = "Moving…"
export const DONE = "Done"

export const NAME = "Name"
export const NAME_HINT = "Lowercase letters, digits and -, at most 64 bytes."
export const DESCRIPTION = "Description"
export const BELONGS = "What belongs"
export const EXCLUDES = "What stays out"
export const SENSITIVE_HINT = "Sessions see it only in folders you bound to their project yourself. Only you can clear it."
export const SHOWN = "Shown to"
export const SHOWN_EVERYWHERE = "Every project"
export const SHOWN_TARGETS = "Chosen projects"
export const PROJECT = "Project"
export const CHOOSE_PROJECT = "Choose a project"
export const LOADING_PROJECTS = "Loading projects…"
export const PROJECTS_UNAVAILABLE = "The page could not read this machine's projects, so targets cannot change now. Reload the page to try again."
export const SUBPATH = "Folder (optional)"
export const ADD_TARGET = "Add project"
export const REMOVE_TARGET = "Remove"
export const LOCAL_TEXT_ONLY = "A project's own memory takes only text: it never syncs and every session in the project sees it."
export const SEARCH_NOTES = "Search notes"
export const SEARCH_NOTES_HINT = "Search note names and text"
export const SEARCH_MEMORY = "Search memory"
export const SEARCH_MEMORY_HINT = "Search collections and notes"
export const SEARCH_SHORTCUT = "/"
export const CLEAR_SEARCH = "Clear search"
export const COLLECTIONS_GROUP = "Collections"
export const NOTES_GROUP = "Notes"
export const SEARCHING = "Searching…"
export const SEARCHING_TEXT = "Searching note text…"
/** `space` names the only space a search looks in. */
export const noMatches = (query: string, space?: string) => `No collection or note${space === undefined ? "" : ` in ${space}`} matches "${query}".`
export const noBestMatches = (space: string) => `None of the best matches is in ${space}. Add words to narrow the search.`
export const resultCount = (count: number) => (count === 1 ? "1 result" : `${COUNT.format(count)} results`)
export const RESULTS_LIMITED = "Showing the best matches only. Add words to narrow the search."
export const TEXT_MATCHES_LIMITED = "The text search found more notes than it lists. Add words to narrow it."
export const FILTER_NOTES_HINT = "Filter notes by name, writer or model"
/** Which rule of a collection a search found the query in. */
export const MATCHED_IN = { description: DESCRIPTION, belongs: BELONGS, excludes: EXCLUDES } as const
export const SORT_NOTES = "Sort notes"
export const NOTE_ORDERS = { updated: "Newest first", name: "Name" } as const
export const NOTE_COLUMNS = { name: "Name", tokens: "Tokens", updated: "Updated", origin: "Written by" } as const
export const RULES = "Rules"
export const NOT_SET = "Not set"
export const YES = "Yes"
export const NO = "No"
export const SAVE_STARTS_REVIEW = "Saving starts a note placement review."
const notesIn = (count: number, name: string) => (count === 1 ? `the 1 note in ${name}` : `the ${COUNT.format(count)} notes in ${name}`)
export const visibleEverywhere = (count: number, name: string) => `Saving makes ${notesIn(count, name)} visible to every project.`
export const visibleTo = (count: number, name: string, places: readonly string[]) => `Saving makes ${notesIn(count, name)} visible to ${places.join(", ")}.`
export const outsideConfirmed = (count: number, name: string) => `Saving shows ${notesIn(count, name)} outside the folders you bound yourself.`
export const NOTE_NAME = "Note name"
export const NOTE_TEXT = "Note"
export const NOTE_NAME_HINT = "A file name such as deploy.md, with / for a folder."

const COLLECTION_NAME = /^[a-z0-9-]{1,64}$/
const LOCAL_COLLECTION = "local"
export const INVALID_NAME = "Use 1 to 64 lowercase letters, digits or -."
export const RESERVED_NAME = "local names each project's own memory. Choose another name."
export const PROJECT_REQUIRED = "Choose a project."
export const INVALID_SUBPATH = "Use a folder relative to the checkout, with / between parts, and no . or .. parts."
export const NOTE_NAME_REQUIRED = "Enter a relative name without empty, .. or hidden parts."
export const collectionNameProblem = (name: string) => (name === LOCAL_COLLECTION ? RESERVED_NAME : COLLECTION_NAME.test(name) ? null : INVALID_NAME)
export const projectProblem = (project: string) => (project === "" ? PROJECT_REQUIRED : null)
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
export const createdReviewing = (name: string) => `Created ${name}. Its note placement review started.`
export const createdChoosing = (name: string) => `Created ${name}. Open it to pick the checkout for its note placement review.`
export const createdUnreviewed = (name: string, reason: string) => `Created ${name}, but its note placement review did not start. ${reason}`
export const saved = (name: string) => `Saved ${name}.`
export const deleted = (name: string) => `Deleted ${name}.`

export const deleteTitle = (name: string) => `Delete ${name}?`
export const deleteCollectionDetail = (members: readonly string[]) =>
  members.length === 0 ? "No node syncs it." : `${members.join(", ")} drop${members.length === 1 ? "s" : ""} their copy.`
export const deleteNotesToo = (count: number) => (count === 1 ? "Delete its 1 note too" : `Delete its ${COUNT.format(count)} notes too`)
export const moveNotesTo = (count: number) => (count === 1 ? "Move its 1 note to" : `Move its ${COUNT.format(count)} notes to`)
export const NOTES_CHOICE = "What happens to its notes"
export const CHOOSE_DESTINATION = "Choose a destination"
export const CHECKING_DESTINATIONS = "Checking destinations…"
export const NO_DESTINATION = "No other collection is visible in the same project."
export const destinationText = (collection: string, checkout: string) => `${collection} · ${checkout}`
export const moveThenDeleteText = (count: number, target: string) => `Moves ${noteCount(count)} to ${target}, then deletes the empty collection.`
export const CONFIRMED_ONLY = " (bound folders only)"
export const localTo = (project: string) => `local to ${project}`
export const projectAccess = (before: string, after: string) => `Project access: ${before} → ${after}.`
export const blockedBy = (names: readonly string[]) => `Nothing moves while the destination holds notes named ${names.join(", ")}.`
export const DELETE_CHANGED = "The collection changed. Review it again."
export const MOVED_STAY = "Check the source and destination. Notes already moved stay there."
export const UNVERIFIED_DELETE = "Reload to check which collection to delete."
export const MOVE_AND_DELETE = "Move notes and delete"
export const DELETE_WITH_NOTES = "Delete collection and notes"
const NOTES_TOO_REQUIRED = "It holds notes. Confirm that they go too."
const UNDELETABLE = "Every project sees default, so it cannot be deleted."
export const deleteNoteDetail = (machine: string, collection: string) => collection.startsWith(LOCAL_PREFIX)
  ? `${machine} · This affects only this project's own notes.`
  : `${machine} · The deletion syncs to every node that keeps this collection.`
export const deleteNotesTitle = (count: number) => (count === 1 ? "Delete 1 note?" : `Delete ${count} notes?`)

export const selectNote = (name: string) => `Select ${name}`
export const selectAllNotes = "Select every note shown"
export const selectedCount = (count: number) => `${count} selected`
export const moveTitle = (count: number) => (count === 1 ? "Move 1 note" : `Move ${count} notes`)
export const MOVE_DETAIL = "Each note leaves this collection and lands in the one you choose, under the same name."
export const MOVE_TARGET = "Target collection"
export const READING_TARGET = "Reading the target…"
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

export const manageTitle = (name: string) => `Who uses ${name}`
export const MANAGE_DETAIL = "This hub's sessions see the collection while This hub is checked. A node added mirrors the collection the next time it links. A node removed deletes its copy."
export const HIDDEN_HERE = "Hidden from this hub's sessions"
export const hubVisibility = (name: string, on: boolean) => `This hub's sessions ${on ? "start" : "stop"} seeing ${name}`
export const LOADING_NODES = "Loading nodes…"
export const NO_NODES = "No node is paired with this server yet."
export const NO_GRANT_DETAIL = "This server does not grant it the memory scope. Change its scopes on the Nodes page."
export const WHEN_ONLINE = "Offline now. It gets the change when it links."
export const GENERAL_ELSEWHERE = "On a node that does not follow this hub's spaces, the collection belongs to General."
export const adds = (labels: readonly string[]) => `Adds: ${labels.join(", ")}`
export const removes = (labels: readonly string[]) => `Removes: ${labels.join(", ")}`
export const syncsExisting = (count: number, labels: readonly string[]) =>
  `${count === 1 ? "The 1 existing note" : `The ${COUNT.format(count)} existing notes`} will sync to ${labels.join(", ")}.`
export const membersSaved = (name: string) => `Saved who uses ${name}.`
export const MEMBER_OUTCOMES: Record<MemberOutcome, string> = { added: "Added", removed: "Removed", unchanged: "Unchanged", refused: "Refused" }
const MEMBER_REASONS: Record<string, string> = {
  unknown_collection: "The collection is gone.",
  local_collection: "A project's own memory never leaves its machine.",
  unknown_node: "No such node is paired.",
  no_memory_grant: NO_GRANT_DETAIL,
  mirrored: "This server mirrors the collection from a hub of its own.",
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
