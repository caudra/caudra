import { useContext, useMemo } from "react"

import { isOpen } from "@/chat/calls"
import { nestedScope } from "@/chat/child-calls"
import { DelegatedCall } from "#web/chat/children/delegated-call"
import { DELEGATING_TOOL } from "@/chat/children/standing"
import { CodeBlock } from "#web/chat/code-block"
import { CommandBlock, SnippetBlock } from "#web/chat/command-block"
import { isShellLanguage } from "@/chat/tools/output"
import { RowDetails, useRowDetailsKey } from "#web/chat/row-details"
import { CopyMenuItem } from "#web/chat/row-menu"
import { STICKY_SCOPE } from "#web/chat/sticky"
import { Entries, Text } from "#web/chat/tools/bodies/kit"
import { FallbackBody, OutputBody } from "#web/chat/tools/bodies/output"
import { ToolHeader } from "#web/chat/tools/header"
import { DecisionAnswerBody } from "#web/chat/tools/bodies/decision-answer"
import { copyValue, rowName, toolDetails } from "@/chat/tools/model"
import { nestedHeader, nestedOpened, parsedOutput, SNIPPET_LANGUAGE, type NestedCall } from "@/chat/tools/nested"
import { Nest } from "#web/chat/tools/nesting"
import { NestedOutputBox, useOutputBox } from "#web/chat/tools/output-box"
import { boxedHeader } from "@/chat/output-box"
import { useOpen } from "@/chat/tools/pins"
import { LiveWindow } from "#web/chat/tools/window"
import { ProvenanceNote } from "#web/chat/tools/provenance"
import { opensOutput } from "@/chat/shell-view"
import { OpenShell, useShellOf } from "#web/chat/shells/open-shell"
import { toolIcons } from "#web/chat/tools/icons"
import { toolEntry } from "@/chat/tools/registry"
import { ServicesContext } from "@/chat/transcript"

/** A nested call's command or snippet, laid out as the same source is at the top level. */
function NestedSource({ source }: { source: NonNullable<NestedCall["source"]> }) {
  if (isShellLanguage(source.language)) return <CommandBlock command={source.code} />
  if (source.language === SNIPPET_LANGUAGE) return <SnippetBlock source={source.code} />
  return <CodeBlock text={source.code} language={source.language} />
}

/** One call inside another, drawn by the same header and the same bodies as a
 * call of the turn's own, its pin kept under its parent's `scope`. While it
 * runs, what it prints so far shows under its body, in an output box for a
 * shell command, which stays as it is once the command ends until the reader
 * no longer sees it. */
function NestedRow({ call, depth, scope }: { call: NestedCall; depth: number; scope: string }) {
  const { sessionId = "" } = useContext(ServicesContext)
  const output = useMemo(() => parsedOutput(call.output), [call.output])
  const [open, setOpen] = useOpen(`${sessionId}:${scope}`, nestedOpened(call, output))
  const entry = toolEntry(null, call.tool)
  const box = useOutputBox(entry.drafts === "command", call.execution, call.ranBy?.id)
  const shown = open && box.held ? boxedHeader(nestedHeader(call, output)) : nestedHeader(call, output)
  const details = toolDetails({ ...call, toolName: call.tool })
  const detailsKey = useRowDetailsKey(details, true)
  const opened = useShellOf(call.ranBy?.id ?? "")
  const opens = call.ranBy && opened !== null && opensOutput({ toolName: call.tool, execution: call.execution }) ? call.ranBy.id : null
  return (
    <section className={`tool ${STICKY_SCOPE}`} data-testid="nested-call" data-nested data-status={call.execution} data-tool={call.tool} data-provenance={call.provenance} {...detailsKey.row}>
      <ToolHeader
        parts={shown}
        decisions={call.decisions}
        icon={toolIcons[entry.icon]}
        open={open}
        onToggle={() => setOpen(!open)}
        details={<RowDetails {...details} label={rowName(shown)} placement="trailing" {...detailsKey.control}><CopyMenuItem kind={call.tool === "shell" && call.source ? "copyCommand" : "copyInput"} noun={call.tool === "shell" && call.source ? "Command" : "Input"} text={call.source?.code ?? copyValue(call.input)} /><CopyMenuItem kind="copyOutput" noun="Output" text={copyValue(call.output ?? call.error)} /></RowDetails>}
        action={opens !== null && <OpenShell callId={opens} />}
      />
      <Nest>
        {open && (
          <div className="tool-body">
            {call.source && <NestedSource source={call.source} />}
            {box.held ? (
              <NestedOutputBox ref={box.ref} call={call} output={output} />
            ) : (
              <>
                {call.answer ? <DecisionAnswerBody answer={call.answer} /> : output ? <OutputBody output={output} depth={depth + 1} scope={scope} runner={call.ranBy} input={call.input} /> : call.output !== undefined && <FallbackBody value={call.output} />}
                {call.error && <Text text={call.error} />}
                {call.ranBy && isOpen(call.execution) && <LiveWindow id={call.ranBy.key} child={call.ranBy.id} live empty />}
              </>
            )}
            <ProvenanceNote call={call} />
          </div>
        )}
      </Nest>
    </section>
  )
}

/** Calls inside a call, a page at a time, each a row of its own, or the card
 * of the child one that delegates started. */
export function NestedCalls({ calls, depth, scope }: { calls: readonly NestedCall[]; depth: number; scope: string }) {
  return (
    <div className="tool-nested">
      <Entries entries={calls}>
        {(call, index) => (
          <DelegatedCall key={index} callId={call.tool === DELEGATING_TOOL ? (call.ranBy?.id ?? null) : null}>
            <NestedRow call={call} depth={depth} scope={nestedScope(scope, index)} />
          </DelegatedCall>
        )}
      </Entries>
    </div>
  )
}
