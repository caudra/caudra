import type { Computer, ComputerImage, ComputerKind, Fence, Lifecycle, Template, TemplateCatalog, TemplateSize, TemplateSystem } from "@/computers/api"
import { listed } from "@/computers/size"
import type { PillTone } from "@/lib/state-tone"

const MINUTE_MS = 60_000
const BYTES_PER_GIB = 1024 ** 3
const MINUTES_PER_HOUR = 60
/** How long before its end a preview's countdown turns to a warning. */
const SOON_MS = 5 * MINUTE_MS
/** The sizes a new template starts with: the defaults of `[computers]` in `caudra-config/src/computers.rs`, and a
 * `/home` disk. */
const DEFAULT_SIZE = { cpus: 2, memory_mib: 4096, disk_gib: 16 } as const
export const DEFAULT_HOME_GIB = 8

/** The size a computer from an image starts with unless the person types another: at least the memory it recommends. */
export function startingSize(recommendedMemoryMib = 0): TemplateSize {
  return { size: { ...DEFAULT_SIZE, memory_mib: Math.max(DEFAULT_SIZE.memory_mib, recommendedMemoryMib) }, home_gib: DEFAULT_HOME_GIB }
}

export const TEMPLATES = "Templates"
export const COMPUTERS_TAB = "Computers"
export const NEW_TEMPLATE = "New template"
export const NEW_TEMPLATE_DETAIL = "Install software once in a draft computer, then publish it as a version. Computers linked to the template start from a version and keep their own /home."
export const NO_TEMPLATES = "No templates yet. Set up software once and start computers from it."
export const LOADING_TEMPLATES = "Loading templates…"
export const TEMPLATES_UNSUPPORTED = "This machine's computer runtime can't make templates."
export const NO_TEMPLATE_BASE = "No image on this machine can start a template yet. Create a computer from one of Caudra's Ubuntu images first, which downloads it."
export const BASE = "Base image"
export const BASE_HINT = "Templates start from an image already on this machine."
export const HOME_DISK = "/home (GiB)"
export const OFFLINE_START = "It starts with no network access."
export const DRAFT_PILL = "Template draft"
export const PREVIEW_PILL = "Preview"
export const DISPOSABLE_PILL = "Disposable"
export const DRAFT = "Draft"
export const CANDIDATES = "Candidates"
export const VERSIONS = "Versions"
export const LINKED_COMPUTERS = "Linked computers"
export const PREVIEWS = "Previews"
export const NO_CANDIDATES = "Nothing sealed since the last version. Stop the draft and seal it to try your changes."
export const NO_VERSION_PILL = "No current version"
export const NO_VERSIONS = "No published version yet. Computers can link to the template once you publish one."
export const NO_LINKED = "No computers link to this template."
export const DRAFT_MISSING = "The draft computer is missing, so the template can't be edited."
export const SEAL = "Seal"
export const STOP_AND_SEAL = "Stop and seal"
export const SEALING = "Sealing…"
export const PREVIEW = "Try in a preview"
export const PUBLISH = "Publish…"
export const PUBLISH_VERSION = "Publish version"
export const PUBLISHING = "Publishing…"
export const DISCARD = "Discard"
export const DISCARD_PREVIEW = "Discard…"
export const MAKE_CURRENT = "Make current"
export const DELETE_VERSION = "Delete…"
export const DELETE = "Delete"
export const CURRENT = "Current"
export const NEW_LINKED = "New computer"
export const NEW_LINKED_DETAIL = "Each start resets the system to the chosen version. Only files in this computer's private /home survive."
export const VERSION = "Version"
export const START_FROM = "Start from"
export const FROM_IMAGE = "An image"
export const TEMPLATE = "Template"
export const UPDATES = "Updates"
export const FOLLOW = "Follow new versions"
export const FOLLOW_DETAIL = "Starts from the template's current version at each start."
export const PIN = "Stay on this version"
export const PIN_DETAIL = "Starts from this version until you change it."
export const NOTES = "Notes"
export const NOTES_HINT = "What changed, for whoever starts from this version."
export const ADMIN_TERMINAL = "Admin terminal"
export const ADMIN_TERMINAL_DETAIL = "A root shell for installing software in the draft's system. Only you can open one, never an agent."
export const EDIT_TEMPLATE = "Edit template"
export const OPEN_TEMPLATE = "Open template"
export const ALL_TEMPLATES = "All templates"
export const NEEDS_PREVIEW = "Try it in a preview before you publish it."
export const STALE_DETAIL = "The draft ran again after this was sealed. Seal it again to publish."
export const RESETS = "Resets at each start · /home stays"
export const ENDS_WITH_PREVIEW = "Deleted when it ends"
export const DRAFT_KEEPS = "Its disk stays when it stops"
export const ENDING = "Ending…"
export const STOP_AND_RESET = "Stop and reset"
export const SECRETS_WARNING = "Passwords, keys or tokens in the system go to every computer that starts from it. Keep them in /home, which is never part of a version."
export const HOME_EXCLUDED = "/home is not part of a version."
export const TEMPLATE_NOT_FOUND = "This machine has no such template."
export const NOT_DELETED = "Caudra didn't finish deleting this system disk. Its space is still in use."
export const FINISH_DELETING = "Finish deleting"
/** Follows the node's reason when a template change was refused because what it acted on changed or is in use. */
export const LATEST_SHOWN = "This page now shows the latest state."
export const CANDIDATE_CHANGED = "This candidate can no longer be published. Close this and pick the latest candidate."
export const PENDING_DELETION = "Not deleted yet"

