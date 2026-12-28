import { useState, type FormEvent } from "react"
import { CircleUserRoundIcon, CookieIcon, PlusIcon, PuzzleIcon, ShieldIcon, XIcon } from "lucide-react"
import type { BrowserExtension, BrowserProfile } from "@/browser/schema"
import { errorMessage } from "@/lib/error-message"
import type { NodeId } from "@/lib/node"
import type { SpaceId } from "@/spaces/api"
import { Button } from "#web/components/ui/button"
import { Dialog, DialogBody, DialogContent, DialogDescription, DialogFooter, DialogForm, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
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
import { useNewHome } from "#web/spaces/page-scope"
import type { browserClient } from "./client"
import { IMPORT_COOKIES, ProfileCookies } from "./profile-cookies"
import { EXTENSIONS, ProfileExtensions } from "./profile-extensions"

export const PROFILE_PICKER = "Browser profile"
export const PROJECT_PROFILE = "Project profile"
export const NEW_PROFILE = "New profile"
export const PROFILE_NAME = "Profile name"
const PROFILE_HELP = "Projects that use the same profile share its cookies and logins. Switching closes this project's tabs."
const NAME_HELP = "Use lowercase letters, digits, - and _, starting with a letter or digit."
export const FILTER_LISTS = "Filter lists"
export const FILTER_LIST_SOURCE = "Filter list URL or path"
export const NO_FILTER_LISTS = "No filter lists."
const FILTERS_HELP = "Block ads and trackers in every tab of this profile, incognito ones too. Changes apply to the next request."
const OWN_FILTERS_HELP = "This project's own profile uses [browser] filter_lists from the config. Make a named profile to pick lists here."
const SOURCE_PLACEHOLDER = "https://… or /path/to/list.txt"
const PRESETS: Record<string, string> = { easylist: "EasyList", easyprivacy: "EasyPrivacy" }
/** The radio value of the project's own profile. A profile name starts with a letter or digit, so none takes it. */
const OWN = "-"

type ProfileClient = Pick<
  ReturnType<typeof browserClient>,
  "profiles" | "createProfile" | "useProfile" | "setFilterLists" | "setExtensions" | "previewCookies" | "importCookies"
>

type Props = {
  /** The machine of the browser, which keeps the named profiles. */
  node: NodeId
  profile: string | null
  /** The lists the project's profile filters with. */
  filterLists: string[]
  /** The unpacked extensions the project's profile loads. */
  extensions: BrowserExtension[]
  client: ProfileClient
  /** Runs once the project uses the chosen profile and its tabs in the one it used have closed. */
  chosen: () => void
  setError: (error: string | null) => void
}

/** The profile the project's browser runs with, and the named ones it can switch to. */
export function ProfilePicker({ node, profile, filterLists, extensions, client, chosen, setError }: Props) {
  const [profiles, setProfiles] = useState<BrowserProfile[]>([])
  const [creating, setCreating] = useState(false)
  const [filtering, setFiltering] = useState(false)
  const [extending, setExtending] = useState(false)
  const [importing, setImporting] = useState(false)
  const keep = (saved: BrowserProfile) =>
    setProfiles((shown) =>
      shown.some((item) => item.name === saved.name)
        ? shown.map((item) => (item.name === saved.name ? saved : item))
        : [...shown, saved]
    )
  const shownProfile = profiles.find((shown) => shown.name === profile)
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
            {`${NEW_PROFILE}…`}
          </DropdownMenuItem>
          <DropdownMenuItem onSelect={() => setFiltering(true)}>
            <ShieldIcon />
            {`${FILTER_LISTS}…`}
          </DropdownMenuItem>
          <DropdownMenuItem onSelect={() => setExtending(true)}>
            <PuzzleIcon />
            {`${EXTENSIONS}…`}
          </DropdownMenuItem>
          <DropdownMenuItem onSelect={() => setImporting(true)}>
            <CookieIcon />
            {`${IMPORT_COOKIES}…`}
          </DropdownMenuItem>
          <p className="px-2 py-1.5 text-xs text-muted-foreground">{PROFILE_HELP}</p>
        </DropdownMenuContent>
      </DropdownMenu>
      {filtering && (
        <FilterLists
          lists={shownProfile?.filterLists ?? filterLists}
          save={profile === null ? null : async (lists) => keep(await client.setFilterLists(profile, lists))}
          close={() => setFiltering(false)}
        />
      )}
      {extending && (
        <ProfileExtensions
          extensions={shownProfile?.extensions ?? extensions}
          save={profile === null ? null : async (directories) => keep(await client.setExtensions(profile, directories))}
          close={() => setExtending(false)}
        />
      )}
      {importing && (
        <ProfileCookies
          profile={profile}
          preview={client.previewCookies}
          run={client.importCookies}
          close={() => setImporting(false)}
        />
      )}
      {creating && (
        <CreateProfile
          node={node}
          create={async (name, space) => {
            await client.createProfile(name, space)
            await choose(name)
          }}
          close={() => setCreating(false)}
        />
      )}
    </>
  )
}

