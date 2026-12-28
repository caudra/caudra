import type { EnumOption } from "@agentclientprotocol/sdk"
import { useState, type FormEvent, type ReactNode } from "react"

import { AskFooter, type AskSeat } from "#web/chat/ask-actions"
import { BlockInSpace } from "#web/chat/block-in-space"
import { DISMISS, DISMISS_HINT, SKIP, SUBMIT, TIP_DISMISS, TIP_SKIP } from "@/chat/ask-words"
import { choiceKey } from "#web/chat/attention"
import { brief } from "@/chat/budget"
import { byField, draftsOf, fieldLabel, fieldsOf, optionLabel, submission, withDraft, type Draft, type Drafts, type Field } from "@/chat/form"
import { MAX_STICKY_TITLE, QUESTION_HEADING, QuestionCard } from "#web/chat/question-card"
import { LimitsHint } from "#web/chat/limits-hint"
import { BoundedText } from "#web/chat/show-more"
import { Diff, ToolContent } from "#web/chat/tool-content"
import { JsonTree } from "#web/chat/tools/bodies/json-tree"
import { commandOf, inputDiff } from "@/chat/tools/model"
import { toolEntry } from "@/chat/tools/registry"
import { caudraMeta } from "@/acp/meta"
import { useLaidOut } from "#web/chat/command-block"
import type { Ask } from "@/chat/types"
import { Sticky } from "#web/components/surfaces/sticky"
import { Button } from "#web/components/ui/button"
import { Card, CardContent, CardFooter, CardHeader, CardTitle } from "#web/components/ui/card"
import { Input } from "#web/components/ui/input"
import { permissionPlace, rejects, shownOptions, UNTITLED_ASK, type Answer, type PermissionAsk } from "@/headless/asks"

type FormAsk = Extract<Ask, { kind: "form" }>

const INPUT_LABEL = "Input"

/** Everything the call would be run with, as a tree drawn only while open,
 * and open when nothing above shows it. */
function RawInput({ input, open }: { input: unknown; open: boolean }) {
  const [expanded, setExpanded] = useState(open)
  if (input === undefined || input === null) {
    return null
  }
  return (
    <details
      open={expanded}
      onToggle={(event) => setExpanded(event.currentTarget.open)}
      className="text-xs"
      data-testid="raw-input"
    >
      <summary className="text-muted-foreground select-none">{INPUT_LABEL}</summary>
      {expanded && (
        <div className="mt-1 max-h-64 overflow-auto rounded-md bg-muted p-2">
          <JsonTree value={input} />
        </div>
      )}
    </details>
  )
}

function BoundedCommand({ command }: { command: string }) {
  return <BoundedText text={command} className="max-h-64 overflow-auto rounded-md bg-muted p-2 font-mono text-xs whitespace-pre-wrap" />
}

/** A shell command to allow, laid out as the chat lays out the commands calls run. */
function ShellCommand({ command }: { command: string }) {
  return <BoundedCommand command={useLaidOut(command).text} />
}

/** The call to allow as the agent asked about it: what it runs or writes,
 * the scopes and cautions the agent sent, its whole input, and the options
 * by the agent's own names, with `children` after them. One that stands in
 * for a call too long to show can only be rejected or dismissed. */
export function PermissionCard({ ask, answer, children }: { ask: PermissionAsk; answer: Answer; children?: ReactNode }) {
  const { toolCall } = ask
  const options = shownOptions(ask)
  const command = commandOf(toolCall.rawInput)
  const diff = inputDiff(toolCall.rawInput)
  const place = permissionPlace(toolCall)
  const shell = toolEntry(null, caudraMeta(toolCall._meta).toolName).drafts === "command"
  return (
    <Card size="sm" className="attention-card" data-tone="approval" data-testid="permission-card">
      <CardHeader>
        <CardTitle>{brief(toolCall.title || UNTITLED_ASK)}</CardTitle>
        {place !== null && (
          <p className="text-xs text-muted-foreground" data-testid="permission-place">
            {brief(place)}
          </p>
        )}
      </CardHeader>
      <CardContent className="flex flex-col gap-2">
        {command !== null && (shell ? <ShellCommand command={command} /> : <BoundedCommand command={command} />)}
        {diff !== null && <Diff path={diff.path} oldText={diff.oldText} newText={diff.newText} />}
        {(toolCall.content ?? []).map((content, index) => (
          <ToolContent key={index} content={content} />
        ))}
        <RawInput input={toolCall.rawInput} open={command === null && diff === null} />
        {ask.policyDenied && <p role="alert" className="text-sm text-destructive">{ask.policyDenied}</p>}
      </CardContent>
      <CardFooter className="flex flex-wrap gap-2">
        {options.map((option, index) => (
          <Button
            key={option.optionId}
            size="sm"
            variant={rejects(option.kind) ? "outline" : "default"}
            data-kind={option.kind}
            {...choiceKey(index)}
            onClick={() => answer(ask.requestId, { outcome: { outcome: "selected", optionId: option.optionId } })}
          >
            {brief(option.name)}
          </Button>
        ))}
        {ask.replaced && (
          <Button size="sm" variant="outline" onClick={() => answer(ask.requestId, { outcome: { outcome: "cancelled" } })}>
            {DISMISS}
          </Button>
        )}
        {children}
      </CardFooter>
    </Card>
  )
}

