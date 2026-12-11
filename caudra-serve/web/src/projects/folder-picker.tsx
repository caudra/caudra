import { ArrowUpIcon, FolderIcon, FolderPlusIcon, GitBranchIcon } from "lucide-react"
import { useEffect, useRef, useState, type KeyboardEvent, type ReactNode } from "react"
import { useShallow } from "zustand/react/shallow"

import { ServerText } from "#web/components/server-text"
import { Badge } from "#web/components/ui/badge"
import { Button } from "#web/components/ui/button"
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { Input } from "#web/components/ui/input"
import type { NodeId } from "@/lib/node"
import { baseName, childPath, completePath, folderCrumbs, parentPath, splitTyped, throughDotFolder } from "@/lib/paths"
import { toggleSetting } from "#web/lib/toggle-setting"
import { missingOf, type Folders } from "@/projects/api"
import { projectsOf, useApp } from "@/store"
import { errorMessage } from "@/lib/error-message"

export const FOLDER_PATH = "Folder path"
export const SHOW_HIDDEN = "Show hidden"
export const NO_FOLDERS = "No folders here."
export const HOME = "Home"
export const NEW_FOLDER = "New folder"
export const FOLDER_NAME = "Folder name"
export const OPEN = "Open"
export const PROJECT_BADGE = "Project"
export const INIT_GIT = "Initialize a git repository"
export const CREATE_AND = "Create and"
export const noFolderYet = (path: string) => `No folder at ${path} yet.`
const UP = "Up"
const CANCEL = "Cancel"
const SHORTCUTS = "Places"
const DESCRIPTION = "Open a folder or type its path. For a path that does not exist yet, you can create the folder."
const TRUNCATED = "Only the first folders show. Type a path to reach the others."
const LISTING = "Listing folders…"
const MAX_PROJECT_PARENTS = 8
const ROW = '[data-testid="folder-row"]'
const ITEM = '[data-testid="folder-item"]'
/** Shows a row's button once a pointer or the keyboard reaches the row; a small screen or a touch screen always shows it. */
const ON_ROW = "md:pointer-fine:opacity-0 group-hover/folder:opacity-100 group-focus-within/folder:opacity-100"

/** Whether the folder browser lists hidden folders, remembered by this browser. */
export const useShowHidden = toggleSetting("caudra-folders-hidden", { on: "true", off: "false", fallback: false })

/** The folders that hold `node`'s listed projects, the first {@link MAX_PROJECT_PARENTS}. */
function useProjectParents(node: NodeId): string[] {
  return useApp(
    useShallow((state) => [...new Set((projectsOf(state, node) ?? []).flatMap((project) => parentPath(project.root) ?? []))].slice(0, MAX_PROJECT_PARENTS))
  )
}

/** Moves the keyboard focus among the rows of `list` for an arrow, Home or End
 * key, and answers whether it did. */
function moveAmongRows(list: HTMLElement | null, key: string): boolean {
  const items = [...(list?.querySelectorAll<HTMLElement>(ITEM) ?? [])]
  const at = items.findIndex((item) => item.contains(document.activeElement))
  const next = { ArrowDown: at + 1, ArrowUp: Math.max(at - 1, 0), Home: 0, End: items.length - 1 }[key]
  const row = next === undefined ? undefined : items[Math.min(next, items.length - 1)]?.querySelector<HTMLElement>(ROW)
  row?.focus()
  return row !== undefined && row !== null
}

/** A dialog that browses `node`'s folders from `start`, or from its home or
 * first allowed root, and hands the folder shown to `pick`, or the path typed
 * once it lists, or a row's folder. A typed path that does not exist yet, or
 * a name under **New folder**, is created first. `pick` answers why it
 * refused, or null, which closes the dialog, and learns whether to make the
 * folder a git repository: with `offerGit`, a box offers it for a folder
 * the dialog created. `isListed` names the folders that are projects
 * already, which open rather than add. A folder inside a dot folder lists
 * its dot folders too. */
