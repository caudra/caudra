import { useId } from "react"

import { Notice } from "#web/components/surfaces/notice"
import { useReadItems } from "#web/spaces/page-scope"
import { ChoiceCards, LoadFailed } from "#web/spaces/parts"
import type { SpacesView, SpaceView } from "@/spaces/api"
import { byName, commandsIn, divided } from "@/spaces/model"
import {
  COMMANDS_CHANGE_ELSEWHERE,
  LIST_FAILED,
  noProjects,
  ONLY_IN_PROJECTS,
  onlyInProjectsDetail,
  partTitle,
  projectsOf,
  SERVERS_CHANGE_ELSEWHERE,
  WHAT_IS_A_PROJECT,
} from "@/spaces/text"
import { useApp } from "@/store"

export function FilesEditor({ view, space, limited, onChange, unset }: {
  view: SpacesView
  space: SpaceView
  limited: boolean
  onChange: (value: true | undefined) => void
  unset: { label: string; detail?: string }
}) {
  const id = useId()
  const several = divided(view)
  const name = several ? space.name : null
  // With several spaces the baseline applies to a different list of projects in each one.
  const all = several && space.parent === null
  const listProjects = limited && !all
  useReadItems()
  const items = useApp((state) => state.spaceItems?.items)
  const failed = useApp((state) => state.spaceItemsError !== null)
  const reread = useApp((state) => state.refreshSpaceItems)
  const projects = listProjects ? items?.filter(({ kind, home, shared }) =>
    kind === "project" && (!several || home === space.id || shared.some((share) => share.space === space.id && share.access === "use"))
  ) : undefined
  return (
    <div className="flex flex-col gap-3" data-testid="files-editor">
      <ChoiceCards
        label={partTitle("changes_only_in_projects")}
        value={limited ? "projects" : "anywhere"}
        choices={{
          anywhere: unset,
          projects: { label: ONLY_IN_PROJECTS, detail: onlyInProjectsDetail(view, space) },
        }}
        onChange={(chosen) => onChange(chosen === "projects" ? true : undefined)}
        testId="files"
      />
      <div role="status" className="-mt-3 flex flex-col gap-3 not-empty:mt-0">
        {projects?.length === 0 && !failed && <Notice tone="warning" data-testid="files-no-project">{noProjects(name)}</Notice>}
        {limited && (commandsIn(view, space.id) === "all"
          ? <Notice tone="warning" data-testid="files-warning">{COMMANDS_CHANGE_ELSEWHERE}</Notice>
          : <p className="text-xs text-muted-foreground" data-testid="files-servers">{SERVERS_CHANGE_ELSEWHERE}</p>)}
      </div>
      {listProjects && failed && <LoadFailed retry={() => void reread()} data-testid="files-projects-failed">{LIST_FAILED}</LoadFailed>}
      {projects && projects.length > 0 && (
        <section aria-labelledby={id} className="flex flex-col gap-1.5">
          <h3 id={id} className="text-sm font-medium wrap-anywhere">{projectsOf(name)}</h3>
          <ul className="flex max-h-52 flex-col divide-y overflow-y-auto rounded-lg border" data-testid="files-project-list">
            {byName(projects).map(({ item, name, detail }) => (
              <li key={item} className="flex min-w-0 flex-col px-2.5 py-1.5 wrap-anywhere">
                <span className="text-sm">{name}</span>
                {detail !== "" && <span className="text-xs text-muted-foreground">{detail}</span>}
              </li>
            ))}
          </ul>
          <p className="text-xs text-muted-foreground">{WHAT_IS_A_PROJECT}</p>
        </section>
      )}
    </div>
  )
}