const SYSTEM_STATE: Record<TemplateSystem["state"], { label: string; tone: PillTone }> = {
  candidate: { label: "Not tried", tone: "muted" },
  tested: { label: "Tried", tone: "ok" },
  published: { label: "Published", tone: "ok" },
  stale: { label: "Out of date", tone: "warn" },
  retired: { label: PENDING_DELETION, tone: "warn" },
}

export function systemState(system: TemplateSystem): { label: string; tone: PillTone } {
  return SYSTEM_STATE[system.state]
}

export function kindOf(computer: Pick<Computer, "lifecycle">): ComputerKind {
  return computer.lifecycle?.kind ?? "independent"
}

/** What an action on `computer` names besides its name: its ID and boot whenever the node told them, so the action never
 * reaches a later boot or another computer that took the name. A node too old to list a lifecycle gets neither. */
export function fenceOf(computer: Pick<Computer, "id" | "lifecycle">): Fence | undefined {
  const { lifecycle } = computer
  return lifecycle ? { id: computer.id, boot: lifecycle.boot } : undefined
}

export function versionText(version: number): string {
  return `v${version}`
}

export function templatesOf(catalog: TemplateCatalog | null): Template[] {
  return catalog?.state === "ready" ? catalog.templates : []
}

/** Its sealed systems that are no version yet, newest first. */
export function candidatesOf(template: Template): TemplateSystem[] {
  return template.systems.filter((system) => system.version === null && system.state !== "retired").sort((a, b) => b.sealed_ms - a.sealed_ms)
}

/** Its published versions, newest first. */
export function versionsOf(template: Template): (TemplateSystem & { version: number })[] {
  return template.systems
    .filter((system): system is TemplateSystem & { version: number } => system.version !== null && system.state === "published")
    .sort((a, b) => b.version - a.version)
}

/** Its systems whose deletion began and did not finish, which deleting again finishes. */
export function pendingDeletionOf(template: Template): TemplateSystem[] {
  return template.systems.filter((system) => system.state === "retired")
}

/** How much a system disk can hold, as "16 GiB system disk". Its files may take less on the machine. */
export function capacityText(bytes: number): string {
  const gib = bytes / BYTES_PER_GIB
  return `${Number.isInteger(gib) ? gib : gib.toFixed(1)} GiB system disk`
}

/** The template `computer` comes from: the one its draft edits, it links to, or whose candidate it previews. */
export function templateOf(computer: Pick<Computer, "id" | "lifecycle">, templates: Template[]): Template | undefined {
  const { lifecycle } = computer
  if (!lifecycle || lifecycle.kind === "independent") return undefined
  if (lifecycle.kind === "draft") return templates.find((template) => template.id === (lifecycle.template ?? computer.id))
  if (lifecycle.template !== null) return templates.find((template) => template.id === lifecycle.template)
  const { system } = lifecycle
  return system === null ? undefined : templates.find((template) => template.systems.some((candidate) => candidate.id === system))
}

