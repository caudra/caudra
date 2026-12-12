import { Fragment, type ReactNode } from "react"

import type { MemoryProjects } from "@/headless/use-memory-collection"
import type { MemoryCollection } from "@/memory/api"
import { EVERYWHERE, LOADING_PROJECT, NOWHERE, PROJECT_NAME_UNAVAILABLE, UNKNOWN_PROJECT } from "@/memory/text"

const SEPARATOR = " · "

/** `parts` on one line, the falsy ones left out, a dot between each two. */
export function Dotted({ parts }: { parts: ReactNode[] }) {
  return parts.filter(Boolean).map((part, index) => <Fragment key={index}>{index > 0 && SEPARATOR}{part}</Fragment>)
}

/** A project by name: a placeholder while the list loads, and muted when the list could not be read or lacks it. */
function ProjectName({ projects, id }: { projects: MemoryProjects; id: string }) {
  const name = projects.name(id)
  if (name !== null) return name
  if (projects.failed) return <span className="text-muted-foreground" data-testid="memory-project-unavailable">{PROJECT_NAME_UNAVAILABLE}</span>
  if (projects.projects === null) {
    return (
      <span data-testid="memory-project-loading">
        <span aria-hidden className="inline-block h-3 w-16 animate-pulse rounded bg-muted align-middle motion-reduce:animate-none" />
        <span className="sr-only">{LOADING_PROJECT}</span>
      </span>
    )
  }
  return <span className="text-muted-foreground" data-testid="memory-project-unknown">{UNKNOWN_PROJECT}</span>
}

/** Where a shared collection shows: every project, none, or each target's project by name and its folder. */
export function WhereShown({ collection, projects }: { collection: Pick<MemoryCollection, "everywhere" | "targets">; projects: MemoryProjects }) {
  if (collection.everywhere) return EVERYWHERE
  if (collection.targets.length === 0) return NOWHERE
  return collection.targets.map((target, index) => (
    <Fragment key={index}>
      {index > 0 && ", "}
      <ProjectName projects={projects} id={target.project} />
      {target.subpath && `${SEPARATOR}${target.subpath}`}
    </Fragment>
  ))
}
