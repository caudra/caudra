import { useState } from "react"
import { GitPullRequestCreateIcon } from "lucide-react"

import { Button } from "#web/components/ui/button"
import { CreateRequestForm } from "#web/integrations/change-requests/create"
import { requestNames } from "#web/integrations/change-requests/naming"
import { useIntegrations } from "#web/integrations/use-integrations"
import { descriptorForHost } from "@/integrations/connection"
import type { Worktree } from "@/projects/api"
import type { GitRefs, ResolvedSide } from "@/workbench/schema"
import type { HostedWorkbench } from "../../editors"
import { splitRemoteBranch } from "../graph/format"
import type { GitRunner } from "../use-git"
import { checkedOut } from "./merge"

const NOOP = () => undefined

type Repository = { host: string; path: string }

/** The branch a change request from the compare merges into on `repository`:
 * the base branch, or the branch a remote base tracks where its remote is
 * `repository`, as the worktree's `remotes` name them. Null for any other base. */
export function requestBase(base: ResolvedSide, remoteNames: readonly string[], remotes: Worktree["remotes"], repository: Repository): string | null {
  if (base.kind === "branch") return base.name
  const split = base.kind === "remote" ? splitRemoteBranch(base.name, remoteNames) : null
  if (!split) return null
  const remote = remotes?.find(remote => remote.name === split[0])
  return remote?.host === repository.host && remote.path === repository.path ? split[1] : null
}

type CreateRequestActionProps = { hosted: HostedWorkbench; git: GitRunner; refs: GitRefs; base: ResolvedSide; head: ResolvedSide }

/** Opens the form that proposes the checked-out head for review into the
 * base branch, where the remote's connected service creates change requests. */
export function CreateRequestAction({ hosted, git, refs, base, head }: CreateRequestActionProps) {
  const { data } = useIntegrations()
  const [open, setOpen] = useState(false)
  const remote = hosted.workbench.status?.remote
  const capabilities = remote ? descriptorForHost(data, remote.host)?.capabilities : undefined
  const branch = checkedOut(head, refs.current)
  const into = remote ? requestBase(base, refs.remote_names, hosted.worktree.remotes, remote) : null
  if (!remote || !capabilities?.create_change_requests || branch === null || into === null || into === branch) return null
  const { noun } = requestNames(capabilities)
  return <>
    <Button variant="outline" size="xs" className="rounded-sm pointer-coarse:min-h-11" disabled={!!git.running} onClick={() => setOpen(true)}><GitPullRequestCreateIcon />Create {noun}</Button>
    {open && <CreateRequestForm host={remote.host} repo={remote.path} branch={branch} context={{ client: hosted.client, refs, git, worktree: hosted.worktree }}
      defaultBranch={into} close={() => setOpen(false)} refresh={NOOP} capabilities={capabilities} />}
  </>
}
