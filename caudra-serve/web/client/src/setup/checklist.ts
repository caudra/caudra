import type { ModelSetup } from "@/setup/api"

export function setupChecklist(project: boolean, model: ModelSetup | null, session: boolean, hidden: boolean) {
  const steps = [
    { key: "project", label: "Add a project folder", done: project },
    { key: "provider", label: "Connect a model provider", done: model?.ready === true },
    { key: "session", label: "Start your first session", done: session },
  ] as const
  return hidden || steps.every((step) => step.done) ? null : steps
}
