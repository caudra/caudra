import { ProjectTree } from "#web/projects/project-tree"

/** Every machine's projects and worktrees, where the page has no worktree to show. */
export function WorktreeChoice() {
  return (
    <div className="min-h-0 flex-1 overflow-y-auto rounded-md bg-sidebar text-sidebar-foreground" data-testid="worktree-choice">
      <ProjectTree all={false} />
    </div>
  )
}
