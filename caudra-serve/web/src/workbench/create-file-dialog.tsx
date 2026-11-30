import { saveWorkbook } from "@/media/sheet"
import { useApp } from "@/store"
import type { CreatingFile } from "@/store/center"
import { EMPTY_DRAWING, NEW_FILE_TYPES, newFileName, type NewFileKind } from "@/workbench/new-file"
import { SaveToDialog, type SaveClient } from "./save-as-dialog"
import { worktreeRefOf } from "./use-worktree"

export const CREATE = "Create"
const DESCRIPTION = "Pick where the file goes. Caudra makes any missing folders."

/** Makes an empty file of `kind` at `path`, refused with 409 when something is there. */
export async function writeNewFile(kind: NewFileKind, client: SaveClient, path: string): Promise<unknown> {
  if (kind === "markdown") return client.createFile(path, "")
  if (kind === "drawing") return client.createFile(path, EMPTY_DRAWING)
  const { blankWorkbook } = await import("#web/media/sheet-instance")
  const file = { type: "file" as const, path, worktreeId: client.worktreeId, node: client.node, instance: client.instance }
  return saveWorkbook(file, { tree: null }, await blankWorkbook(path.split("/").at(-1)!), null, client.send)
}

/** Asks where a new empty file of `creating.kind` goes, makes it there, and opens it in its pane. */
export default function CreateFileDialog({ creating: { kind, group, worktree } }: { creating: CreatingFile }) {
  const setCreatingFile = useApp(state => state.setCreatingFile)
  const openTab = useApp(state => state.openCenterTab)
  return <SaveToDialog
    title={NEW_FILE_TYPES[kind].title}
    description={DESCRIPTION}
    suggested={newFileName(kind)}
    submitLabel={CREATE}
    replaces={false}
    {...(worktree === undefined ? {} : { initial: worktree })}
    write={(client, path) => writeNewFile(kind, client, path)}
    saved={(target, path) => {
      setCreatingFile(null)
      openTab({ kind: "file", ...worktreeRefOf(target), path }, { group, focus: true })
    }}
    close={() => setCreatingFile(null)}
  />
}