/** The lists a profile filters with. `save` is `null` for the project's own profile, whose lists come from the config. */
function FilterLists({ lists, save, close }: {
  lists: string[]
  save: ((lists: string[]) => Promise<void>) | null
  close: () => void
}) {
  const [source, setSource] = useState("")
  const [busy, setBusy] = useState(false)
  const [refusal, setRefusal] = useState<string | null>(null)
  const change = async (next: string[]) => {
    if (!save) return
    setBusy(true)
    setRefusal(null)
    try {
      await save(next)
      setSource("")
    } catch (error) {
      setRefusal(errorMessage(error))
    }
    setBusy(false)
  }
  const add = (list: string) => void change([...lists.filter((shown) => shown !== list), list])
  const missingPresets = Object.keys(PRESETS).filter((preset) => !lists.includes(preset))
  return (
    <Dialog open onOpenChange={(open) => !open && close()}>
      <DialogContent className="browser-dialog">
        <form
          data-testid="browser-filter-lists"
          onSubmit={(event) => {
            event.preventDefault()
            if (source.trim()) add(source.trim())
          }}
        >
          <DialogHeader>
            <DialogTitle>{FILTER_LISTS}</DialogTitle>
            <DialogDescription>{save ? FILTERS_HELP : OWN_FILTERS_HELP}</DialogDescription>
          </DialogHeader>
          <DialogBody>
            {lists.length === 0 ? (
              <p className="text-sm text-muted-foreground">{NO_FILTER_LISTS}</p>
            ) : (
              <ul className="flex flex-col gap-1" aria-label={FILTER_LISTS}>
                {lists.map((list) => (
                  <li key={list} className="flex items-center gap-2 text-sm">
                    <span className="min-w-0 flex-1 truncate" title={list}>{PRESETS[list] ?? list}</span>
                    {save && (
                      <Button
                        type="button"
                        size="icon"
                        variant="ghost"
                        disabled={busy}
                        aria-label={`Remove ${PRESETS[list] ?? list}`}
                        onClick={() => void change(lists.filter((shown) => shown !== list))}
                      >
                        <XIcon />
                      </Button>
                    )}
                  </li>
                ))}
              </ul>
            )}
            {save && (
              <>
                {missingPresets.length > 0 && (
                  <div className="flex flex-wrap gap-2">
                    {missingPresets.map((preset) => (
                      <Button key={preset} type="button" variant="outline" size="sm" disabled={busy} onClick={() => add(preset)}>
                        <PlusIcon />
                        {PRESETS[preset]}
                      </Button>
                    ))}
                  </div>
                )}
                <div className="flex gap-2">
                  <Input
                    aria-label={FILTER_LIST_SOURCE}
                    placeholder={SOURCE_PLACEHOLDER}
                    value={source}
                    disabled={busy}
                    onChange={(event) => setSource(event.target.value)}
                    autoCapitalize="none"
                    autoCorrect="off"
                    autoComplete="off"
                    spellCheck={false}
                    aria-invalid={refusal !== null || undefined}
                  />
                  <Button type="submit" variant="outline" disabled={busy || source.trim() === ""}>
                    Add
                  </Button>
                </div>
              </>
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

function CreateProfile({ node, create, close }: {
  node: NodeId
  create: (name: string, space: SpaceId | undefined) => Promise<void>
  close: () => void
}) {
  const home = useNewHome({ node, at: "sidebar" })
  const [name, setName] = useState("")
  const [busy, setBusy] = useState(false)
  const [refusal, setRefusal] = useState<string | null>(null)
  const submit = async (event: FormEvent) => {
    event.preventDefault()
    setBusy(true)
    try {
      await create(name.trim(), home.space)
      close()
    } catch (error) {
      setRefusal(errorMessage(error))
      setBusy(false)
    }
  }
  return (
    <Dialog open onOpenChange={(open) => !open && close()}>
      <DialogContent className="browser-dialog">
        <DialogForm onSubmit={(event) => void submit(event)} data-testid="browser-new-profile">
          <DialogHeader>
            <DialogTitle>{home.title(NEW_PROFILE)}</DialogTitle>
            <DialogDescription>{NAME_HELP}</DialogDescription>
          </DialogHeader>
          <DialogBody className="flex flex-col gap-3">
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
            {home.field}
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
            <Button type="submit" disabled={busy || home.gone || name.trim() === ""}>
              Create and use
            </Button>
          </DialogFooter>
        </DialogForm>
      </DialogContent>
    </Dialog>
  )
}
