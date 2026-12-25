import type { BindingState, DecidedBy } from "@/hub-projects/api"

export const PROJECTS_TITLE = "Projects"
export const PROJECTS_DETAIL = "A project is the same code on every machine. Folders bind to it by their git remote and first commit, or by hand."
export const LOADING_PROJECTS = "Loading projects…"
export const NO_PROJECTS = "No projects yet."
export const NEEDS_REVIEW = "Needs review"
export const NEEDS_REVIEW_DETAIL = "Folders that wait for a project, bound folders whose first commits changed, and projects that look like the same code."
export const STALE_DETAIL = "Its first commits no longer match the project's. It stays bound until you decide."
export const KEEP_BOUND = "Keep bound"
export const UNBOUND_TITLE = "Kept separate"
export const UNBOUND_DETAIL = "Folders in no project, because you unbound them or deleted their project."
export const THIS_HUB = "This hub"
export const NOT_MANAGED = "This hub does not manage the node, so only the node decides its folders."
export const STALE_PROJECT = "The project changed after this page loaded, so your change was not saved. The page now shows the project as it is."

export const REFRESH = "Refresh"
export const EDIT = "Edit"
export const SAVE = "Save"
export const SAVING = "Saving…"
export const CANCEL = "Cancel"
export const NAME = "Name"
export const DESCRIPTION = "Description"
export const NAME_REQUIRED = "A project needs a name."
export const DELETE = "Delete"
export const MERGE = "Merge"
export const MERGE_INTO = "Merge into"
export const BIND_TO = "Bind to"
export const UNBIND = "Unbind"
export const SPLIT = "Split off"
export const KEEP_SEPARATE = "Keep separate"
export const ALIASES = "Also known as"
export const SHOW_FOLDERS = "Show folders"
export const HIDE_FOLDERS = "Hide folders"
export const SPLIT_DETAIL = "Gives this folder a new project of its own."

export const KIND_LABELS = { git: "Git", folder: "Folder" } as const

export const bindTo = (name: string) => `${BIND_TO} ${name}`
export const deleteTitle = (name: string) => `Delete ${name}?`
export const DELETE_DETAIL = "Its folders stay where they are and belong to no project until you bind them again."
export const mergeNamed = (from: string, into: string) => `${MERGE} ${from} into ${into}`
export const mergeTitle = (from: string, into: string) => `Merge ${from} into ${into}?`
export const mergeDetail = (from: string, into: string) => `${into} takes ${from}'s folders, and ${from}'s id becomes another name for it.`
export const folderCount = (count: number) => (count === 1 ? "1 folder" : `${count} folders`)
export const machineFolders = (machine: string, count: number) => `${machine}: ${count}`
export const rootCount = (count: number) => (count === 1 ? "1 first commit" : `${count} first commits`)
export const suggestedFor = (names: string[]) => (names.length === 0 ? "No project matches it yet." : `Looks like ${names.join(" or ")}.`)
export const looksAlike = (from: string, into: string) => `${from} and ${into} look like the same code.`

export const belongsTo = (folder: string, project: string, home: string) => `Does "${folder}" belong to the project "${project}" in "${home}"?`
export const CHOICE_REMEMBERED = "Caudra will remember your choice for this folder."
export const yesUse = (home: string) => `Yes, use ${home}`
export const noUse = (space: string) => `No, use ${space}`
export const USE_GENERAL = noUse("General")
export const USE_PICKED = noUse("the space you picked")

/** What a folder's badge says: how it is bound, or why it is not. */
export function folderStateLabel(state: BindingState, decidedBy?: DecidedBy): string {
  if (state !== "bound") return STATE_LABELS[state]
  switch (decidedBy) {
    case "operator":
      return "Confirmed"
    case "marker":
      return "Marker"
    default:
      return "Bound"
  }
}

const STATE_LABELS: Record<BindingState, string> = {
  bound: "Bound",
  suggested: "Suggested",
  pending: "Pending",
  refused: "Kept separate",
  stale: "Stale",
  absent: "Absent",
}
