import { Sticky } from "#web/components/surfaces/sticky"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { EDITOR_KEYS, KEY_GROUPS, MAC, keyLabel, keysOf } from "./keys"

export const HELP_TITLE = "Image editor shortcuts"

/** The editor's shortcuts by group, opened with `?` or the keyboard button. */
export function EditorHelp({ open, onOpenChange }: { open: boolean; onOpenChange: (open: boolean) => void }) {
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="sm:max-w-lg">
        <DialogHeader>
          <DialogTitle>{HELP_TITLE}</DialogTitle>
          <DialogDescription>The keys follow Excalidraw. Escape steps back one thing at a time.</DialogDescription>
        </DialogHeader>
        <HelpKeys />
      </DialogContent>
    </Dialog>
  )
}

/** The key rows, a component of their own so that the closed dialog, which
 * mounts no content, builds none of them. */
function HelpKeys() {
  return (
    <DialogBody className="space-y-4">
      {KEY_GROUPS.map((group) => (
        <section key={group} aria-label={group}>
          <Sticky className="-mx-4 -mt-1 mb-1 px-4 py-1"><h3 className="text-sm font-medium text-muted-foreground">{group}</h3></Sticky>
          <dl className="space-y-2 text-sm">
            {EDITOR_KEYS.filter((entry) => entry.group === group).map((entry) => (
              <div key={entry.id} className="flex items-center justify-between gap-4">
                <dt>{entry.label}</dt>
                <dd className="flex flex-wrap justify-end gap-1">
                  {keysOf(entry, MAC).map((keys) => (
                    <kbd key={keys} className="rounded border bg-muted px-2 py-1 font-mono text-xs">
                      {keyLabel(keys, MAC)}
                    </kbd>
                  ))}
                </dd>
              </div>
            ))}
          </dl>
        </section>
      ))}
    </DialogBody>
  )
}
