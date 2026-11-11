import { createContext, memo, useContext, useState, type ReactNode } from "react"
import { useRouter } from "@tanstack/react-router"

import type { ChangeView, EditRequest } from "@/acp/changes"
import { toolOutputSchema, type ToolOutput, type OutputPage } from "@/acp/structured"
import { ChangeDiff, useEditView } from "@/chat/change-diff"
import { CodeBlock } from "@/chat/code-block"
import { DiffPending } from "@/diff/pending"
import { MediaRow } from "@/media/row"
import { outputMedia } from "@/media/model"
import { Markdown, linkable } from "@/chat/markdown"
import { BoundedText, ToolCard } from "@/chat/tool-card"
import type { Subagent, ToolItem } from "@/chat/types"
import { Badge } from "@/components/ui/badge"
import { Button } from "@/components/ui/button"
import { TaskLink } from "@/orchestration/task-link"

type Keys<T> = T extends unknown ? keyof T : never
export type OutputKind = Keys<ToolOutput>
export const CARD_LABELS: Partial<Record<OutputKind, string>> = {
  Plain: "Output",
  Markdown: "Response",
  ReadDir: "Directory",
  ReadCode: "Read file",
  Diff: "Edit file",
  TodoList: "Plan",
  Answers: "Answers",
  WriteCode: "Write file",
  Patch: "Patch",
  GrepResult: "Search",
  Index: "Index",
  Memory: "Memory",
  Skill: "Skill",
  SourceCodeGraph: "Source graph",
  Shell: "Shell",
  Environment: "Environment",
  Batch: "Batch",
  Instructions: "Instructions",
  Image: "Image",
  SavedImage: "Saved image",
  WorkflowRun: "Workflow",
  Tasks: "Tasks",
  Peers: "Peers",
  Mcp: "MCP",
  Code: "Code"
}
/** Past this many characters, an edit shows as text rather than as a diff. */
const MAX_DIFF_CHARS = 256 * 1024
const TEXT_STYLE =
  "max-h-96 overflow-auto rounded-md bg-muted/30 p-2 font-mono text-xs whitespace-pre-wrap break-words"
const MAX_NESTING = 8
const PAGE_ENTRIES = 50

export const CardContext = createContext<{
  sessionId?: string
  outputPage?: (id: string, handle: string, offset: number) => Promise<OutputPage>
  stopChild?: (id: string, kind: "subagent" | "task") => Promise<void>
  /** One edit's change as the server diffs it, or null where it cannot. */
  editDiff?: (request: EditRequest) => Promise<ChangeView | null>
  childTools?: ReadonlyMap<string, ToolItem[]>
}>({})

/** Set around a call's output while it is still being written, which the server is not asked to
 * diff yet. */
export const LiveOutput = createContext(false)

export function FileLink({
  path,
  line,
  children
}: {
  path: string
  line?: number
  children?: ReactNode
}) {
  const router = useRouter({ warn: false })
  const file = line === undefined ? path : `${path}:${line}`
  const href = `?${new URLSearchParams({ file })}`
  return (
    <a
      className="break-all font-mono text-xs underline decoration-muted-foreground/50 underline-offset-4"
      href={href}
      onClick={(event) => {
        if (router && !event.ctrlKey && !event.metaKey && !event.shiftKey && event.button === 0) {
          event.preventDefault()
          void router.navigate({ to: ".", search: (previous) => ({ ...previous, file }), replace: true })
        }
      }}
    >
      {children ?? `${path}${line === undefined ? "" : `:${line}`}`}
    </a>
  )
}

