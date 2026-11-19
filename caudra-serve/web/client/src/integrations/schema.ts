import { z } from "zod"

const natural = z.number().int().nonnegative()
const time = z.iso.datetime({ offset: true })
export const sourceSchema = z.enum(["token", "cli"])
export const mergeMethodSchema = z.enum(["merge", "squash", "rebase"])
export const updateMethodSchema = z.enum(["merge", "rebase"])
export const verdictSchema = z.enum(["approve", "request_changes", "comment"])
export const referenceKindSchema = z.enum(["issue", "change_request", "commit", "user", "team"])
export const personSchema = z.object({ login: z.string(), name: z.string().nullable(), url: z.string().nullable() })
export const referenceSigilSchema = z.object({ sigil: z.string(), kinds: z.array(referenceKindSchema) })
export const autolinkSchema = z.object({
  form: z.enum(["number", "repo_number", "commit", "user", "team"]), sigil: z.string().nullable(), kinds: z.array(referenceKindSchema), url: z.string(),
})
export const templateLocationsSchema = z.object({ files: z.array(z.string()), directories: z.array(z.string()), preferred: z.string().nullable() })
export const capabilitiesSchema = z.object({
  change_requests: z.boolean(), create_change_requests: z.boolean(), review: z.boolean(), issues: z.boolean(), issues_need_repository: z.boolean(),
  merge_methods: z.array(mergeMethodSchema), resolve_threads: z.boolean(), comment_ranges: z.boolean().default(true), drafts: z.boolean(),
  change_request_noun: z.string().nullable(), change_request_short_noun: z.string().nullable(), change_request_sigil: z.string().nullable(),
  reactions: z.boolean(), edit_comments: z.boolean(), delete_comments: z.boolean(), edit_change_requests: z.boolean(), reviewers: z.boolean(), labels: z.boolean(),
  viewed_files: z.enum(["none", "host", "server"]), update_methods: z.array(updateMethodSchema), auto_merge: z.boolean(), delete_branch: z.boolean(),
  revert: z.boolean(), approve_workflows: z.boolean(), mentions: z.boolean(), media: z.boolean(),
  reference_sigils: z.array(referenceSigilSchema), autolinks: z.array(autolinkSchema), repositories: z.boolean(), change_request_templates: templateLocationsSchema,
})
export const credentialFieldSchema = z.object({ id: z.string(), label: z.string(), secret: z.boolean(), placeholder: z.string() })
export const descriptorSchema = z.object({
  id: z.string(), name: z.string(), default_host: z.string().nullable(), fixed_host: z.string().nullable().default(null), host_label: z.string(), host_placeholder: z.string(),
  sources: z.array(sourceSchema), fields: z.array(credentialFieldSchema), token_url: z.string().nullable(), cli_name: z.string().nullable().default(null), capabilities: capabilitiesSchema,
})
export const connectionSchema = z.object({
  id: z.string(), integration: z.string(), host: z.string(), source: sourceSchema, account: personSchema.nullable(),
  status: z.enum(["connected", "unauthorized", "unreachable", "unchecked"]), detail: z.string().nullable(),
})
export const integrationsSchema = z.object({ integrations: z.array(descriptorSchema), connections: z.array(connectionSchema), tailnet: z.boolean().optional() })
export const connectSchema = z.object({ integration: z.string(), host: z.string(), source: sourceSchema, fields: z.record(z.string(), z.string()) })
export const reasonSchema = z.enum(["not_connected", "unauthorized", "forbidden", "not_found", "rate_limited", "unreachable", "unsupported", "invalid", "conflict", "failed"])
export const errorSchema = z.object({ error: z.string(), reason: reasonSchema, retry_at: time.nullable() })
export class IntegrationError extends Error {
  readonly reason: z.infer<typeof errorSchema>["reason"]
  readonly retry_at: string | null
  constructor(error: z.infer<typeof errorSchema>) {
    super(error.error)
    this.reason = error.reason
    this.retry_at = error.retry_at
  }
}

