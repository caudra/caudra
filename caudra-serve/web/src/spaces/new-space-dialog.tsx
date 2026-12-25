import { useEffect, useId, useState, type ReactNode } from "react"
import { PlusIcon } from "lucide-react"

import { Input } from "#web/components/ui/input"
import { Switch } from "#web/components/ui/switch"
import { Field } from "#web/env/env-sections"
import { BudgetFields } from "#web/spaces/budget-fields"
import { ItemChecks, LoadFailed, SpaceSelect } from "#web/spaces/parts"
import { problemAt, ReviewedDialog, useReviewedEdit } from "#web/spaces/reviewed-edit"
import { useSaidSaved } from "#web/spaces/saved"
import type { Go } from "#web/spaces/search"
import type { Limits, SpaceId, SpacesView } from "@/spaces/api"
import { byName, itemKey } from "@/spaces/model"
import type { Budget } from "@/spaces/refusal"
import {
  COMPUTERS_ONLY,
  COMPUTERS_ONLY_DETAIL,
  COMPUTERS_ONLY_FAILED,
  CREATE_SPACE,
  createdSpace,
  INSIDE,
  INSIDE_HINT,
  KIND_NAMES,
  LIST_FAILED,
  NAME,
  NEW_SPACE,
  partTitle,
  PREFERENCES,
  PREFERENCES_DETAIL,
  STARTS_IN_YOLO,
  THEIR_SESSIONS_COME,
} from "@/spaces/text"
import { useApp } from "@/store"

const FIELDS = ["name", "parent", "projects", "limits.budget"]

function Section({ title, hint, children }: { title: string; hint?: string; children: ReactNode }) {
  return (
    <fieldset className="flex min-w-0 flex-col gap-2">
      <legend className="mb-1 font-medium">{title}</legend>
      {hint && <p className="-mt-1 text-xs text-muted-foreground">{hint}</p>}
      {children}
    </fieldset>
  )
}

function Option({ label, detail, on, turn, testId }: { label: string; detail: string; on: boolean; turn: (on: boolean) => void; testId: string }) {
  const id = useId()
  return (
    <label className="flex min-h-11 cursor-pointer items-start gap-3">
      <Switch checked={on} onCheckedChange={turn} aria-labelledby={id} aria-describedby={`${id}-detail`} className="mt-0.5" data-testid={testId} />
      <span className="flex min-w-0 flex-col gap-0.5">
        <span id={id} className="font-medium">{label}</span>
        <span id={`${id}-detail`} className="text-xs text-muted-foreground">{detail}</span>
      </span>
    </label>
  )
}

/** Makes a space inside `parent`, which the user can change, and shows it. */
export function NewSpaceDialog({ view, parent, close, go }: { view: SpacesView; parent: SpaceId; close: () => void; go: Go }) {
  const id = useId()
  const said = useSaidSaved()
  const client = useApp((state) => state.spacesClient)
  const items = useApp((state) => state.spaceItems)
  const itemsFailed = useApp((state) => state.spaceItemsError !== null)
  const rereadItems = useApp((state) => state.refreshSpaceItems)
  const [inComputers, setInComputers] = useState<Limits | null>(null)
  const [choicesFailed, setChoicesFailed] = useState(false)
  const [draft, setDraft] = useState<{ name: string; parent: SpaceId; projects: string[]; budget: Budget | undefined | null; computersOnly: boolean; preferences: boolean }>({
    name: "", parent, projects: [], budget: undefined, computersOnly: false, preferences: true,
  })
  const readChoices = () => {
    client.choices().then(
      ({ computers_only }) => {
        setInComputers(computers_only)
        setChoicesFailed(false)
      },
      () => setChoicesFailed(true),
    )
  }
  useEffect(readChoices, [client])
  const change = (next: Partial<typeof draft>) => setDraft({ ...draft, ...next })
  const projects = byName(items?.items.filter(({ kind }) => kind === "project") ?? [])
  const name = draft.name.trim()
  const review = useReviewedEdit(
    name === "" || draft.budget === null ? null : {
      kind: "create",
      space: {
        name,
        parent: draft.parent,
        projects: projects.filter((project) => draft.projects.includes(itemKey(project))).map(({ item }) => item),
        limits: { ...(draft.computersOnly ? inComputers : null), budget: draft.budget },
        preferences: draft.preferences,
      },
    },
    () => said(createdSpace(name), null),
    ({ space }) => {
      close()
      go({ space: space ?? undefined, tab: undefined, edit: undefined })
    },
  )
  const nameProblem = problemAt(review, "name")
  const projectsProblem = problemAt(review, "projects")
  return (
    <ReviewedDialog title={NEW_SPACE} action={CREATE_SPACE} icon={PlusIcon} review={review} fields={FIELDS} fill close={close} testId="space-new">
      <Field id={id} label={NAME} problem={nameProblem}>
        <Input id={id} autoFocus autoComplete="off" value={draft.name} aria-invalid={nameProblem !== null} aria-describedby={nameProblem === null ? undefined : `${id}-hint`} onChange={(event) => change({ name: event.target.value })} className="pointer-coarse:min-h-11" data-testid="space-name" />
      </Field>
      <SpaceSelect label={INSIDE} hint={INSIDE_HINT} value={draft.parent} onChange={(chosen) => change({ parent: chosen })} spaces={view.spaces} problem={problemAt(review, "parent")} testId="space-inside" />
      {items === null && itemsFailed && (
        <Section title={KIND_NAMES.project}>
          <LoadFailed retry={() => void rereadItems()} data-testid="space-projects-failed">{LIST_FAILED}</LoadFailed>
        </Section>
      )}
      {projects.length > 0 && (
        <Section title={KIND_NAMES.project} hint={THEIR_SESSIONS_COME}>
          <div className="max-h-48 overflow-y-auto rounded-lg border px-2.5 py-1" data-testid="space-projects">
            <ItemChecks view={view} items={projects} checked={draft.projects} onChange={(checked) => change({ projects: checked })} />
          </div>
          {projectsProblem !== null && <p role="alert" className="text-xs text-destructive">{projectsProblem}</p>}
        </Section>
      )}
      <Section title={partTitle("budget")}>
        <BudgetFields value={undefined} onChange={(budget) => change({ budget })} problem={problemAt(review, "limits.budget")} />
      </Section>
      {choicesFailed && <LoadFailed retry={readChoices} data-testid="space-computers-only-failed">{COMPUTERS_ONLY_FAILED}</LoadFailed>}
      {inComputers !== null && <Option label={COMPUTERS_ONLY} detail={COMPUTERS_ONLY_DETAIL} on={draft.computersOnly} turn={(computersOnly) => change({ computersOnly })} testId="space-computers-only" />}
      <Option label={PREFERENCES} detail={PREFERENCES_DETAIL} on={draft.preferences} turn={(preferences) => change({ preferences })} testId="space-preferences" />
      <p className="text-xs text-muted-foreground">{STARTS_IN_YOLO}</p>
    </ReviewedDialog>
  )
}
