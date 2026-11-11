import { z } from "zod"

const natural = z.number().int().nonnegative()
const time = z.iso.datetime({ offset: true })
export const sourceSchema = z.enum(["token", "cli"])
export const mergeMethodSchema = z.enum(["merge", "squash", "rebase"])
export const personSchema = z.object({ login: z.string(), name: z.string().nullable(), url: z.string().nullable() })
export const capabilitiesSchema = z.object({
  change_requests: z.boolean(), create_change_requests: z.boolean(), review: z.boolean(), issues: z.boolean(), merge_methods: z.array(mergeMethodSchema),
  resolve_threads: z.boolean(), drafts: z.boolean(), change_request_noun: z.string().nullable(),
})
export const credentialFieldSchema = z.object({ id: z.string(), label: z.string(), secret: z.boolean(), placeholder: z.string() })
export const descriptorSchema = z.object({
  id: z.string(), name: z.string(), default_host: z.string().nullable(), host_label: z.string(), host_placeholder: z.string(),
  sources: z.array(sourceSchema), fields: z.array(credentialFieldSchema), token_url: z.string().nullable(), capabilities: capabilitiesSchema,
})
export const connectionSchema = z.object({
  id: z.string(), integration: z.string(), host: z.string(), source: sourceSchema, account: personSchema.nullable(),
  status: z.enum(["connected", "unauthorized", "unreachable", "unchecked"]), detail: z.string().nullable(),
})
export const integrationsSchema = z.object({ integrations: z.array(descriptorSchema), connections: z.array(connectionSchema) })
export const connectSchema = z.object({ integration: z.string(), host: z.string(), source: sourceSchema, fields: z.record(z.string(), z.string()) })
export const errorSchema = z.object({
  error: z.string(), reason: z.enum(["not_connected", "unauthorized", "forbidden", "not_found", "rate_limited", "unreachable", "unsupported", "invalid", "conflict", "failed"]),
  retry_at: time.nullable(),
})
export class IntegrationError extends Error {
  readonly reason: z.infer<typeof errorSchema>["reason"]
  readonly retry_at: string | null
  constructor(error: z.infer<typeof errorSchema>) {
    super(error.error)
    this.reason = error.reason
    this.retry_at = error.retry_at
  }
}

export const changeRequestSchema = z.object({
  number: natural, title: z.string(), url: z.string(), state: z.enum(["open", "closed", "merged"]), draft: z.boolean(),
  author: personSchema.nullable(), head_ref: z.string(), head_sha: z.string(), base_ref: z.string(), created_at: time, updated_at: time,
  comments: natural, checks: z.enum(["pending", "success", "failure", "neutral"]).nullable(),
  review_decision: z.enum(["approved", "changes_requested", "review_required"]).nullable(),
  additions: natural.nullable(), deletions: natural.nullable(), changed_files: natural.nullable(),
})
export const commentSchema = z.object({ id: z.string(), author: personSchema.nullable(), body: z.string(), created_at: time, updated_at: time, url: z.string().nullable() })
export const reviewSchema = z.object({
  id: z.string(), author: personSchema.nullable(), state: z.enum(["approved", "changes_requested", "commented", "dismissed", "pending"]), body: z.string(), submitted_at: time.nullable(),
})
export const permissionsSchema = z.object({ comment: z.boolean(), review: z.boolean(), merge: z.boolean(), resolve: z.boolean(), close: z.boolean() })
export const detailSchema = changeRequestSchema.extend({
  body: z.string(), mergeable: z.enum(["clean", "blocked", "conflicted", "behind", "unknown"]), permissions: permissionsSchema,
  comments_list: z.array(commentSchema), reviews: z.array(reviewSchema),
})
export const checkSchema = z.object({
  name: z.string(), status: z.enum(["queued", "in_progress", "completed"]),
  conclusion: z.enum(["success", "failure", "neutral", "cancelled", "skipped", "timed_out", "action_required"]).nullable(),
  url: z.string().nullable(), started_at: time.nullable(), completed_at: time.nullable(), summary: z.string().nullable(),
})
export const changedFileSchema = z.object({
  path: z.string(), previous_path: z.string().nullable(), status: z.enum(["added", "modified", "removed", "renamed", "copied"]),
  additions: natural, deletions: natural, binary: z.boolean(),
})
export const fileRevisionsSchema = z.object({ path: z.string(), old: z.string().nullable(), new: z.string().nullable(), binary: z.boolean(), too_large: z.boolean() })
export const threadSchema = z.object({
  id: z.string(), path: z.string(), line: natural.nullable(), start_line: natural.nullable(), side: z.enum(["old", "new"]),
  resolved: z.boolean(), outdated: z.boolean(), can_resolve: z.boolean(), can_reply: z.boolean(), comments: z.array(commentSchema),
})
export const issueSchema = z.object({ key: z.string(), title: z.string(), state: z.string(), done: z.boolean(), kind: z.string().nullable(), url: z.string(), assignee: personSchema.nullable(), updated_at: time, labels: z.array(z.string()) })
export const issueDetailSchema = issueSchema.extend({ body: z.string(), reporter: personSchema.nullable(), created_at: time, comments_list: z.array(commentSchema) })
export const issuesSchema = z.object({ items: z.array(issueSchema), next_cursor: z.string().nullable() })
export const changeRequestsSchema = z.object({ items: z.array(changeRequestSchema), next_cursor: z.string().nullable() })
export const checksSchema = z.object({ items: z.array(checkSchema) })
export const filesSchema = z.object({ items: z.array(changedFileSchema), truncated: z.boolean() })
export const threadsSchema = z.object({ items: z.array(threadSchema) })
export const commentInputSchema = z.object({ body: z.string() })
export const resolvedInputSchema = z.object({ resolved: z.boolean() })
export const reviewInputSchema = z.object({
  verdict: z.enum(["approve", "request_changes", "comment"]), body: z.string(),
  comments: z.array(z.object({ path: z.string(), line: natural, side: z.enum(["old", "new"]), start_line: natural.nullable(), body: z.string() })),
})
export const mergeInputSchema = z.object({ method: mergeMethodSchema, title: z.string().nullable(), message: z.string().nullable(), expected_head_sha: z.string() })
export const stateInputSchema = z.object({ state: z.enum(["open", "closed", "ready", "draft"]) })
export const repositorySchema = z.object({ default_branch: z.string(), can_create: z.boolean() })
export const createChangeRequestSchema = z.object({ head: z.string().trim().min(1), base: z.string().trim().min(1), title: z.string().trim().min(1), body: z.string(), draft: z.boolean() })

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
export type Repo = { host: string; repo: string }
export type RequestRef = Repo & { number: number }
