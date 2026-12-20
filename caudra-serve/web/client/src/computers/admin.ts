import type { AdminAccess, Computer, TemplateCatalog } from "@/computers/api"
import { kindOf } from "@/computers/templates"
import { isUp } from "@/computers/text"

export const ADMIN_ACCESS = "Administrator access"
export const CHANGE_ADMIN = "Administrator access…"
export const CHANGE = "Change…"
export const ADMIN_ALLOWED = "Allowed"
export const ADMIN_RESTRICTED = "Restricted"
export const ADMIN_ALLOWED_DETAIL = "The image decides. Caudra's images allow sudo without a password."
export const ADMIN_RESTRICTED_DETAIL = "Turns off sudo and other set-user-ID programs at every start. Commands and file operations run as the image's user."
export const RESTRICT_ADMIN = "Restrict administrator access"
export const RESTRICT_ADMIN_HINT = "Turns off sudo and other set-user-ID programs at every start."
export const ADMIN_RESTRICTED_PILL = "Admin restricted"
export const DRAFT_ADMIN_DETAIL = "Applies to the versions you seal next. The draft itself is never restricted."
export const NEXT_START_DETAIL = "Applies from its next start."
export const FROM_VERSION = "Set by its template version."
export const ADMIN_STOP_FIRST = "Stop the computer to change this."
export const ADMIN_UNSUPPORTED = "This machine cannot restrict administrator access. Update Caudra there, or start with administrator access allowed."
export const ALLOW_ADMIN = "Allow administrator access"
export const SAVE = "Save"
export const SAVING = "Saving…"

const LABELS: Record<AdminAccess, string> = { allowed: ADMIN_ALLOWED, restricted: ADMIN_RESTRICTED }

export function adminLabel(admin: AdminAccess): string {
  return LABELS[admin]
}

/** Whether `catalog` says its node restricts administrator access in this page's protocol. */
export function adminSupported(catalog: TemplateCatalog | null): boolean {
  return catalog?.state === "ready" && catalog.admin
}

/** Whether a person may set `computer`'s administrator access: a draft or an independent computer on a node that tells
 * it. Linked and disposable computers take it from their template version. */
export function adminEditable(computer: Pick<Computer, "admin" | "lifecycle">): boolean {
  const kind = kindOf(computer)
  return computer.admin !== undefined && (kind === "draft" || kind === "independent")
}

/** Why `computer`'s administrator access cannot change now: an independent computer changes only while stopped. */
export function adminBlocked(computer: Pick<Computer, "state" | "lifecycle">): string | null {
  return kindOf(computer) === "independent" && isUp(computer) ? ADMIN_STOP_FIRST : null
}

/** What `computer`'s administrator access is and where it comes from, null on a node that does not tell it. */
export function adminText(computer: Pick<Computer, "admin" | "lifecycle">): string | null {
  if (computer.admin === undefined) return null
  const label = adminLabel(computer.admin)
  switch (kindOf(computer)) {
    case "draft":
      return `${label}. ${DRAFT_ADMIN_DETAIL}`
    case "linked":
    case "disposable":
      return `${label}. ${FROM_VERSION}`
    default:
      return label
  }
}

/** What a disposable from a template version gets, which the version sets. */
export function versionAdminText(admin: AdminAccess): string {
  return `${ADMIN_ACCESS}: ${adminLabel(admin)}. Set by this version.`
}

export function adminTitle(name: string): string {
  return `${ADMIN_ACCESS} for ${name}`
}
