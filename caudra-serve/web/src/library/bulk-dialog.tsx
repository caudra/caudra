import { Notice } from "#web/components/surfaces/notice"
import { Button } from "#web/components/ui/button"
import { Dialog, DialogBody, DialogClose, DialogContent, DialogDescription, DialogFooter, DialogHeader } from "#web/components/ui/dialog"
import { DialogHelpTitle } from "#web/docs/help-button"
import { HolderPicker } from "#web/library/holder-picker"
import { BulkRows } from "#web/library/wizard-parts"
import type { LibraryBulk } from "@/headless/use-library-bulk"
import { BULK_WAIT, BULK_WORDS, CANCEL, CHOOSE_HOLDERS, deleteHubDetail, DELETES_OWN_FILE, DONE, shareOwnCount, WORKING } from "@/library/text"

const SHEET = "sm:max-w-lg max-sm:h-[calc(100dvh-2rem)]"

/** The entries a delete takes, each with who loses it and, for the hub's own, that its file goes. */
function DeleteList({ bulk, label }: { bulk: LibraryBulk; label: (holder: string) => string }) {
  return (
    <ul className="flex flex-col divide-y" data-testid="hub-library-bulk-deleting">
      {bulk.entries.map((entry) => (
        <li key={entry.id} className="flex flex-col gap-0.5 py-2" data-entry={entry.id}>
          <span className="font-mono text-sm break-all">{entry.name}</span>
          <span className="text-xs text-muted-foreground">{deleteHubDetail(entry.holders.map((holder) => label(holder.holder)))}</span>
          {entry.source === "own" && <span className="text-xs text-muted-foreground" data-testid="hub-library-bulk-own">{DELETES_OWN_FILE}</span>}
        </li>
      ))}
    </ul>
  )
}

/** One bulk action over the chosen entries: whom to assign or unassign, or which entries a delete takes, then what the
 * hub did for each. It stays open while the hub works. */
export function BulkDialog({ bulk, label }: { bulk: LibraryBulk; label: (holder: string) => string }) {
  const { action, step } = bulk
  if (action === null) return null
  const words = BULK_WORDS[action]
  const assigning = action === "assign" || action === "unassign"
  const sharingOwn = action === "all_nodes_on" && bulk.ownCount > 0
  const running = step === "running"
  const ready = !assigning || bulk.holders.size > 0
  return (
    <Dialog open onOpenChange={(open) => { if (!open && !running) bulk.close() }}>
      <DialogContent className={SHEET} showCloseButton={!running} data-testid="hub-library-bulk" data-action={action}>
        <DialogHeader>
          <DialogHelpTitle topic="library-bulk">{words.title}</DialogHelpTitle>
          <DialogDescription>{words.detail}</DialogDescription>
        </DialogHeader>
        <DialogBody className="flex flex-col gap-3">
          {bulk.failure && <Notice tone="danger" role="alert" data-testid="hub-library-bulk-failed">{bulk.failure}</Notice>}
          {step === "choose" && assigning && <HolderPicker chosen={bulk.holders} onChange={bulk.setHolders} withHub={bulk.entries.some((entry) => entry.source === "library")} testId="hub-library-bulk-holders" />}
          {step === "choose" && action === "delete" && <DeleteList bulk={bulk} label={label} />}
          {step === "choose" && sharingOwn && <Notice tone="warning">{shareOwnCount(bulk.ownCount)}</Notice>}
          {running && <p role="status" className="text-muted-foreground" data-testid="hub-library-bulk-wait">{BULK_WAIT}</p>}
          {step === "results" && <BulkRows rows={bulk.rows} label={label} testId="hub-library-bulk-results" />}
        </DialogBody>
        <DialogFooter>
          {step === "results" || (step === "choose" && !assigning && !sharingOwn && action !== "delete")
            ? <DialogClose asChild><Button className="pointer-coarse:min-h-11" data-testid="hub-library-bulk-done">{DONE}</Button></DialogClose>
            : (
              <>
                <DialogClose asChild><Button variant="outline" disabled={running} className="pointer-coarse:min-h-11">{CANCEL}</Button></DialogClose>
                <Button
                  variant={action === "delete" ? "destructive" : "default"}
                  disabled={running || !ready}
                  title={ready ? undefined : CHOOSE_HOLDERS}
                  onClick={() => void bulk.run()}
                  className="pointer-coarse:min-h-11"
                  data-testid="hub-library-bulk-run"
                >
                  {running ? WORKING : words.run}
                </Button>
              </>
            )}
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}
