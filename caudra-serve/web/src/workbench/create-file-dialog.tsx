import { useEffect, useId, useState } from "react"

import { tabId, type CenterTab } from "@/center/model"
import { errorMessage } from "@/lib/error-message"
import { fileMedia, type PreviewKind } from "@/media/model"
import { saveWorkbook } from "@/media/sheet"
import { useApp } from "@/store"
import { useSmallScreen } from "#web/hooks/use-mobile"
import type { CreatingFile } from "@/store/center"
import { EMPTY_DRAWING, NEW_FILE_TYPES, newFileName, type NewFileKind } from "@/workbench/new-file"
import { WorkbenchError } from "@/workbench/client"
import { PLAN_CHANGED_REASON, type TypstPlan, type TypstSource, type TypstTemplate } from "@/workbench/typst"
import { SaveToDialog, type SaveClient } from "./save-as-dialog"
import { worktreeRefOf } from "./use-worktree"

export const CREATE = "Create"
export const PICK_TEMPLATE = "Pick a template first."
export const TEMPLATE = "Template"
const DESCRIPTION = "Pick where the file goes. Caudra makes any missing folders."
const DOCUMENT_DESCRIPTION = "Pick a template and where the document goes. Caudra makes any missing folders. The values to change sit at the top of the new file."
const LOADING_TEMPLATES = "Loading templates…"
const WRITES = "Create writes these files:"
export const SOURCE_LABELS: Record<TypstSource, string> = { builtin: "Built in", user: "Your template", project: "This project's template" }
const TYPST_EXTENSION = "typ"
/** The formats whose new files open with the editor beside the preview, or in the editor alone
 * on a small screen, which offers no Split. */
const OPENS_SPLIT: ReadonlySet<string> = new Set<PreviewKind>(["markdown", "html"])

/** A Typst document to start: its template, and the plan of it the person saw. */
export type TypstStart = { template: string; plan: TypstPlan }
/** The plan, or why there is none, of starting `path` from `template`. */
type Planned = { template: string; path: string } & ({ plan: TypstPlan } | { error: string })

/** Makes a new file of `kind` at `path`, refused with 409 when something is there: an empty one,
 * or a Typst document as `start` says, refused when its template no longer plans what was seen. */
export async function writeNewFile(kind: NewFileKind, client: SaveClient, path: string, start?: TypstStart): Promise<unknown> {
  if (kind === "markdown") return client.createFile(path, "")
  if (kind === "drawing") return client.createFile(path, EMPTY_DRAWING)
  if (kind === "document") {
    if (start === undefined) throw new Error(PICK_TEMPLATE)
    return client.typstNew(path, start.template, start.plan)
  }
  const { blankWorkbook } = await import("#web/media/sheet-instance")
  const file = { type: "file" as const, path, worktreeId: client.worktreeId, node: client.node }
  return saveWorkbook(file, { tree: null }, await blankWorkbook(path.split("/").at(-1)!), null, client.send)
}

/** Asks where a new file of `creating.kind` goes, and for a Typst document which template it
 * starts from, makes it there, and opens it in its pane, a Markdown or HTML file in its editor.
 * A Typst document starts only once its plan is shown, and only as shown. */
