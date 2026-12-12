import type { StateCreator } from "zustand/vanilla"

import { hubProjectsClient, REVISION_CONFLICT_KIND, type FolderAddress, type HubProject, type HubProjectsReply, type HubProjectsReview, type ProjectChange } from "@/hub-projects/api"
import { STALE_PROJECT } from "@/hub-projects/text"
import { Refused } from "@/lib/api"
import type { AppState } from "@/store"
import { failureText, type Fetch, type TokenStorage } from "@/store/shell"

/** What became of a change: done, or refused with what to show. */
export type HubProjectsOutcome = { done: true } | { done: false; message: string }

export interface HubProjectsState {
  /** The hub's projects and the folders kept apart from every one, once listed. */
  hubProjects: HubProjectsReply | null
  /** The folders and merges waiting for a decision, once listed. */
  hubProjectsReview: HubProjectsReview | null
  hubProjectsError: string | null
  refreshHubProjects: () => Promise<void>
  /** Renames or describes `project` at the revision the page read. */
  changeHubProject: (project: HubProject, change: ProjectChange) => Promise<HubProjectsOutcome>
  deleteHubProject: (project: HubProject) => Promise<HubProjectsOutcome>
  mergeHubProjects: (from: string, into: string) => Promise<HubProjectsOutcome>
  bindHubFolder: (folder: FolderAddress, project: string) => Promise<HubProjectsOutcome>
  unbindHubFolder: (folder: FolderAddress) => Promise<HubProjectsOutcome>
  splitHubFolder: (folder: FolderAddress) => Promise<HubProjectsOutcome>
}

const refusedStale = (error: unknown) =>
  error instanceof Refused && (error.details as { kind?: unknown } | undefined)?.kind === REVISION_CONFLICT_KIND

export function createHubProjectsSlice(fetch: Fetch, storage: TokenStorage): StateCreator<AppState, [], [], HubProjectsState> {
  return (set, get) => {
    const api = hubProjectsClient(fetch, storage)
    let listing = 0

    async function refreshHubProjects() {
      const attempt = ++listing
      try {
        const [hubProjects, hubProjectsReview] = await Promise.all([api.list(), api.review()])
        if (attempt === listing) set({ hubProjects, hubProjectsReview, hubProjectsError: null })
      } catch (error) {
        if (attempt === listing) set({ hubProjectsError: failureText(error, get().refresh) })
      }
    }

    /** Runs one change and lists everything again, whatever it answered, as a refusal may mean the page is behind. */
    async function run(change: () => Promise<unknown>): Promise<HubProjectsOutcome> {
      try {
        await change()
        return { done: true }
      } catch (error) {
        return { done: false, message: refusedStale(error) ? STALE_PROJECT : (failureText(error, get().refresh) ?? "") }
      } finally {
        await refreshHubProjects()
      }
    }

    return {
      hubProjects: null,
      hubProjectsReview: null,
      hubProjectsError: null,
      refreshHubProjects,
      changeHubProject: (project, change) => run(() => api.change(project.id, project.revision, change)),
      deleteHubProject: (project) => run(() => api.remove(project.id, project.revision)),
      mergeHubProjects: (from, into) => run(() => api.merge(from, into)),
      bindHubFolder: (folder, project) => run(() => api.bind(folder, project)),
      unbindHubFolder: (folder) => run(() => api.unbind(folder)),
      splitHubFolder: (folder) => run(() => api.split(folder)),
    }
  }
}