export const reactionSchema = z.enum(["thumbs_up", "thumbs_down", "laugh", "hooray", "confused", "heart", "rocket", "eyes"])
export const reactionGroupSchema = z.object({ reaction: reactionSchema, count: natural, viewer_reacted: z.boolean(), users: z.array(z.string()) })
export const labelSchema = z.object({ name: z.string(), color: z.string().nullable(), description: z.string().nullable() })
export const participantSchema = z.object({ login: z.string(), name: z.string().nullable(), team: z.boolean() })
export const reviewerSchema = participantSchema.extend({ outcome: z.enum(["requested", "approved", "changes_requested", "commented", "dismissed"]) })
const NO_VIEWER = { can_update: false, can_merge: false, can_triage: false, can_update_branch: false, can_delete_branch: false, can_approve_workflows: false, is_author: false }
export const viewerSchema = z.object({
  can_update: z.boolean(), can_merge: z.boolean(), can_triage: z.boolean(), can_update_branch: z.boolean(),
  can_delete_branch: z.boolean(), can_approve_workflows: z.boolean(), is_author: z.boolean(),
})
export const autoMergeSchema = z.object({ method: mergeMethodSchema, enabled_by: personSchema.nullable() })
export const changeRequestSchema = z.object({
  number: natural, title: z.string(), url: z.string(), state: z.enum(["open", "closed", "merged"]), draft: z.boolean(),
  author: personSchema.nullable(), head_ref: z.string(), head_sha: z.string(), base_ref: z.string(), created_at: time, updated_at: time,
  comments: natural, checks: z.enum(["pending", "success", "failure", "neutral"]).nullable(),
  review_decision: z.enum(["approved", "changes_requested", "review_required"]).nullable(),
  additions: natural.nullable(), deletions: natural.nullable(), changed_files: natural.nullable(), labels: z.array(labelSchema).default([]),
})
export const commentSchema = z.object({
  id: z.string(), author: personSchema.nullable(), body: z.string(), created_at: time, updated_at: time, url: z.string().nullable(),
  can_edit: z.boolean().default(false), reactions: z.array(reactionGroupSchema).default([]),
})
export const reviewSchema = z.object({
  id: z.string(), author: personSchema.nullable(), state: z.enum(["approved", "changes_requested", "commented", "dismissed", "pending"]), body: z.string(), submitted_at: time.nullable(),
  reactions: z.array(reactionGroupSchema).default([]),
})
export const permissionsSchema = z.object({ comment: z.boolean(), review: z.boolean(), merge: z.boolean(), resolve: z.boolean(), close: z.boolean() })
export const mergeableSchema = z.enum(["clean", "blocked", "conflicted", "behind", "unknown"])
export const detailSchema = changeRequestSchema.extend({
  body: z.string(), mergeable: mergeableSchema, permissions: permissionsSchema,
  viewer: viewerSchema.default(NO_VIEWER), reactions: z.array(reactionGroupSchema).default([]), reviewers: z.array(reviewerSchema).default([]),
  auto_merge: autoMergeSchema.nullable().default(null), auto_merge_allowed: z.boolean().default(false), merge_queue: z.boolean().default(false),
  behind_by: natural.nullable().default(null), merge_methods: z.array(mergeMethodSchema).nullable().default(null), verdicts: z.array(verdictSchema).nullable().default(null),
  comments_list: z.array(commentSchema), reviews: z.array(reviewSchema),
})
export const checkSchema = z.object({
  name: z.string(), status: z.enum(["queued", "in_progress", "completed"]),
  conclusion: z.enum(["success", "failure", "neutral", "cancelled", "skipped", "timed_out", "action_required"]).nullable(),
  url: z.string().nullable(), started_at: time.nullable(), completed_at: time.nullable(), summary: z.string().nullable(),
})
export const changedFileSchema = z.object({
  path: z.string(), previous_path: z.string().nullable(), status: z.enum(["added", "modified", "removed", "renamed", "copied"]),
  additions: natural, deletions: natural, binary: z.boolean(), revision: z.string().nullable().default(null),
})
export const fileRevisionsSchema = z.object({ path: z.string(), old: z.string().nullable(), new: z.string().nullable(), old_size: natural.nullable().default(null), new_size: natural.nullable().default(null), binary: z.boolean(), too_large: z.boolean() })
export const threadSchema = z.object({
  id: z.string(), path: z.string(), line: natural.nullable(), start_line: natural.nullable(), side: z.enum(["old", "new"]),
  resolved: z.boolean(), outdated: z.boolean(), can_resolve: z.boolean(), can_reply: z.boolean(), comments: z.array(commentSchema),
})
export const issueSchema = z.object({ key: z.string(), title: z.string(), state: z.string(), done: z.boolean(), kind: z.string().nullable(), url: z.string(), assignee: personSchema.nullable(), updated_at: time, labels: z.array(z.string()) })
export const issueDetailSchema = issueSchema.extend({ body: z.string(), reporter: personSchema.nullable(), created_at: time, comments_list: z.array(commentSchema) })
export const issuesSchema = z.object({ items: z.array(issueSchema), next_cursor: z.string().nullable() })
export const changeRequestsSchema = z.object({ items: z.array(changeRequestSchema), next_cursor: z.string().nullable() })
export const checksSchema = z.object({ items: z.array(checkSchema), tested_sha: z.string().optional() })
export const filesSchema = z.object({ items: z.array(changedFileSchema), truncated: z.boolean() })
export const threadsSchema = z.object({ items: z.array(threadSchema) })
export const commentInputSchema = z.object({ body: z.string() })
export const resolvedInputSchema = z.object({ resolved: z.boolean() })
export const reviewInputSchema = z.object({
  verdict: verdictSchema, body: z.string(),
  comments: z.array(z.object({ path: z.string(), line: natural, side: z.enum(["old", "new"]), start_line: natural.nullable(), body: z.string() })),
})
export const mergeInputSchema = z.object({ method: mergeMethodSchema, title: z.string().nullable(), message: z.string().nullable(), expected_head_sha: z.string() })
export const stateInputSchema = z.object({ state: z.enum(["open", "closed", "ready", "draft"]) })
export const cloneUrlsSchema = z.object({ https: z.string(), ssh: z.string().nullable() })
export const repositorySchema = z.object({ default_branch: z.string(), can_create: z.boolean(), clone_urls: cloneUrlsSchema.nullable().default(null) })
export const createChangeRequestSchema = z.object({ head: z.string().trim().min(1), base: z.string().trim().min(1), title: z.string().trim().min(1), body: z.string(), draft: z.boolean() })

