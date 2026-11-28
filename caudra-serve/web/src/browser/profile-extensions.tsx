import { useState } from "react"
import { XIcon } from "lucide-react"
import type { BrowserExtension } from "@/browser/schema"
import { errorMessage } from "@/lib/error-message"
import { Button } from "#web/components/ui/button"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { Input } from "#web/components/ui/input"

export const EXTENSIONS = "Extensions"
export const EXTENSION_DIRECTORY = "Extension directory"
export const NO_EXTENSIONS = "No extensions."
const EXTENSIONS_HELP = "Unpacked Manifest V3 extensions read and change every page in this profile, but not in incognito tabs. A change restarts the profile's browser and reopens its tabs."
const OWN_EXTENSIONS_HELP = "This project's own profile loads [browser] extensions from the config. Make a named profile to pick extensions here."
const DIRECTORY_PLACEHOLDER = "/path/to/extension"

/** The unpacked extensions a profile loads. `save` is `null` for the project's own profile, whose extensions come from the config. */
export function ProfileExtensions({ extensions, save, close }: {
  extensions: BrowserExtension[]
  save: ((directories: string[]) => Promise<void>) | null
  close: () => void
}) {
  const [directory, setDirectory] = useState("")
  const [busy, setBusy] = useState(false)
  const [refusal, setRefusal] = useState<string | null>(null)
  const paths = extensions.map((extension) => extension.path)
  const change = async (next: string[]) => {
    if (!save) return
    setBusy(true)
    setRefusal(null)
    try {
      await save(next)
      setDirectory("")
    } catch (error) {
      setRefusal(errorMessage(error))
    }
    setBusy(false)
  }
  return (
    <Dialog open onOpenChange={(open) => !open && close()}>
      <DialogContent className="browser-dialog">
        <form
          data-testid="browser-extensions"
          onSubmit={(event) => {
            event.preventDefault()
            const added = directory.trim()
            if (added) void change([...paths.filter((path) => path !== added), added])
          }}
        >
          <DialogHeader>
            <DialogTitle>{EXTENSIONS}</DialogTitle>
            <DialogDescription>{save ? EXTENSIONS_HELP : OWN_EXTENSIONS_HELP}</DialogDescription>
          </DialogHeader>
          <DialogBody>
            {extensions.length === 0 ? (
              <p className="text-sm text-muted-foreground">{NO_EXTENSIONS}</p>
            ) : (
              <ul className="flex flex-col gap-2" aria-label={EXTENSIONS}>
                {extensions.map((extension) => {
                  const title = extension.name ?? extension.path
                  return (
                    <li key={extension.path} className="flex items-center gap-2 text-sm">
                      <div className="min-w-0 flex-1">
                        <p className="truncate">
                          {title}
                          {extension.version && <span className="text-muted-foreground"> {extension.version}</span>}
                        </p>
                        <p className="truncate text-xs text-muted-foreground" title={extension.path}>{extension.path}</p>
                        {extension.error && <p className="text-xs text-destructive">{extension.error}</p>}
                      </div>
                      {save && (
                        <Button
                          type="button"
                          size="icon"
                          variant="ghost"
                          disabled={busy}
                          aria-label={`Remove ${title}`}
                          onClick={() => void change(paths.filter((path) => path !== extension.path))}
                        >
                          <XIcon />
                        </Button>
                      )}
                    </li>
                  )
                })}
              </ul>
            )}
            {save && (
              <div className="flex gap-2">
                <Input
                  aria-label={EXTENSION_DIRECTORY}
                  placeholder={DIRECTORY_PLACEHOLDER}
                  value={directory}
                  disabled={busy}
                  onChange={(event) => setDirectory(event.target.value)}
                  autoCapitalize="none"
                  autoCorrect="off"
                  autoComplete="off"
                  spellCheck={false}
                  aria-invalid={refusal !== null || undefined}
                />
                <Button type="submit" variant="outline" disabled={busy || directory.trim() === ""}>
                  Add
                </Button>
              </div>
            )}
            {refusal && (
              <p role="alert" className="text-sm text-destructive">
                {refusal}
              </p>
            )}
          </DialogBody>
          <DialogFooter>
            <Button type="button" variant="ghost" onClick={close}>
              Done
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  )
}
