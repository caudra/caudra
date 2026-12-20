import { cn } from "cn"
import { ChevronRightIcon, EyeOffIcon, FileIcon, FolderIcon, TriangleAlertIcon } from "lucide-react"

import { EXCLUDED, EXCLUDED_IMPORT, EXCLUDED_INITIAL, EXECUTABLE, FOLDER, foldersOf, HIDDEN, isHidden, nameOf, type HomeArea, type HomeEntry } from "@/computers/initial-home"
import { ServerText } from "#web/components/server-text"
import { StatusPill } from "#web/components/surfaces/status-pill"
import { Button } from "#web/components/ui/button"
import { formatBytes } from "#web/lib/bytes"

const ROOT = "~"

export function EntryIcon({ entry }: { entry: Pick<HomeEntry, "kind"> }) {
  const Icon = entry.kind === "directory" ? FolderIcon : entry.kind === "excluded" ? EyeOffIcon : FileIcon
  return <Icon aria-hidden className="size-4 shrink-0 text-muted-foreground" />
}

export function EntryText({ entry, area, whole = false }: { entry: HomeEntry; area: HomeArea; whole?: boolean }) {
  return (
    <span className="flex min-w-0 flex-1 flex-col gap-0.5">
      <span className="flex min-w-0 flex-wrap items-center gap-1.5">
        <span className={cn("min-w-0 font-mono text-sm break-all", isHidden(entry.path) && "text-muted-foreground")}>{whole ? entry.path : nameOf(entry.path)}</span>
        {isHidden(entry.path) && <span className="sr-only">{HIDDEN}</span>}
        {entry.kind === "excluded" && <StatusPill size="sm" tone="muted" label={EXCLUDED} />}
        {entry.executable && <StatusPill size="sm" tone="muted" label={EXECUTABLE} />}
        {entry.kind === "file" && <span className="text-xs text-muted-foreground tabular-nums">{formatBytes(entry.size)}</span>}
      </span>
      {entry.kind === "excluded" && <span className="text-xs text-muted-foreground">{area === "initial" ? EXCLUDED_INITIAL : EXCLUDED_IMPORT}</span>}
      {entry.warning && <Warning text={entry.warning} />}
    </span>
  )
}

export function Warning({ text }: { text: string }) {
  return (
    <span className="flex items-start gap-1 text-xs text-amber-700 dark:text-amber-400" data-testid="initial-home-warning">
      <TriangleAlertIcon aria-hidden className="mt-0.5 size-3 shrink-0" />
      <ServerText message={text} />
    </span>
  )
}

export function Breadcrumbs({ folder, go }: { folder: string; go: (folder: string) => void }) {
  return (
    <nav aria-label={FOLDER}>
      <ol className="flex flex-wrap items-center gap-0.5 text-sm" data-testid="initial-home-breadcrumbs">
        {[{ name: ROOT, path: "" }, ...foldersOf(folder)].map((part, index) => (
          <li key={part.path} className="flex items-center gap-0.5">
            {index > 0 && <ChevronRightIcon aria-hidden className="size-3.5 text-muted-foreground" />}
            <Button type="button" variant="ghost" size="xs" aria-current={part.path === folder ? "location" : undefined} className="font-mono pointer-coarse:min-h-11" onClick={() => go(part.path)}>
              {part.name}
            </Button>
          </li>
        ))}
      </ol>
    </nav>
  )
}
