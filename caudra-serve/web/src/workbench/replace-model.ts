import { dirty, type Document } from "@/workbench/model"
import type { ReplaceApply, ReplacePreview, ReplaceRequest } from "@/workbench/schema"

export type ReplacementPreview = { request: ReplaceRequest; preview: ReplacePreview; selected: ReadonlySet<string> }
export type ReplacementState =
  | { phase: "idle" | "loading" }
  | ({ phase: "preview" | "confirming" | "applying" } & ReplacementPreview)
  | { phase: "done"; result: ReplaceApply }
  | { phase: "failed"; error: string }

const SKIP_REASONS = {
  binary: "The file is binary or not UTF-8 text.",
  too_large: "The file exceeds the size limit.",
  vanished: "The file no longer exists.",
  ignored: "The file is ignored by the search rules.",
  excluded: "The file is excluded by the search filters.",
  no_matches: "The file has no matching text.",
  unavailable: "The file could not be read.",
} satisfies Record<Extract<ReplaceApply["files"][number], { status: "skipped" }>["reason"], string>

export function hasDraft(documents: Record<string, Document>, path: string): boolean {
  return Object.hasOwn(documents, path) && (dirty(documents[path]) || documents[path].saving)
}

export function defaultSelection(preview: ReplacePreview, documents: Record<string, Document>): Set<string> {
  return new Set(preview.files.filter(file => !hasDraft(documents, file.path)).map(file => file.path))
}

export function selectedFiles({ preview, selected }: ReplacementPreview) {
  return preview.files.filter(file => selected.has(file.path)).map(file => ({ path: file.path, expected_hash: file.hash }))
}

export function selectedMatches({ preview, selected }: ReplacementPreview): number {
  return preview.files.reduce((count, file) => count + (selected.has(file.path) ? file.matches.length : 0), 0)
}

export function replacementResult(file: ReplaceApply["files"][number]): string {
  switch (file.status) {
    case "replaced": return `Replaced ${file.count} ${file.count === 1 ? "match" : "matches"}.`
    case "stale": return "The file changed since the preview. Preview replacements again."
    case "skipped": return `Skipped. ${SKIP_REASONS[file.reason]}`
    case "failed": return `Failed. ${file.error} Reload the file and preview replacements again.`
  }
}
