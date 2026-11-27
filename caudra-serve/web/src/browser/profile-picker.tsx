import { useState, type FormEvent } from "react"
import { CircleUserRoundIcon, PlusIcon } from "lucide-react"
import type { BrowserProfile } from "@/browser/schema"
import { errorMessage } from "@/lib/error-message"
import { Button } from "#web/components/ui/button"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuRadioGroup,
  DropdownMenuRadioItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger
} from "#web/components/ui/dropdown-menu"
import { Input } from "#web/components/ui/input"
import type { browserClient } from "./client"

export const PROFILE_PICKER = "Browser profile"
export const PROJECT_PROFILE = "Project profile"
export const NEW_PROFILE = "New profile…"
export const PROFILE_NAME = "Profile name"
const PROFILE_HELP = "Projects that use the same profile share its cookies and logins. Switching closes this project's tabs."
const NAME_HELP = "Use lowercase letters, digits, - and _, starting with a letter or digit."
/** The radio value of the project's own profile. A profile name starts with a letter or digit, so none takes it. */
const OWN = "-"

type ProfileClient = Pick<ReturnType<typeof browserClient>, "profiles" | "createProfile" | "useProfile">

type Props = {
  profile: string | null
  client: ProfileClient
  /** Runs once the project uses the chosen profile and its tabs in the one it used have closed. */
  chosen: () => void
  setError: (error: string | null) => void
}

/** The profile the project's browser runs with, and the named ones it can switch to. */
export function ProfilePicker({ profile, client, chosen, setError }: Props) {
  const [profiles, setProfiles] = useState<BrowserProfile[]>([])
  const [creating, setCreating] = useState(false)
  const load = (open: boolean) => {
    if (open) client.profiles().then(setProfiles, (error: unknown) => setError(errorMessage(error)))
  }
  const choose = async (name: string | null) => {
    if (name === profile) return
    try {
      await client.useProfile(name)
      chosen()
    } catch (error) {
      setError(errorMessage(error))
    }
  }
  const label = profile ?? PROJECT_PROFILE
  return (
    <>
      <DropdownMenu onOpenChange={load}>
        <DropdownMenuTrigger className="browser-button" aria-label={`${PROFILE_PICKER}: ${label}`} title={PROFILE_PICKER} data-testid="browser-profile">
          <CircleUserRoundIcon />
          <span className="browser-label">{label}</span>
        </DropdownMenuTrigger>
        <DropdownMenuContent align="end" className="w-64">
          <DropdownMenuLabel>{PROFILE_PICKER}</DropdownMenuLabel>
          <DropdownMenuRadioGroup value={profile ?? OWN} onValueChange={(value) => void choose(value === OWN ? null : value)}>
            <DropdownMenuRadioItem value={OWN}>{PROJECT_PROFILE}</DropdownMenuRadioItem>
            {profiles.map((shown) => (
              <DropdownMenuRadioItem key={shown.name} value={shown.name}>
                <span className="truncate">{shown.name}</span>
              </DropdownMenuRadioItem>
            ))}
          </DropdownMenuRadioGroup>
          <DropdownMenuSeparator />
          <DropdownMenuItem onSelect={() => setCreating(true)}>
            <PlusIcon />
            {NEW_PROFILE}
          </DropdownMenuItem>
          <p className="px-2 py-1.5 text-xs text-muted-foreground">{PROFILE_HELP}</p>
        </DropdownMenuContent>
      </DropdownMenu>
      {creating && (
        <CreateProfile
          create={async (name) => {
            await client.createProfile(name)
            await choose(name)
          }}
          close={() => setCreating(false)}
        />
      )}
    </>
  )
}

function CreateProfile({ create, close }: { create: (name: string) => Promise<void>; close: () => void }) {
  const [name, setName] = useState("")
  const [busy, setBusy] = useState(false)
  const [refusal, setRefusal] = useState<string | null>(null)
  const submit = async (event: FormEvent) => {
    event.preventDefault()
    setBusy(true)
    try {
      await create(name.trim())
      close()
    } catch (error) {
      setRefusal(errorMessage(error))
      setBusy(false)
    }
  }
  return (
    <Dialog open onOpenChange={(open) => !open && close()}>
      <DialogContent className="browser-dialog">
        <form onSubmit={(event) => void submit(event)} data-testid="browser-new-profile">
          <DialogHeader>
            <DialogTitle>{NEW_PROFILE}</DialogTitle>
            <DialogDescription>{NAME_HELP}</DialogDescription>
          </DialogHeader>
          <DialogBody>
            <Input
              autoFocus
              aria-label={PROFILE_NAME}
              value={name}
              disabled={busy}
              onChange={(event) => setName(event.target.value)}
              autoCapitalize="none"
              autoCorrect="off"
              autoComplete="off"
              spellCheck={false}
              aria-invalid={refusal !== null || undefined}
            />
            {refusal && (
              <p role="alert" className="text-sm text-destructive">
                {refusal}
              </p>
            )}
          </DialogBody>
          <DialogFooter>
            <Button type="button" variant="ghost" onClick={close}>
              Cancel
            </Button>
            <Button type="submit" disabled={busy || name.trim() === ""}>
              Create and use
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  )
}