export const editInputSchema = z.object({ title: z.string().trim().min(1).nullable(), body: z.string().nullable() })
export const reactionInputSchema = z.object({ subject: z.string().nullable(), reaction: reactionSchema, on: z.boolean() })
export const participantsSchema = z.object({ items: z.array(participantSchema), truncated: z.boolean() })
export const reviewerTargetSchema = z.object({ login: z.string(), team: z.boolean() })
export const reviewersInputSchema = z.object({ add: z.array(reviewerTargetSchema), remove: z.array(reviewerTargetSchema) })
export const labelsSchema = z.object({ items: z.array(labelSchema), truncated: z.boolean() })
export const labelsInputSchema = z.object({ add: z.array(z.string()), remove: z.array(z.string()) })
export const branchUpdateInputSchema = z.object({ method: updateMethodSchema, expected_head_sha: z.string().min(1) })
export const autoMergeInputSchema = z.object({ method: mergeMethodSchema.nullable(), expected_head_sha: z.string().min(1) })
export const viewedStateSchema = z.enum(["viewed", "unviewed", "dismissed"])
export const viewedFileSchema = z.object({ path: z.string(), state: viewedStateSchema })
export const viewedSchema = z.object({ items: z.array(viewedFileSchema) })
export const viewedInputSchema = z.object({ paths: z.array(z.string()).min(1).max(1000), viewed: z.boolean() })
export const checkoutSourceSchema = z.object({ fetch_ref: z.string(), head_ref: z.string(), head_sha: z.string(), same_repository: z.boolean() })
export const referenceSchema = z.object({
  kind: referenceKindSchema, number: natural, title: z.string(), state: z.enum(["open", "closed", "merged"]), draft: z.boolean(), url: z.string(),
})
export const referencesSchema = z.object({ items: z.array(referenceSchema) })
export const mentionsSchema = z.object({ items: z.array(participantSchema) })
export const repositorySummarySchema = z.object({
  path: z.string(), description: z.string().nullable(), private: z.boolean(), url: z.string(), clone_urls: cloneUrlsSchema,
  default_branch: z.string().nullable(), updated_at: time.nullable(),
})
export const repositoriesSchema = z.object({ items: z.array(repositorySummarySchema), next_cursor: z.string().nullable() })
export const ownerSchema = z.object({ id: z.string(), login: z.string(), name: z.string().nullable(), kind: z.enum(["user", "group"]) })
export const ownersSchema = z.object({ items: z.array(ownerSchema) })
export const newRepositorySchema = z.object({ owner: z.string().min(1), name: z.string().trim().min(1), private: z.boolean(), description: z.string().nullable() })
export const searchQuerySchema = z.object({
  repos: z.array(z.string()).min(1).max(100), text: z.string().max(200), state: z.enum(["open", "closed", "merged", "all"]),
  involvement: z.enum(["all", "reviewing", "authored"]), labels: z.array(z.string().max(200)), exclude_labels: z.array(z.string().max(200)),
  author: z.string().max(200).nullable(), draft: z.boolean().nullable(),
  review: z.enum(["none", "required", "approved", "changes_requested"]).nullable(), checks: z.enum(["pending", "success", "failure"]).nullable(),
  cursor: z.string().nullable(), limit: z.number().int().min(1).max(100),
})
export const searchEntrySchema = changeRequestSchema.extend({ repo: z.string(), review_requested: z.boolean(), mergeable: mergeableSchema.nullable().default(null) })
export const searchResultSchema = z.object({ entries: z.array(searchEntrySchema), errors_by_repo: z.record(z.string(), errorSchema), cursor: z.string().nullable() })
export const changeRefSchema = z.object({ repo: z.string(), number: natural })
export const statsSchema = z.object({ items: z.array(changeRefSchema.extend({ additions: natural.nullable(), deletions: natural.nullable(), changed_files: natural.nullable() })) })