function Text({ text }: { text: string }) {
  return <BoundedText text={text} className={TEXT_STYLE} />
}
function Json({ value }: { value: unknown }) {
  return <Text text={JSON.stringify(value, null, 2)} />
}
function Details({
  title,
  children,
  open = false
}: {
  title: ReactNode
  children: ReactNode
  open?: boolean
}) {
  const [expanded, setExpanded] = useState(open)
  return (
    <details
      open={expanded}
      onToggle={(event) => setExpanded(event.currentTarget.open)}
      className="min-w-0 rounded-md border p-2"
    >
      <summary className="text-xs">{title}</summary>
      {expanded && <div className="mt-2 flex min-w-0 flex-col gap-2">{children}</div>}
    </details>
  )
}
function Entries<T>({
  entries,
  children
}: {
  entries: readonly T[]
  children: (entry: T, index: number) => ReactNode
}) {
  const [limit, setLimit] = useState(PAGE_ENTRIES)
  return (
    <>
      {entries.slice(0, limit).map(children)}
      {entries.length > limit && (
        <Button size="sm" variant="outline" onClick={() => setLimit(limit + PAGE_ENTRIES)}>
          Show more · {entries.length - limit} remaining
        </Button>
      )}
    </>
  )
}
function DiffBody({ path, before = "", after = "", patch }: { path: string; before?: string; after?: string; patch?: string }) {
  const { editDiff } = useContext(CardContext)
  const live = useContext(LiveOutput)
  const oversized = before.length + after.length + (patch?.length ?? 0) > MAX_DIFF_CHARS
  const view = useEditView(editDiff, oversized || live ? null : patch === undefined ? { path, before, after } : { patch })
  if (view) return <ChangeDiff path={path} view={view} />
  if (view === undefined) return <DiffPending compact />
  if (oversized || patch !== undefined) return <Text text={patch ?? after} />
  return <ChangeDiff path={path} view={{ before, after }} />
}
function Nested({ value, depth }: { value: unknown; depth: number }) {
  const parsed = toolOutputSchema.safeParse(value)
  return parsed.success ? (
    <StructuredOutput output={parsed.data} depth={depth + 1} />
  ) : (
    <Json value={value} />
  )
}

export function ChildControls({
  id,
  kind,
  active
}: {
  id: string
  kind: "subagent" | "task"
  active: boolean
}) {
  const { stopChild, childTools } = useContext(CardContext)
  const [stopping, setStopping] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const tools = childTools?.get(id) ?? []
  return (
    <div className="flex flex-col gap-2">
      {tools.length > 0 && (
        <Details title={`Open transcript · ${tools.length} calls`}>
          <Entries entries={tools}>{(item) => <ToolCard key={item.key} item={item} />}</Entries>
        </Details>
      )}
      {active && stopChild && (
        <Button
          size="sm"
          variant="outline"
          className="self-start"
          disabled={stopping}
          onClick={() => {
            setStopping(true)
            setError(null)
            void stopChild(id, kind)
              .catch((error: unknown) =>
                setError(error instanceof Error ? error.message : "Could not stop this work.")
              )
              .finally(() => setStopping(false))
          }}
        >
          {stopping ? "Stopping…" : kind === "task" ? "Stop task" : "Cancel subagent"}
        </Button>
      )}
      {error && (
        <p role="alert" className="text-xs text-destructive">
          {error}
        </p>
      )}
    </div>
  )
}

export function SubagentCard({ subagent }: { subagent: Subagent }) {
  return (
    <section
      className="flex flex-col gap-2 rounded-lg border p-3 text-xs"
      data-testid="subagent"
      data-state={subagent.state}
    >
      <div className="flex items-center gap-2">
        <span className="min-w-0 flex-1 break-words font-medium">{subagent.label}</span>
        <Badge variant={subagent.state === "failed" ? "destructive" : "secondary"}>
          {subagent.state}
        </Badge>
      </div>
      <p className="font-mono text-muted-foreground">{subagent.id}</p>
      <p className="text-muted-foreground">
        {subagent.model}
        {subagent.toolCalls !== undefined && ` · ${subagent.toolCalls} calls`}
        {subagent.durationMs !== undefined && ` · ${(subagent.durationMs / 1000).toFixed(1)}s`}
        {subagent.promptId && ` · prompt ${subagent.promptId}`}
      </p>
      {subagent.activity && <p>{subagent.activity}</p>}
      {subagent.tokens !== null && <p>{subagent.tokens.toLocaleString()} tokens</p>}
      {subagent.error && <p className="text-destructive">{subagent.error}</p>}
      <ChildControls id={subagent.id} kind="subagent" active={subagent.state === "working"} />
      <TaskLink taskId={subagent.id} />
      {subagent.state === "working" && <TaskLink taskId={subagent.id}>Guide</TaskLink>}
      {subagent.output && (
        <Details title="Agent report">
          <Markdown text={subagent.output} />
        </Details>
      )}
    </section>
  )
}