export function FolderPicker({
  node,
  title,
  action,
  start,
  pick,
  close,
  extra,
  offerGit = false,
  isListed = () => false,
}: {
  node: NodeId
  title: string
  action: string
  start?: string
  pick: (path: string, git: boolean) => Promise<string | null>
  close: () => void
  extra?: (shown: string | null) => ReactNode
  offerGit?: boolean
  isListed?: (path: string) => boolean
}) {
  const listFolders = useApp((state) => state.listFolders)
  const createFolder = useApp((state) => state.createFolder)
  const projectParents = useProjectParents(node)
  const [remembered, remember] = useShowHidden()
  const [throughDot, setThroughDot] = useState(false)
  const [listing, setListing] = useState<Folders | null>(null)
  const [typed, setTyped] = useState(start ?? "")
  const [missing, setMissing] = useState<{ typed: string; path: string } | null>(null)
  const [naming, setNaming] = useState<string | null>(null)
  const [git, setGit] = useState(true)
  const [error, setError] = useState<string | null>(null)
  const [picking, setPicking] = useState(false)
  const sequence = useRef(0)
  const shown = useRef(start)
  const created = useRef(new Set<string>())
  const rows = useRef<HTMLDivElement>(null)
  const hidden = remembered || throughDot

  const show = (folders: Folders, dotted: boolean) => {
    shown.current = folders.path
    setThroughDot(dotted)
    setListing(folders)
    setTyped(folders.path)
    setMissing(null)
    setError(null)
  }

  /** Lists `path`, its dot folders too when `withHidden`, else when they are
   * remembered or `path` goes through a dot folder, and answers the listing,
   * or null when it failed or a later one overtook it. A path that does not
   * exist yet is kept as missing rather than refused. */
  const list = async (path: string | undefined, withHidden?: boolean): Promise<Folders | null> => {
    const current = ++sequence.current
    const dotted = withHidden === undefined && path !== undefined && throughDotFolder(path)
    try {
      const folders = await listFolders(path, withHidden ?? (remembered || dotted), node)
      if (current !== sequence.current) return null
      show(folders, dotted)
      return folders
    } catch (failure) {
      if (current !== sequence.current) return null
      const absent = missingOf(failure)
      if (absent !== null && path !== undefined) {
        setMissing({ typed: path, path: absent })
        setError(null)
      } else {
        setError(errorMessage(failure))
      }
      return null
    }
  }

  /** Creates `path` and the folders missing above it, and shows it. */
  const create = async (path: string): Promise<Folders | null> => {
    const current = ++sequence.current
    try {
      const folders = await createFolder(path, node)
      created.current.add(folders.path)
      if (current === sequence.current) show(folders, false)
      return folders
    } catch (failure) {
      if (current === sequence.current) setError(errorMessage(failure))
      return null
    }
  }

  useEffect(() => {
    void list(shown.current)
    return () => {
      sequence.current++
    }
  }, [])

  const showHidden = (on: boolean) => {
    remember(on)
    void list(shown.current, on)
  }

  const trimmed = typed.trim()
  const atListing = listing !== null && (trimmed === listing.path || trimmed === childPath(listing.path, ""))
  const edited = trimmed !== "" && !atListing ? trimmed : null
  const absent = missing !== null && missing.typed === trimmed ? missing.path : null
  const fresh = absent !== null || (edited === null && listing !== null && created.current.has(listing.path))
  const labelFor = (path: string) => (isListed(path) ? OPEN : action)

  /** Picks `row`, else the folder the dialog points at: the one missing,
   * once created, the one shown, or the path typed, once it lists. */
  const choose = async (row?: string) => {
    if (listing === null) return
    setPicking(true)
    const target =
      row ?? (absent !== null ? (await create(absent))?.path : edited === null ? listing.path : (await list(edited))?.path)
    const refused = target === undefined ? undefined : await pick(target, offerGit && git && created.current.has(target))
    setPicking(false)
    if (refused === null) close()
    else if (refused !== undefined) setError(refused)
  }

  const makeFolder = async () => {
    const name = naming?.trim()
    if (!name || listing === null) return
    if (await create(childPath(listing.path, name))) setNaming(null)
  }

  /** Completes the last name of the path typed from the folder before it,
   * which lists first when it is not the one shown. */
  const complete = async () => {
    const split = splitTyped(trimmed)
    if (split === null) return
    const folders = split.folder === listing?.path ? listing : await list(split.folder)
    const completed = folders && completePath(trimmed, folders.path, folders.folders.map((folder) => folder.name))
    if (completed?.opens) await list(completed.opens)
    setTyped(completed?.path ?? trimmed)
  }

  const pathKeys = (event: KeyboardEvent) => {
    if (event.key === "ArrowDown") {
      if (moveAmongRows(rows.current, "Home")) event.preventDefault()
    } else if (event.key === "Tab" && !event.shiftKey && edited !== null && splitTyped(trimmed) !== null) {
      event.preventDefault()
      void complete()
    }
  }

  const rowKeys = (event: KeyboardEvent) => {
    if (event.key === "Backspace" && listing?.parent != null) {
      event.preventDefault()
      void list(listing.parent)
    } else if (moveAmongRows(rows.current, event.key)) {
      event.preventDefault()
    }
  }

  const namingKeys = (event: KeyboardEvent) => {
    if (event.key !== "Escape") return
    event.preventDefault()
    event.stopPropagation()
    setNaming(null)
  }

  const places = [
    ...(listing === null || listing.home ? [{ name: HOME, path: listing?.home ?? undefined }] : []),
    ...(listing?.roots ?? []).map((root) => ({ name: root, path: root })),
    ...projectParents.map((parent) => ({ name: parent, path: parent })),
  ].filter((place, index, all) => all.findIndex((other) => other.path === place.path) === index)

  const footer =
    listing === null
      ? action
      : absent !== null
        ? `${CREATE_AND} ${action.toLowerCase()} ${baseName(absent)}`
        : `${edited === null ? labelFor(listing.path) : action} ${baseName(edited ?? listing.path)}`

  return (
    <Dialog open onOpenChange={(open) => !open && close()}>
      <DialogContent
        className="flex max-h-[85dvh] flex-col sm:max-w-lg"
        data-testid="folder-picker"
        onEscapeKeyDown={(event) => naming !== null && event.preventDefault()}
      >
        <DialogHeader>
          <DialogTitle>{title}</DialogTitle>
          <DialogDescription>{DESCRIPTION}</DialogDescription>
        </DialogHeader>
        <div role="group" aria-label={SHORTCUTS} className="flex flex-wrap gap-1">
          {places.map((place) => (
            <Button
              key={place.path ?? HOME}
              type="button"
              size="sm"
              variant="outline"
              className="h-7 max-w-full truncate text-xs pointer-coarse:min-h-11"
              title={place.path}
              onClick={() => void list(place.path)}
              data-testid="folder-shortcut"
            >
              {place.name}
            </Button>
          ))}
        </div>
        {listing !== null && (
          <nav aria-label={FOLDER_PATH} className="flex flex-wrap items-center text-xs">
            {folderCrumbs(listing.path).map((crumb, index, crumbs) => (
              <span key={crumb.path} className="flex items-center">
                {index > 1 && <span className="px-0.5 text-muted-foreground">/</span>}
                <button
                  type="button"
                  className="rounded-sm px-1 py-0.5 hover:bg-accent focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring pointer-coarse:min-h-11"
                  aria-current={index === crumbs.length - 1 ? "location" : undefined}
                  onClick={() => void list(crumb.path)}
                >
                  {crumb.name}
                </button>
              </span>
            ))}
          </nav>
        )}
        <form
          className="flex gap-1"
          onSubmit={(event) => {
            event.preventDefault()
            if (trimmed) void list(trimmed)
          }}
        >
          <Input
            value={typed}
            onChange={(event) => setTyped(event.target.value)}
            onKeyDown={pathKeys}
            aria-label={FOLDER_PATH}
            className="h-8 text-xs"
            data-testid="folder-path"
          />
          <Button
            type="button"
            size="icon"
            variant="outline"
            className="size-8 shrink-0 pointer-coarse:size-11"
            title={UP}
            aria-label={UP}
            disabled={listing?.parent == null}
            onClick={() => listing?.parent != null && void list(listing.parent)}
          >
            <ArrowUpIcon />
          </Button>
          <Button
            type="button"
            size="icon"
            variant="outline"
            className="size-8 shrink-0 pointer-coarse:size-11"
            title={NEW_FOLDER}
            aria-label={NEW_FOLDER}
            disabled={listing === null}
            onClick={() => setNaming("")}
            data-testid="folder-new"
          >
            <FolderPlusIcon />
          </Button>
        </form>
        <label className="flex items-center gap-1.5 text-xs">
          <input type="checkbox" checked={hidden} onChange={(event) => showHidden(event.target.checked)} data-testid="folder-hidden" />
          {SHOW_HIDDEN}
        </label>
        {error !== null && (
          <p role="alert" className="break-words text-xs text-destructive">
            <ServerText message={error} />
          </p>
        )}
        {naming !== null && (
          <form
            className="flex gap-1"
            onSubmit={(event) => {
              event.preventDefault()
              void makeFolder()
            }}
          >
            <Input
              autoFocus
              value={naming}
              onChange={(event) => setNaming(event.target.value)}
              onKeyDown={namingKeys}
              aria-label={FOLDER_NAME}
              placeholder={FOLDER_NAME}
              className="h-8 text-xs"
              data-testid="folder-name"
            />
            <Button type="submit" size="sm" className="h-8 shrink-0 pointer-coarse:min-h-11" disabled={!naming.trim()}>
              {NEW_FOLDER}
            </Button>
          </form>
        )}
        <div ref={rows} className="min-h-24 flex-1 overflow-auto rounded-md border" role="group" aria-label={listing?.path} onKeyDown={rowKeys}>
          {absent !== null ? (
            <p className="p-2 text-xs text-muted-foreground" data-testid="folder-missing">
              {noFolderYet(absent)}
            </p>
          ) : listing === null ? (
            error === null && <p className="p-2 text-xs text-muted-foreground">{LISTING}</p>
          ) : listing.folders.length === 0 ? (
            <p className="p-2 text-xs text-muted-foreground">{NO_FOLDERS}</p>
          ) : (
            listing.folders.map((folder) => {
              const path = childPath(listing.path, folder.name)
              const label = labelFor(path)
              return (
                <div key={folder.name} className="group/folder flex items-center pr-1 hover:bg-accent focus-within:bg-accent" data-testid="folder-item">
                  <button
                    type="button"
                    className="flex min-w-0 flex-1 items-center gap-2 px-2 py-1 text-left text-xs focus-visible:outline-none pointer-coarse:min-h-11"
                    onClick={() => void list(path)}
                    data-testid="folder-row"
                    data-repository={folder.repository || undefined}
                    data-listed={isListed(path) || undefined}
                  >
                    {folder.repository ? <GitBranchIcon className="size-3.5 shrink-0" aria-label="Git repository" /> : <FolderIcon className="size-3.5 shrink-0" />}
                    <span className="truncate">{folder.name}</span>
                    {isListed(path) && (
                      <Badge variant="secondary" className="h-4 px-1.5" data-testid="folder-project">
                        {PROJECT_BADGE}
                      </Badge>
                    )}
                  </button>
                  <Button
                    type="button"
                    size="xs"
                    variant="ghost"
                    className={`shrink-0 pointer-coarse:min-h-11 ${ON_ROW}`}
                    aria-label={`${label} ${folder.name}`}
                    disabled={picking}
                    onClick={() => void choose(path)}
                    data-testid="folder-row-action"
                  >
                    {label}
                  </Button>
                </div>
              )
            })
          )}
          {absent === null && listing?.truncated && <p className="p-2 text-xs text-muted-foreground">{TRUNCATED}</p>}
        </div>
        {offerGit && fresh && (
          <label className="flex items-center gap-1.5 text-xs">
            <input type="checkbox" checked={git} onChange={(event) => setGit(event.target.checked)} data-testid="folder-git" />
            {INIT_GIT}
          </label>
        )}
        <DialogFooter>
          <Button type="button" variant="ghost" onClick={close}>
            {CANCEL}
          </Button>
          {extra?.(listing?.path ?? null)}
          <Button type="button" disabled={listing === null || picking} onClick={() => void choose()} data-testid="folder-pick">
            {footer}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}
