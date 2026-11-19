import { ArrowUpIcon, FolderIcon, GitBranchIcon } from "lucide-react"
import { useEffect, useRef, useState, type KeyboardEvent, type ReactNode } from "react"
import { useShallow } from "zustand/react/shallow"

import { ServerText } from "#web/components/server-text"
import { Button } from "#web/components/ui/button"
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "#web/components/ui/dialog"
import { Input } from "#web/components/ui/input"
import type { NodeId } from "@/lib/node"
import { baseName, childPath, folderCrumbs, parentPath, throughDotFolder } from "@/lib/paths"
import { toggleSetting } from "#web/lib/toggle-setting"
import type { Folders } from "@/projects/api"
import { projectsOf, useApp } from "@/store"
import { errorMessage } from "@/lib/error-message"

export const FOLDER_PATH = "Folder path"
export const SHOW_HIDDEN = "Show hidden"
export const NO_FOLDERS = "No folders here."
export const HOME = "Home"
const UP = "Up"
const CANCEL = "Cancel"
const SHORTCUTS = "Places"
const DESCRIPTION = "Open a folder, or type its path, then choose it."
const TRUNCATED = "Only the first folders show. Type a path to reach the others."
const LISTING = "Listing folders…"
const MAX_PROJECT_PARENTS = 8

/** Whether the folder browser lists hidden folders, remembered by this browser. */
export const useShowHidden = toggleSetting("caudra-folders-hidden", { on: "true", off: "false", fallback: false })

/** The folders that hold `node`'s listed projects, the first {@link MAX_PROJECT_PARENTS}. */
function useProjectParents(node: NodeId): string[] {
  return useApp(
    useShallow((state) => [...new Set((projectsOf(state, node) ?? []).flatMap((project) => parentPath(project.root) ?? []))].slice(0, MAX_PROJECT_PARENTS))
  )
}

/** A dialog that browses `node`'s folders from `start`, or from its home or
 * first allowed root, and hands the folder shown to `pick`, or the path typed
 * once it lists. `pick` answers why it refused, or null, which closes the
 * dialog. A folder inside a dot folder lists its dot folders too. */
export function FolderPicker({
  node,
  title,
  action,
  start,
  pick,
  close,
  extra,
}: {
  node: NodeId
  title: string
  action: string
  start?: string
  pick: (path: string) => Promise<string | null>
  close: () => void
  extra?: (shown: string | null) => ReactNode
}) {
  const listFolders = useApp((state) => state.listFolders)
  const projectParents = useProjectParents(node)
  const [remembered, remember] = useShowHidden()
  const [throughDot, setThroughDot] = useState(false)
  const [listing, setListing] = useState<Folders | null>(null)
  const [typed, setTyped] = useState(start ?? "")
  const [error, setError] = useState<string | null>(null)
  const [picking, setPicking] = useState(false)
  const sequence = useRef(0)
  const shown = useRef(start)
  const hidden = remembered || throughDot

  /** Lists `path`, its dot folders too when `withHidden`, else when they are
   * remembered or `path` goes through a dot folder, and answers the listing,
   * or null when it failed or a later one overtook it. */
  const list = async (path: string | undefined, withHidden?: boolean): Promise<Folders | null> => {
    const current = ++sequence.current
    const dotted = withHidden === undefined && path !== undefined && throughDotFolder(path)
    try {
      const folders = await listFolders(path, withHidden ?? (remembered || dotted), node)
      if (current !== sequence.current) return null
      shown.current = folders.path
      setThroughDot(dotted)
      setListing(folders)
      setTyped(folders.path)
      setError(null)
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
  const edited = trimmed !== "" && trimmed !== listing?.path ? trimmed : null

  const choose = async () => {
    if (listing === null) return
    setPicking(true)
    const target = edited === null ? listing.path : (await list(edited))?.path
    const refused = target === undefined ? undefined : await pick(target)
    setPicking(false)
    if (refused === null) close()
    else if (refused !== undefined) setError(refused)
  }

  const goUp = (event: KeyboardEvent) => {
    if (event.key !== "Backspace" || listing?.parent == null) return
    event.preventDefault()
    void list(listing.parent)
  }

  const places = [
    ...(listing === null || listing.home ? [{ name: HOME, path: listing?.home ?? undefined }] : []),
    ...(listing?.roots ?? []).map((root) => ({ name: root, path: root })),
    ...projectParents.map((parent) => ({ name: parent, path: parent })),
  ].filter((place, index, all) => all.findIndex((other) => other.path === place.path) === index)

  return (
    <Dialog open onOpenChange={(open) => !open && close()}>
      <DialogContent className="flex max-h-[85dvh] flex-col sm:max-w-lg" data-testid="folder-picker">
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
            if (typed.trim()) void list(typed.trim())
          }}
        >
          <Input value={typed} onChange={(event) => setTyped(event.target.value)} aria-label={FOLDER_PATH} className="h-8 text-xs" data-testid="folder-path" />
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
        <div className="min-h-24 flex-1 overflow-auto rounded-md border" role="group" aria-label={listing?.path} onKeyDown={goUp}>
          {listing === null ? (
            error === null && <p className="p-2 text-xs text-muted-foreground">{LISTING}</p>
          ) : listing.folders.length === 0 ? (
            <p className="p-2 text-xs text-muted-foreground">{NO_FOLDERS}</p>
          ) : (
            listing.folders.map((folder) => (
              <button
                key={folder.name}
                type="button"
                className="flex w-full items-center gap-2 px-2 py-1 text-left text-xs hover:bg-accent focus-visible:bg-accent focus-visible:outline-none pointer-coarse:min-h-11"
                onClick={() => void list(childPath(listing.path, folder.name))}
                data-testid="folder-row"
                data-repository={folder.repository || undefined}
              >
                {folder.repository ? <GitBranchIcon className="size-3.5 shrink-0" aria-label="Git repository" /> : <FolderIcon className="size-3.5 shrink-0" />}
                <span className="truncate">{folder.name}</span>
              </button>
            ))
          )}
          {listing?.truncated && <p className="p-2 text-xs text-muted-foreground">{TRUNCATED}</p>}
        </div>
        <DialogFooter>
          <Button type="button" variant="ghost" onClick={close}>
            {CANCEL}
          </Button>
          {extra?.(listing?.path ?? null)}
          <Button type="button" disabled={listing === null || picking} onClick={() => void choose()} data-testid="folder-pick">
            {listing === null ? action : `${action} ${baseName(edited ?? listing.path)}`}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}