export const StructuredOutput = memo(function StructuredOutput({
  output,
  depth = 0
}: {
  output: ToolOutput
  depth?: number
}) {
  const kind = Object.keys(output)[0] as OutputKind
  return (
    <div
      data-card-kind={kind}
      role="group"
      aria-label={CARD_LABELS[kind] ?? "Tool output"}
      className="flex min-w-0 flex-col gap-2 text-xs"
    >
      {depth >= MAX_NESTING ? (
        <p>Open the parent output to inspect deeper calls.</p>
      ) : (
        body(output, depth)
      )}
    </div>
  )
})

function body(output: ToolOutput, depth: number): ReactNode {
  if ("Plain" in output) return <Text text={output.Plain.text} />
  if ("Markdown" in output) return <Markdown text={output.Markdown.text} />
  if ("ReadDir" in output) return <Text text={output.ReadDir.text} />
  if ("ReadCode" in output) {
    const value = output.ReadCode
    return (
      <>
        <FileLink path={value.path} line={value.start_line} />
        {outputMedia(output).map((item) => (
          <MediaRow key={item.title} item={item} />
        ))}
        <CodeBlock
          text={value.lines.join("\n")}
          language={value.path.split(".").at(-1)}
          startLine={value.start_line}
        />
        <p className="text-muted-foreground">{value.total_lines.toLocaleString()} lines in file</p>
      </>
    )
  }
  if ("Diff" in output) {
    const value = output.Diff
    return (
      <>
        <p>{value.summary}</p>
        <DiffBody path={value.path} before={value.before} after={value.after} />
      </>
    )
  }
  if ("WriteCode" in output) {
    const value = output.WriteCode
    return (
      <>
        <p>{value.byte_count.toLocaleString()} bytes written</p>
        {outputMedia(output).map((item) => (
          <MediaRow key={item.title} item={item} />
        ))}
        <DiffBody path={value.path} before="" after={value.lines.join("\n")} />
      </>
    )
  }
  if ("Patch" in output)
    return (
      <Entries entries={output.Patch.files}>
        {(file) => (
          <section key={file.path} className="flex flex-col gap-1">
            <div className="flex flex-wrap gap-2">
              <FileLink path={file.path} />
              <span className="text-emerald-700 dark:text-emerald-300">+{file.additions}</span>
              <span className="text-red-700 dark:text-red-300">−{file.deletions}</span>
              {file.truncated && <span>Partial patch</span>}
            </div>
            <DiffBody path={file.path} patch={file.patch} />
          </section>
        )}
      </Entries>
    )
  if ("TodoList" in output)
    return (
      <ol className="flex flex-col gap-2">
        <Entries entries={output.TodoList}>
          {(todo, index) => (
            <li key={index} data-status={todo.status} className="flex gap-2">
              <span aria-label={todo.status}>
                {todo.status === "completed" ? "✓" : todo.status === "in_progress" ? "◐" : "○"}
              </span>
              <span
                className={
                  todo.status === "completed" || todo.status === "cancelled"
                    ? "text-muted-foreground line-through"
                    : ""
                }
              >
                {todo.content}
              </span>
              <span className="ml-auto text-muted-foreground">{todo.priority}</span>
            </li>
          )}
        </Entries>
      </ol>
    )
  if ("Answers" in output) {
    const value = output.Answers
    return (
      <>
        {!Array.isArray(value) && <p>{value.note}</p>}
        <dl>
          <Entries entries={Array.isArray(value) ? value : value.answers}>
            {(answer, index) => (
              <div key={index} className="mb-2">
                <dt className="font-medium">{answer.header}</dt>
                <dd>
                  {answer.labels.join(", ")}
                  {answer.by === "autopilot" && <Badge variant="secondary">Autopilot</Badge>}
                </dd>
              </div>
            )}
          </Entries>
        </dl>
      </>
    )
  }
  if ("GrepResult" in output)
    return (
      <>
        <Entries entries={output.GrepResult.entries}>
          {(entry) => (
            <section key={entry.path} className="overflow-hidden rounded border p-2">
              <FileLink path={entry.path} />
              <Entries entries={entry.groups}>
                {(group, index) => (
                  <div key={index} className="my-1 border-t pt-1">
                    <Entries entries={group.lines}>
                      {(line, index) => (
                        <div
                          key={index}
                          className="flex gap-3 font-mono leading-5"
                          data-hit={line.is_match}
                        >
                          <FileLink path={entry.path} line={line.line_nr}>
                            {line.line_nr}
                          </FileLink>
                          <span className="min-w-0 whitespace-pre-wrap break-words">
                            {line.text}
                          </span>
                        </div>
                      )}
                    </Entries>
                  </div>
                )}
              </Entries>
            </section>
          )}
        </Entries>
        {output.GrepResult.capped && (
          <p>Results capped · {output.GrepResult.capped.files_scanned} files searched</p>
        )}
      </>
    )
  if ("Index" in output) {
    const value = output.Index
    return (
      <>
        <FileLink path={value.path} />
        {value.kind === "directory" ? (
          <ul>
            <Entries entries={value.entries}>
              {(entry) => (
                <li key={entry.name}>
                  <FileLink path={`${value.path}/${entry.name}`}>
                    {entry.name}
                    {entry.kind === "directory" ? "/" : ""}
                  </FileLink>
                </li>
              )}
            </Entries>
          </ul>
        ) : (
          <>
            <Entries entries={value.lines}>
              {(line) => (
                <div key={line.output_line} className="font-mono whitespace-pre-wrap">
                  {line.source_range ? (
                    <FileLink path={value.path} line={line.source_range.start_line}>
                      {line.text}
                    </FileLink>
                  ) : (
                    line.text
                  )}
                </div>
              )}
            </Entries>
            {value.parse_error && <p>Some syntax could not be parsed.</p>}
          </>
        )}
        {value.truncated && <p>Index truncated.</p>}
      </>
    )
  }
  if ("Memory" in output) {
    const value = output.Memory
    return (
      <>
        {value.notices?.map((notice) => (
          <p key={notice}>{notice}</p>
        ))}
        {value.kind === "lines" ? (
          <>
            <h4>{value.heading}</h4>
            <Entries entries={value.lines}>
              {(line) => (
                <p key={line.id}>
                  <span className="mr-2 font-mono text-muted-foreground">{line.id}</span>
                  {line.text}
                </p>
              )}
            </Entries>
          </>
        ) : value.kind === "notes" ? (
          <Entries entries={value.notes}>
            {(note) => (
              <Details key={note.name} title={`${note.name} · ${note.tokens} tokens`}>
                <Markdown text={note.body} />
              </Details>
            )}
          </Entries>
        ) : value.kind === "hits" ? (
          <>
            <h4>Search · {value.query}</h4>
            <Entries entries={value.hits}>
              {(hit) => (
                <p key={hit.seq}>
                  {hit.path ? <FileLink path={hit.path}>{hit.name}</FileLink> : hit.name} ·{" "}
                  {hit.heading}
                  <br />
                  {hit.line}
                </p>
              )}
            </Entries>
          </>
        ) : (
          <Entries entries={value.groups}>
            {(group) => (
              <Details key={group.tag} title={group.tag}>
                <Entries entries={group.notes}>
                  {(note) => (
                    <p key={note.name}>
                      {note.name} · {note.tokens} tokens
                    </p>
                  )}
                </Entries>
              </Details>
            )}
          </Entries>
        )}
      </>
    )
  }
  if ("Skill" in output)
    return (
      <>
        <p className="font-mono">{output.Skill.location}</p>
        <Markdown text={output.Skill.body} />
      </>
    )
  if ("SourceCodeGraph" in output) {
    const value = output.SourceCodeGraph
    return (
      <>
        <h4>{value.headline}</h4>
        <Entries entries={value.rows}>
          {(row, index) => (
            <div key={index} className="rounded border p-2">
              <FileLink path={row.path} line={row.line_start}>
                {row.name}
              </FileLink>{" "}
              <Badge variant="secondary">{row.kind}</Badge>
              <p className="text-muted-foreground">
                {row.path}:{row.line_start}–{row.line_end}
                {row.inbound !== undefined && ` · ${row.inbound} callers`}
                {row.outbound !== undefined && ` · ${row.outbound} calls`}
                {row.test_scope && " · test"}
              </p>
            </div>
          )}
        </Entries>
        {value.source && (
          <CodeBlock
            text={value.source.lines.join("\n")}
            startLine={value.source.line_start}
            language={value.source.path.split(".").at(-1)}
          />
        )}
        <p>{value.footer}</p>
      </>
    )
  }
  if ("Shell" in output) {
    const value = output.Shell
    return (
      <>
        <div className="flex flex-wrap gap-2 text-muted-foreground">
          <span>{value.relative_workdir || "."}</span>
          <span>{(value.duration_ms / 1000).toFixed(1)}s</span>
          <Badge variant={value.exit_code === 0 ? "secondary" : "destructive"}>
            {value.timed_out
              ? "Timed out"
              : value.signal !== null
                ? `Signal ${value.signal}`
                : `Exit ${value.exit_code ?? "unknown"}`}
          </Badge>
        </div>
        {value.stdout && <Text text={value.stdout} />}
        {value.stderr && (
          <section className="border-l-2 border-destructive pl-2">
            <p>stderr</p>
            <Text text={value.stderr} />
          </section>
        )}
        {(value.stdout_capture_truncated ||
          value.stderr_capture_truncated ||
          value.output_limit_exceeded) && <p>Output was truncated by the server.</p>}
        {value.filter && (
          <p className="text-muted-foreground">Filtered by {value.filter.stages.join(", ")}</p>
        )}
      </>
    )
  }
  if ("Environment" in output)
    return (
      <>
        <h4>{output.Environment.headline}</h4>
        <p>{output.Environment.summary}</p>
        <dl className="grid grid-cols-[auto_1fr] gap-x-4 gap-y-1">
          {output.Environment.facts.map((fact) => (
            <div key={fact.label} className="contents">
              <dt className="text-muted-foreground">{fact.label}</dt>
              <dd className="break-words">{fact.value}</dd>
            </div>
          ))}
        </dl>
        <Entries entries={output.Environment.commands}>
          {(command) => (
            <p key={command.id}>
              {command.available ? "✓" : "×"} {command.id} {command.version}
            </p>
          )}
        </Entries>
      </>
    )
  if ("Batch" in output)
    return (
      <Entries entries={output.Batch.entries}>
        {(entry, index) => (
          <Details
            key={index}
            title={
              <span>
                {entry.tool} · {entry.summary}{" "}
                <Badge variant={entry.status === "Error" ? "destructive" : "secondary"}>
                  {entry.status}
                </Badge>
              </span>
            }
            open={entry.effect === "mutating"}
          >
            {entry.input && (
              <CodeBlock
                text={"Code" in entry.input ? entry.input.Code.code : entry.input.Script.code}
                language={
                  "Code" in entry.input ? entry.input.Code.language : entry.input.Script.language
                }
              />
            )}
            {entry.annotation && <p>{entry.annotation}</p>}
            {entry.output && <Nested value={entry.output} depth={depth} />}
          </Details>
        )}
      </Entries>
    )
  if ("Instructions" in output)
    return (
      <Entries entries={output.Instructions.blocks}>
        {(block) => (
          <Details key={block.path} title={block.path}>
            <Markdown text={block.content} />
          </Details>
        )}
      </Entries>
    )
  if ("Image" in output) {
    const { text } = output.Image
    return (
      <figure>
        <MediaRow item={outputMedia(output)[0]} />
        <figcaption>{text}</figcaption>
      </figure>
    )
  }
  if ("SavedImage" in output)
    return (
      <>
        <MediaRow item={outputMedia(output)[0]} />
        <FileLink path={output.SavedImage.path} />
        <p>{output.SavedImage.text}</p>
        {output.SavedImage.generated && <p>Generated with {output.SavedImage.generated.model}</p>}
      </>
    )
  if ("HtmlRender" in output) return <MediaRow item={outputMedia(output)[0]} />
  if ("WorkflowRun" in output) {
    const value = output.WorkflowRun
    return (
      <>
        <TaskLink taskId={`workflow:${value.run_id}`} />
        <div className="flex justify-between gap-2">
          <h4 className="font-medium">{value.display_name}</h4>
          <Badge variant={value.status === "failed" ? "destructive" : "secondary"}>
            {value.status}
          </Badge>
        </div>
        <p>
          {value.usage.agents_admitted} / {value.agent_budget} agents ·{" "}
          {value.usage.tokens_used.toLocaleString()} tokens
        </p>
        <ol className="flex flex-wrap gap-2">
          {value.phases.map((phase) => (
            <li
              key={phase}
              className={
                phase === value.phase ? "font-medium text-primary" : "text-muted-foreground"
              }
            >
              {value.phase_history.some((entry) => entry.title === phase) ? "✓ " : "○ "}
              {phase}
            </li>
          ))}
        </ol>
        {value.pause_message && <p>{value.pause_message}</p>}
        {value.error && <p className="text-destructive">{value.error}</p>}
        <Entries entries={value.logs}>{(log, index) => <p key={index}>{log.message}</p>}</Entries>
        {value.result_preview && <Markdown text={value.result_preview} />}
        {value.roster.length > 0 && (
          <Details title="Agents">
            <Entries entries={value.roster}>
              {(entry, index) => <Json key={index} value={entry} />}
            </Entries>
          </Details>
        )}
      </>
    )
  }
  if ("Tasks" in output)
    return output.Tasks.length ? (
      <Entries entries={output.Tasks}>
        {(task) => (
          <section key={task.invocation_id} className="flex flex-col gap-2 rounded border p-2">
            <TaskLink taskId={task.task_id} />
            <div className="flex justify-between">
              <span>{task.label}</span>
              <Badge variant="secondary">{task.state}</Badge>
            </div>
            <p className="font-mono text-muted-foreground">
              {task.task_id} · {task.root_call_id}
            </p>
            {task.duration_ms !== undefined && <p>{(task.duration_ms / 1000).toFixed(1)}s</p>}
            {task.result_preview && <Markdown text={task.result_preview} />}
            {task.reports?.map((report, index) => (
              <Markdown key={index} text={report} />
            ))}
            {task.output_ref && (
              <p>
                Output · {task.output_ref.line_count} lines · {task.output_ref.id}
              </p>
            )}
            <ChildControls
              id={task.task_id}
              kind={task.kind === "shell" ? "task" : "subagent"}
              active={["queued", "running", "cancelling"].includes(task.state)}
            />
          </section>
        )}
      </Entries>
    ) : (
      <p>No tasks.</p>
    )
  if ("Peers" in output) {
    const value = output.Peers
    const entries =
      value.kind === "sessions"
        ? value.sessions
        : value.kind === "topics"
          ? value.topics
          : value.kind === "work"
            ? value.work
            : null
    return (
      <>
        <h4>{value.kind}</h4>
        {entries ? (
          <Entries entries={entries}>
            {(entry, index) => <Json key={index} value={entry} />}
          </Entries>
        ) : (
          <Json value={value} />
        )}
      </>
    )
  }
  if ("Mcp" in output)
    return (
      <>
        {output.Mcp.title && <h4>{output.Mcp.title}</h4>}
        <Entries entries={output.Mcp.blocks}>
          {(block, index) => (
            <div key={index}>
              {block.kind === "text" || block.kind === "excerpt" ? (
                <Markdown text={block.text} />
              ) : block.kind === "structured" ? (
                <Json value={block.value} />
              ) : block.kind === "resource" || block.kind === "resource_link" ? (
                <>
                  <p>
                    {linkable(block.uri) ? (
                      <a href={block.uri} target="_blank" rel="noopener noreferrer">
                        {block.uri}
                      </a>
                    ) : (
                      block.uri
                    )}
                  </p>
                  {block.kind === "resource" && block.text && <Text text={block.text} />}
                </>
              ) : (
                <p>
                  {block.kind} · {block.bytes} bytes · {block.mime_type}
                </p>
              )}
            </div>
          )}
        </Entries>
        {output.Mcp.structured !== undefined && <Json value={output.Mcp.structured} />}
        {output.Mcp.schema_mismatch && <p>{output.Mcp.schema_mismatch}</p>}
      </>
    )
  if ("Code" in output) {
    const value = output.Code
    return (
      <>
        <CodeBlock text={value.code} language="typescript" />
        <Badge variant={value.outcome.status === "completed" ? "secondary" : "outline"}>
          {value.outcome.status}
        </Badge>
        <Entries entries={value.calls ?? []}>
          {(call, index) => (
            <Details
              key={index}
              title={
                <span>
                  {call.called_as ?? `${call.server}.${call.tool}`} · {call.status}
                </span>
              }
            >
              {call.hosted?.output ? (
                <Nested value={call.hosted.output} depth={depth} />
              ) : (
                call.output && <StructuredOutput output={{ Mcp: call.output }} depth={depth + 1} />
              )}
              {call.error && <Text text={call.error} />}
            </Details>
          )}
        </Entries>
        {value.stdout && <Text text={value.stdout} />}
        {value.result && <Text text={value.result} />}
        {"message" in value.outcome && <p className="text-destructive">{value.outcome.message}</p>}
        {value.state_note && <p>{value.state_note}</p>}
      </>
    )
  }
  return <Json value={output} />
}