export type Descriptor = z.infer<typeof descriptorSchema>
export type Capabilities = z.infer<typeof capabilitiesSchema>
export type CreateChangeRequest = z.infer<typeof createChangeRequestSchema>
export type ReviewInput = z.infer<typeof reviewInputSchema>
export type MergeInput = z.infer<typeof mergeInputSchema>
export type RequestState = z.infer<typeof stateInputSchema>["state"]
export type Connection = z.infer<typeof connectionSchema>
export type Integrations = z.infer<typeof integrationsSchema>
export type Connect = z.infer<typeof connectSchema>
export type Person = z.infer<typeof personSchema>
export type ChangeRequest = z.infer<typeof changeRequestSchema>
export type ChangeRequestDetail = z.infer<typeof detailSchema>
export type Comment = z.infer<typeof commentSchema>
export type Review = z.infer<typeof reviewSchema>
export type Check = z.infer<typeof checkSchema>
export type ChangedFile = z.infer<typeof changedFileSchema>
export type Thread = z.infer<typeof threadSchema>
export type Issue = z.infer<typeof issueSchema>
export type IssueDetail = z.infer<typeof issueDetailSchema>
export type Reaction = z.infer<typeof reactionSchema>
export type ReactionGroup = z.infer<typeof reactionGroupSchema>
export type Label = z.infer<typeof labelSchema>
export type Participant = z.infer<typeof participantSchema>
export type Reviewer = z.infer<typeof reviewerSchema>
export type Viewer = z.infer<typeof viewerSchema>
export type AutoMerge = z.infer<typeof autoMergeSchema>
export type Autolink = z.infer<typeof autolinkSchema>
export type ReferenceSigil = z.infer<typeof referenceSigilSchema>
export type UpdateMethod = z.infer<typeof updateMethodSchema>
export type EditInput = z.infer<typeof editInputSchema>
export type ReactionInput = z.infer<typeof reactionInputSchema>
export type ReviewersInput = z.infer<typeof reviewersInputSchema>
export type LabelsInput = z.infer<typeof labelsInputSchema>
export type BranchUpdateInput = z.infer<typeof branchUpdateInputSchema>
export type AutoMergeInput = z.infer<typeof autoMergeInputSchema>
export type ViewedState = z.infer<typeof viewedStateSchema>
export type ViewedFile = z.infer<typeof viewedFileSchema>
export type CheckoutSource = z.infer<typeof checkoutSourceSchema>
export type Reference = z.infer<typeof referenceSchema>
export type RepositorySummary = z.infer<typeof repositorySummarySchema>
export type Owner = z.infer<typeof ownerSchema>
export type NewRepository = z.infer<typeof newRepositorySchema>
export type SearchQuery = z.infer<typeof searchQuerySchema>
export type SearchEntry = z.infer<typeof searchEntrySchema>
export type SearchResult = z.infer<typeof searchResultSchema>
export type ChangeRef = z.infer<typeof changeRefSchema>
export type ChangeStats = z.infer<typeof statsSchema>["items"][number]
export type Repo = { host: string; repo: string }
export type RequestRef = Repo & { number: number }