function Options({
  field,
  options,
  many,
  draft,
  onChange,
}: {
  field: Field
  options: EnumOption[]
  many: boolean
  draft: Draft
  onChange: (draft: Draft) => void
}) {
  const picked = Array.isArray(draft) ? draft : []
  return options.map((option) => (
    <label key={option.const} className="flex items-center gap-2">
      <input
        type={many ? "checkbox" : "radio"}
        name={field.name}
        checked={many ? picked.includes(option.const) : draft === option.const}
        onChange={(event) =>
          onChange(
            many
              ? event.target.checked
                ? [...picked, option.const]
                : picked.filter((chosen) => chosen !== option.const)
              : option.const
          )
        }
      />
      {optionLabel(option)}
    </label>
  ))
}

function Control({ field, draft, onChange }: { field: Field; draft: Draft; onChange: (draft: Draft) => void }) {
  const { control } = field
  switch (control.kind) {
    case "boolean":
      return (
        <input
          type="checkbox"
          name={field.name}
          checked={draft === true}
          onChange={(event) => onChange(event.target.checked)}
          className="size-4"
        />
      )
    case "choice":
    case "choices":
      return <Options field={field} options={control.options} many={control.kind === "choices"} draft={draft} onChange={onChange} />
    case "number":
      return (
        <Input
          type="number"
          name={field.name}
          inputMode={control.integer ? "numeric" : "decimal"}
          step={control.integer ? 1 : "any"}
          min={control.minimum ?? undefined}
          max={control.maximum ?? undefined}
          value={typeof draft === "string" ? draft : ""}
          onChange={(event) => onChange(event.target.value)}
        />
      )
    case "text":
      return (
        <Input
          name={field.name}
          value={typeof draft === "string" ? draft : ""}
          onChange={(event) => onChange(event.target.value)}
        />
      )
  }
}

function FieldRow({ field, error, children }: { field: Field; error: string | undefined; children: ReactNode }) {
  const inline = field.control.kind === "boolean"
  const options = field.control.kind === "choice" || field.control.kind === "choices" ? field.control.options : null
  const Wrapper = options ? "fieldset" : "label"
  const stick = options && options.length > 1 && field.title.length <= MAX_STICKY_TITLE
  const title = (
    <span className="font-medium">
      {fieldLabel(field)}
      {field.required && <span aria-hidden> *</span>}
    </span>
  )
  return (
    <Wrapper className={inline ? "flex items-center gap-2 text-sm" : "relative flex flex-col gap-1 text-sm"} data-field={field.name}>
      {options ? <legend className={stick ? "sr-only" : "mb-1"}>{title}</legend> : !inline && title}
      {stick && <Sticky aria-hidden className={QUESTION_HEADING}>{title}</Sticky>}
      {children}
      {inline && title}
      {field.description && <BoundedText text={field.description} className="font-sans text-xs whitespace-pre-wrap text-muted-foreground" />}
      {error && (
        <span role="alert" className="text-xs text-destructive">
          {error}
        </span>
      )}
    </Wrapper>
  )
}

/** A form the agent or an MCP server asks the user to fill, sent back with
 * each value typed as its schema says once every field checks out. One that
 * stands in for a form too long to show can only be declined. */
export function FormCard({ ask, answer, seat }: { ask: FormAsk; answer: Answer; seat: AskSeat }) {
  const [fields] = useState(() => fieldsOf(ask.schema))
  const [drafts, setDrafts] = useState<Drafts>(() => draftsOf(fields))
  const [errors, setErrors] = useState(byField<string>)
  const dismiss = { label: DISMISS, tip: TIP_DISMISS, hint: DISMISS_HINT, run: () => answer(ask.requestId, { action: "cancel" }) }
  const submit = (event: FormEvent) => {
    event.preventDefault()
    const checked = submission(fields, drafts)
    if (ask.replaced) {
      return
    }
    if ("errors" in checked) {
      setErrors(checked.errors)
    } else {
      answer(ask.requestId, { action: "accept", content: checked.content })
    }
  }
  return (
    <Card size="sm" className="attention-card" data-testid="question-card">
      <form onSubmit={submit} noValidate className="contents">
        <CardHeader>
          <CardTitle>
            <BoundedText text={ask.message} className="font-sans whitespace-pre-wrap" />
          </CardTitle>
        </CardHeader>
        <CardContent className="flex flex-col gap-3">
          {fields.map((field) => (
            <FieldRow key={field.name} field={field} error={errors[field.name]}>
              <Control
                field={field}
                draft={drafts[field.name] ?? field.initial}
                onChange={(draft) => setDrafts((current) => withDraft(current, field.name, draft))}
              />
            </FieldRow>
          ))}
        </CardContent>
        <AskFooter ask={ask} seat={seat} later={null} dismiss={dismiss} note={null}>
          {!ask.replaced && (
            <Button type="submit" size="sm">
              {SUBMIT}
            </Button>
          )}
          <Button type="button" size="sm" variant="outline" title={TIP_SKIP} onClick={() => answer(ask.requestId, { action: "decline" })}>
            {SKIP}
          </Button>
        </AskFooter>
      </form>
    </Card>
  )
}

/** A question the agent waits on: a tool to allow, or a form to fill. */
export function AskCard({ ask, answer, seat }: { ask: Ask; answer: Answer; seat: AskSeat }) {
  switch (ask.kind) {
    case "permission":
      return (
        <>
          <PermissionCard ask={ask} answer={answer}>
            <BlockInSpace sessionId={seat.sessionId} ask={ask} answer={answer} />
          </PermissionCard>
          <LimitsHint sessionId={seat.sessionId} />
        </>
      )
    case "form":
      return <FormCard ask={ask} answer={answer} seat={seat} />
    case "question":
      return <QuestionCard ask={ask} answer={answer} seat={seat} />
  }
}