/** The computers in `listing` that come from `template`: its draft, those linked to it, and previews of its systems. */
export function computersOf(template: Template, listing: Computer[]) {
  const systems = new Set(template.systems.map((system) => system.id))
  return {
    draft: listing.find((computer) => computer.id === template.id),
    linked: listing.filter((computer) => computer.lifecycle?.kind === "linked" && computer.lifecycle.template === template.id),
    previews: listing.filter((computer) => isPreview(computer, template) && computer.lifecycle?.system != null && systems.has(computer.lifecycle.system)),
  }
}

/** Whether disposable `computer` tries a sealed candidate of `template`, as a preview does, rather than starting from a
 * published version or an image. */
export function isPreview(computer: Pick<Computer, "lifecycle">, template: Template | undefined): boolean {
  const { lifecycle } = computer
  if (lifecycle?.kind !== "disposable" || lifecycle.system === null) return false
  return lifecycle.preview ?? (template?.systems.find((system) => system.id === lifecycle.system)?.version === null)
}

/** The version a linked computer runs now, while it runs one. */
export function runningVersion(lifecycle: Lifecycle, template: Template | undefined): number | null {
  return template?.systems.find((system) => system.id === lifecycle.system)?.version ?? null
}

/** The version a linked computer starts from next: the one it is pinned to, else the template's current one. */
export function nextVersion(lifecycle: Lifecycle, template: Template | undefined): number | null {
  return lifecycle.pinned ?? template?.current ?? null
}

/** How a computer relates to its template, as a pill, when it says more than its row does: a draft, a pinned linked
 * computer, one whose next start brings another version, or a preview. */
export function kindPill(computer: Pick<Computer, "id" | "lifecycle">, template: Template | undefined): { label: string; tone: PillTone } | null {
  const { lifecycle } = computer
  switch (lifecycle?.kind) {
    case "draft":
      return { label: DRAFT_PILL, tone: "busy" }
    case "disposable":
      return { label: isPreview(computer, template) ? PREVIEW_PILL : DISPOSABLE_PILL, tone: "busy" }
    case "linked": {
      if (lifecycle.pinned !== null) return { label: `Pinned to ${versionText(lifecycle.pinned)}`, tone: "muted" }
      const running = runningVersion(lifecycle, template)
      const next = nextVersion(lifecycle, template)
      return running !== null && next !== null && next !== running ? { label: `${versionText(next)} at next start`, tone: "warn" } : null
    }
    default:
      return null
  }
}

/** Where a computer from a template comes from, as its row says it. */
export function sourceText(computer: Pick<Computer, "id" | "lifecycle">, template: Template | undefined): string | null {
  const { lifecycle } = computer
  const name = template?.name ?? "a template"
  switch (lifecycle?.kind) {
    case "draft":
      return `Draft of ${name}`
    case "linked": {
      const version = runningVersion(lifecycle, template) ?? nextVersion(lifecycle, template)
      return version === null ? `Linked to ${name}` : `${name} ${versionText(version)}`
    }
    case "disposable": {
      if (lifecycle.system === null) return null
      const system = template?.systems.find((candidate) => candidate.id === lifecycle.system)
      if (!isPreview(computer, template)) return system?.version ? `${name} ${versionText(system.version)}` : name
      return `Preview of ${name}`
    }
    default:
      return null
  }
}

/** What survives a stop, for a computer from a template. */
export function keepsText(kind: ComputerKind): string | null {
  switch (kind) {
    case "draft":
      return DRAFT_KEEPS
    case "linked":
      return RESETS
    case "disposable":
      return ENDS_WITH_PREVIEW
    default:
      return null
  }
}

/** The time a preview has left, as "42 min left" or "1 h 5 min left". */
export function leftText(deadline: number, now: number): string {
  const left = deadline - now
  if (left <= 0) return ENDING
  const minutes = Math.ceil(left / MINUTE_MS)
  if (minutes < MINUTES_PER_HOUR) return `${minutes} min left`
  const rest = minutes % MINUTES_PER_HOUR
  const hours = `${Math.floor(minutes / MINUTES_PER_HOUR)} h`
  return rest === 0 ? `${hours} left` : `${hours} ${rest} min left`
}

export function endsSoon(deadline: number, now: number): boolean {
  return deadline - now < SOON_MS
}

export function endsAt(deadline: number): string {
  return `Ends at ${new Date(deadline).toLocaleTimeString(undefined, { hour: "numeric", minute: "2-digit" })}`
}

