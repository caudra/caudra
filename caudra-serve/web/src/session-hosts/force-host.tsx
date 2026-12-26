import { ConfirmAction } from "#web/components/surfaces/confirm-action"
import { FORCE_HOST, FORCE_HOST_DETAIL, type ForcedHostAction } from "@/sessions/hosts"

/** Asks before `action` cancels the work of a busy host. */
export function ForceHost({ action, force, close }: { action: ForcedHostAction; force: () => void; close: () => void }) {
  return <ConfirmAction {...FORCE_HOST[action]} detail={FORCE_HOST_DETAIL} open onOpenChange={(open) => !open && close()} onConfirm={force} testId={`force-host-${action}`} />
}
