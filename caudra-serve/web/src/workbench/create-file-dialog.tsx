import { useEffect, useId, useState } from "react"

import { tabId, type CenterTab } from "@/center/model"
import { errorMessage } from "@/lib/error-message"
import { saveWorkbook } from "@/media/sheet"
import { useApp } from "@/store"
import type { CreatingFile } from "@/store/center"
import { EMPTY_DRAWING, NEW_FILE_TYPES, newFileName, type NewFileKind } from "@/workbench/new-file"
import type { TypstTemplate } from "@/workbench/typst"
import { SaveToDialog, type SaveClient } from "./save-as-dialog"
import { worktreeRefOf } from "./use-worktree"

export const CREATE = "Create"
export const PICK_TEMPLATE = "Pick a template first."
export const TEMPLATE = "Template"
const DESCRIPTION = "Pick where the file goes. Caudra makes any missing folders."
const DOCUMENT_DESCRIPTION = "Pick a template and where the document goes. Caudra makes any missing folders. The values to change sit at the top of the new file."
const LOADING_TEMPLATES = "Loading templates…"
const TYPST_EXTENSION = "typ"

/** Makes a new file of `kind` at `path`, refused with 409 when something is there: an empty one,
 * or a Typst document started from `template`. */
export async function writeNewFile(kind: NewFileKind, client: SaveClient, path: string, template?: string): Promise<unknown> {
  if (kind === "markdown") return client.createFile(path, "")
  if (kind === "drawing") return client.createFile(path, EMPTY_DRAWING)
  if (kind === "document") {
    if (template === undefined) throw new Error(PICK_TEMPLATE)
    return client.typstNew(path, template)
  }
  const { blankWorkbook } = await import("#web/media/sheet-instance")
  const file = { type: "file" as const, path, worktreeId: client.worktreeId, node: client.node, instance: client.instance }
  return saveWorkbook(file, { tree: null }, await blankWorkbook(path.split("/").at(-1)!), null, client.send)
}

/** Asks where a new file of `creating.kind` goes, and for a Typst document which template it
 * starts from, makes it there, and opens it in its pane, a Markdown file in its editor rather
 * than its preview. */
export default function CreateFileDialog({ creating: { kind, group, worktree } }: { creating: CreatingFile }) {
  const setCreatingFile = useApp(state => state.setCreatingFile)
  const openTab = useApp(state => state.openCenterTab)
  const setSourceOpen = useApp(state => state.setSourceOpen)
  const [template, setTemplate] = useState<string | null>(null)
  const startsFromTemplate = kind === "document"
  return <SaveToDialog
    title={NEW_FILE_TYPES[kind].title}
    description={startsFromTemplate ? DOCUMENT_DESCRIPTION : DESCRIPTION}
    suggested={startsFromTemplate && template !== null ? `${template}.${TYPST_EXTENSION}` : newFileName(kind)}
    submitLabel={CREATE}
    replaces={false}
    {...(worktree === undefined ? {} : { initial: worktree })}
    {...(startsFromTemplate ? { extra: (client: SaveClient) => <TemplatePicker client={client} chosen={template} choose={setTemplate} />, ready: template !== null } : {})}
    write={(client, path) => writeNewFile(kind, client, path, template ?? undefined)}
    saved={(target, path) => {
      setCreatingFile(null)
      const tab: CenterTab = { kind: "file", ...worktreeRefOf(target), path }
      if (kind === "markdown") setSourceOpen(tabId(tab), true)
      openTab(tab, { group, focus: true })
    }}
    close={() => setCreatingFile(null)}
  />
}

/** The Typst templates the worktree `client` writes to offers, each with what it makes. */
function TemplatePicker({ client, chosen, choose }: { client: SaveClient; chosen: string | null; choose: (name: string) => void }) {
  const [listed, setListed] = useState<{ templates: TypstTemplate[] } | { error: string } | null>(null)
  const id = useId()
  useEffect(() => {
    let current = true
    setListed(null)
    client.typstTemplates().then(
      templates => { if (current) setListed({ templates }) },
      (failure: unknown) => { if (current) setListed({ error: errorMessage(failure) }) },
    )
    return () => { current = false }
  }, [client])
  if (listed === null) return <p className="text-sm text-muted-foreground">{LOADING_TEMPLATES}</p>
  if ("error" in listed) return <p role="alert" className="whitespace-pre-wrap break-words text-sm text-destructive">{listed.error}</p>
  return <fieldset className="grid min-w-0 gap-1.5 text-sm" data-testid="typst-templates">
    <legend className="mb-1.5">{TEMPLATE}</legend>
    <div className="max-h-64 space-y-1 overflow-y-auto rounded-md border p-1">
      {listed.templates.map(({ name, description }) => <label key={name} className="flex min-h-11 cursor-pointer items-start gap-2 rounded px-2 py-1.5 hover:bg-accent has-[:checked]:bg-accent">
        <input type="radio" name={id} value={name} aria-label={name} aria-describedby={`${id}-${name}`} checked={chosen === name} onChange={() => choose(name)} className="mt-1" />
        <span className="grid min-w-0">
          <span className="font-medium">{name}</span>
          <span id={`${id}-${name}`} className="text-muted-foreground">{description}</span>
        </span>
      </label>)}
    </div>
  </fieldset>
}