export default function CreateFileDialog({ creating: { kind, group, worktree } }: { creating: CreatingFile }) {
  const setCreatingFile = useApp(state => state.setCreatingFile)
  const openTab = useApp(state => state.openCenterTab)
  const setTextView = useApp(state => state.setTextView)
  const small = useSmallScreen()
  const [template, setTemplate] = useState<string | null>(null)
  const [planned, setPlanned] = useState<Planned | null>(null)
  /** Counts each time the plan must be asked for again, as when it changed before Create. */
  const [asked, setAsked] = useState(0)
  const startsFromTemplate = kind === "document"
  const start = (path: string): TypstStart | undefined =>
    template !== null && planned?.template === template && planned.path === path && "plan" in planned ? { template, plan: planned.plan } : undefined
  return <SaveToDialog
    title={NEW_FILE_TYPES[kind].title}
    description={startsFromTemplate ? DOCUMENT_DESCRIPTION : DESCRIPTION}
    suggested={startsFromTemplate && template !== null ? `${template}.${TYPST_EXTENSION}` : newFileName(kind)}
    submitLabel={CREATE}
    replaces={false}
    {...(worktree === undefined ? {} : { initial: worktree })}
    {...(startsFromTemplate ? {
      extra: (client: SaveClient, path: string) => <TemplatePicker client={client} path={path} chosen={template} choose={setTemplate} planned={planned} plan={setPlanned} asked={asked} />,
      ready: (path: string) => start(path) !== undefined,
    } : {})}
    write={(client, path) => writeNewFile(kind, client, path, start(path)).catch((failure: unknown) => {
      if (failure instanceof WorkbenchError && failure.reason === PLAN_CHANGED_REASON) setAsked(count => count + 1)
      throw failure
    })}
    saved={(target, path) => {
      setCreatingFile(null)
      const tab: CenterTab = { kind: "file", ...worktreeRefOf(target), path }
      if (OPENS_SPLIT.has(fileMedia(path)?.kind ?? "")) setTextView(tabId(tab), small ? "source" : "split")
      openTab(tab, { group, focus: true })
    }}
    close={() => setCreatingFile(null)}
  />
}

/** The Typst templates the worktree `client` writes to offers, each with what it makes and where
 * it comes from, and the plan of starting `path` from the one `chosen`, which `plan` hears. A
 * template other than a builtin one lists every file it writes. */
function TemplatePicker({ client, path, chosen, choose, planned, plan, asked }: {
  client: SaveClient
  path: string
  chosen: string | null
  choose: (name: string) => void
  planned: Planned | null
  plan: (planned: Planned) => void
  asked: number
}) {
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
  useEffect(() => {
    if (chosen === null || path === "") return
    let current = true
    client.typstPlan(path, chosen).then(
      shown => { if (current) plan({ template: chosen, path, plan: shown }) },
      (failure: unknown) => { if (current) plan({ template: chosen, path, error: errorMessage(failure) }) },
    )
    return () => { current = false }
  }, [client, chosen, path, asked])
  const shown = planned?.template === chosen && planned.path === path ? planned : null
  if (listed === null) return <p className="text-sm text-muted-foreground">{LOADING_TEMPLATES}</p>
  if ("error" in listed) return <p role="alert" className="whitespace-pre-wrap break-words text-sm text-destructive">{listed.error}</p>
  return <fieldset className="grid min-w-0 gap-1.5 text-sm" data-testid="typst-templates">
    <legend className="mb-1.5">{TEMPLATE}</legend>
    <div className="max-h-64 space-y-1 overflow-y-auto rounded-md border p-1">
      {listed.templates.map(({ name, description, source }) => <label key={name} className="flex min-h-11 cursor-pointer items-start gap-2 rounded px-2 py-1.5 hover:bg-accent has-[:checked]:bg-accent">
        <input type="radio" name={id} value={name} aria-label={name} aria-describedby={`${id}-${name}`} checked={chosen === name} onChange={() => choose(name)} className="mt-1" />
        <span className="grid min-w-0">
          <span className="flex flex-wrap items-baseline gap-x-2">
            <span className="font-medium">{name}</span>
            <span className="text-xs text-muted-foreground" data-testid="typst-template-source">{SOURCE_LABELS[source]}</span>
          </span>
          <span id={`${id}-${name}`} className="text-muted-foreground">{description}</span>
        </span>
      </label>)}
    </div>
    {shown !== null && ("error" in shown
      ? <p role="alert" className="mt-1.5 whitespace-pre-wrap break-words text-destructive">{shown.error}</p>
      : shown.plan.source !== "builtin" && <div className="mt-1.5" data-testid="typst-plan">
        <p>{WRITES}</p>
        <ul className="list-disc break-all pl-5 text-muted-foreground">{shown.plan.files.map(file => <li key={file}>{file}</li>)}</ul>
      </div>)}
  </fieldset>
}