/** The images a template can start from: those on the machine whose digest a draft pins. */
export function templateBases(images: ComputerImage[] | null): (ComputerImage & { local_digest: string })[] {
  return (images ?? []).filter((image): image is ComputerImage & { local_digest: string } => image.local_digest !== undefined)
}

export function editingText(name: string): string {
  return `Editing template ${name}. Changes stay private until you publish a version.`
}

export function templateOutdated(machine: string): string {
  return `Update Caudra on ${machine} to use templates.`
}

export function sealTitle(name: string): string {
  return `Seal ${name}?`
}

/** What sealing the draft does, which stops it first while it runs. */
export function sealDetail(running: boolean): string {
  const stops = running ? "Caudra stops the draft and saves its system as a candidate. Programs running in the draft end." : "Caudra saves the draft's system as a candidate."
  return `${stops} ${HOME_EXCLUDED} Starting the draft again makes the candidate out of date.`
}

export function publishTitle(name: string): string {
  return `Publish ${name}`
}

/** Who a new version reaches: the computers that follow the template at their next start, those that stay, and new
 * ones. */
export function publishReach(linked: Pick<Computer, "name" | "lifecycle">[], version: number): string[] {
  const following = linked.filter((computer) => computer.lifecycle?.pinned === null).map((computer) => computer.name)
  const pinned = linked.filter((computer) => computer.lifecycle?.pinned !== null).map((computer) => computer.name)
  const one = (names: string[], single: string, plural: string) => (names.length === 1 ? single : plural)
  return [
    ...(following.length > 0 ? [`${listed(following)} ${one(following, "moves", "move")} to ${versionText(version)} at ${one(following, "its", "their")} next start.`] : []),
    ...(pinned.length > 0 ? [`${listed(pinned)} ${one(pinned, "stays", "stay")} on ${one(pinned, "its", "their")} pinned version.`] : []),
    `New computers start from ${versionText(version)}.`,
  ]
}

export function makeCurrentTitle(version: number): string {
  return `Make ${versionText(version)} current?`
}

export function makeCurrentDetail(name: string, version: number): string {
  return `Computers that follow ${name} start from ${versionText(version)} at their next start. Their /home stays as it is.`
}

export function deleteVersionTitle(version: number | null): string {
  return version === null ? "Discard this candidate?" : `Delete ${versionText(version)}?`
}

export const DELETE_VERSION_DETAIL = "Caudra deletes its system disk. This cannot be undone."

/** What deleting version `version` of `template` does. Deleting the current version leaves the template with none until
 * another is made current or published. */
export function deleteVersionDetail(template: Pick<Template, "name" | "current">, version: number, others: number): string {
  if (template.current !== version) return DELETE_VERSION_DETAIL
  const after = others === 0
    ? `${versionText(version)} is the only version. Once it is deleted, no new computer can start from ${template.name} until you publish another version.`
    : `${versionText(version)} is the current version. Once it is deleted, ${template.name} has no current version until you make another one current.`
  return `${after} ${DELETE_VERSION_DETAIL}`
}

/** Why a system cannot be deleted yet, from what the node said needs it. */
export function blockedBy(references: string[]): string {
  return `It can't be deleted while ${listed(references)}.`
}

/** What stopping a linked computer loses, and what it keeps. */
export function resetDetail(version: number | null): string {
  const from = version === null ? "the template" : versionText(version)
  return `Stopping removes installed software and files outside /home. Your files in /home stay. The next start uses ${from}.`
}

export function discardTitle(name: string): string {
  return `Discard ${name}?`
}

export const DISCARD_DETAIL = "Caudra deletes the preview and everything in it. This cannot be undone."

export function removeDraftDetail(name: string): string {
  return `Caudra deletes the draft and the template ${name}, with its disk and /home. This cannot be undone.`
}

export function pinText(name: string, version: number | null, template: string): string {
  return version === null ? `${name} follows ${template} from its next start.` : `${name} stays on ${versionText(version)} from its next start.`
}

export function pinLabel(version: number): string {
  return `Pin to ${versionText(version)}`
}

export function followLabel(template: string): string {
  return `Follow ${template}`
}

export function publishedText(name: string, version: number): string {
  return `Published ${name} ${versionText(version)}.`
}

export function readyText(name: string): string {
  return `${name} is ready.`
}

export function candidateActions(sealedMs: number): string {
  return `Actions for the candidate sealed ${new Date(sealedMs).toLocaleString()}`
}
