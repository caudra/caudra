import { useSyncExternalStore } from "react"
import { cn } from "cn"
import { FileIcon, FolderIcon, FolderOpenIcon } from "lucide-react"

type Icons = typeof import("#web/lib/file-icons")

const DEFAULT_SIZE = "size-4 shrink-0"

let icons: Icons | null = null
let loading: Promise<void> | null = null
const listeners = new Set<() => void>()

function subscribe(listener: () => void): () => void {
  listeners.add(listener)
  loading ??= import("#web/lib/file-icons").then(loaded => {
    icons = loaded
    for (const notify of listeners) notify()
  }, (error: unknown) => console.warn("File icons failed to load", error))
  return () => listeners.delete(listener)
}

/** The Material Icon Theme icon for a file or folder. Lucide's plain icons
 * stand in until the theme's lookup loads. */
export function FileTypeIcon({ path, folder = false, open = false, className = DEFAULT_SIZE }: { path: string; folder?: boolean; open?: boolean; className?: string }) {
  const loaded = useSyncExternalStore(subscribe, () => icons)
  if (!loaded) {
    const Fallback = !folder ? FileIcon : open ? FolderOpenIcon : FolderIcon
    return <Fallback aria-hidden className={cn(className, "text-muted-foreground")} />
  }
  const icon = folder ? loaded.folderIcon(path, open) : loaded.fileIcon(path)
  if (icon.light === icon.dark) return <img alt="" aria-hidden draggable={false} src={loaded.iconUrl(icon.dark)} className={className} />
  return <>
    <img alt="" aria-hidden draggable={false} src={loaded.iconUrl(icon.light)} className={cn(className, "dark:hidden")} />
    <img alt="" aria-hidden draggable={false} src={loaded.iconUrl(icon.dark)} className={cn(className, "hidden dark:block")} />
  </>
}
