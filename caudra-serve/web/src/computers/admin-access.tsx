import { useId } from "react"
import { ShieldOffIcon } from "lucide-react"

import { ADMIN_RESTRICTED_PILL, RESTRICT_ADMIN, RESTRICT_ADMIN_HINT } from "@/computers/admin"
import type { Computer } from "@/computers/api"
import { kindOf } from "@/computers/templates"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { Checkbox } from "#web/components/ui/checkbox"

/** Asks to restrict administrator access of a computer about to start from an image. */
export function RestrictAdminField({ checked, change, disabled, testId }: { checked: boolean; change: (checked: boolean) => void; disabled: boolean; testId: string }) {
  const id = useId()
  return (
    <label className="flex min-h-9 items-start gap-2 text-sm pointer-coarse:min-h-11">
      <Checkbox className="mt-0.5" checked={checked} disabled={disabled} onCheckedChange={(next) => change(next === true)} aria-describedby={`${id}-hint`} data-testid={testId} />
      <span className="flex min-w-0 flex-col gap-0.5">
        <span className="font-medium">{RESTRICT_ADMIN}</span>
        <span id={`${id}-hint`} className="text-xs text-muted-foreground">{RESTRICT_ADMIN_HINT}</span>
      </span>
    </label>
  )
}

/** Says a computer runs with administrator access restricted. A draft never restricts itself, so it shows none. */
export function AdminPill({ computer }: { computer: Pick<Computer, "admin" | "lifecycle"> }) {
  if (computer.admin !== "restricted" || kindOf(computer) === "draft") return null
  return <StatusPill size="sm" tone="muted" icon={ShieldOffIcon} label={ADMIN_RESTRICTED_PILL} data-testid="computer-admin-restricted" />
}
