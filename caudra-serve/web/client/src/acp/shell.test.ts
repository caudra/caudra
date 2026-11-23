import { expect, test } from "bun:test"
import type { AnyMessage } from "@agentclientprotocol/sdk"

import { connectAcp } from "@/acp/connection"
import { SHELL_BACKGROUND, SHELL_STOP, shellConflict } from "@/acp/shell"

const SESSION = "ses_0vkjvr2phecyyz4a0pmkzqbyq8"
const CALL = { toolCallId: "toolu_cargo", subagentId: "tsk_explore-1" }
const TASK = "tsk_shell-cargo-test"
const IN_BACKGROUND = "the shell command already runs in the background"
const UNKNOWN_CALL = "no shell command of the session came from that call"
const INVALID_REQUEST = -32600
const INVALID_PARAMS = -32602

/** A channel whose requests `sent` yields, answered by what the test enqueues on `input`. */
function channel() {
  let input!: ReadableStreamDefaultController<AnyMessage>
  const outgoing: AnyMessage[] = []
  let wake = () => {}
  const readable = new ReadableStream<AnyMessage>({ start(controller) { input = controller } })
  const writable = new WritableStream<AnyMessage>({ write(message) {
    outgoing.push(message)
    wake()
  } })
  const through = connectAcp({ stream: { readable, writable }, closed: new Promise(() => {}), close: () => {} }, new Proxy({}, { get: () => () => undefined }) as never)
  const sent = async (): Promise<AnyMessage & { id: string | number }> => {
    while (outgoing.length === 0) await new Promise<void>(resolve => { wake = resolve })
    const message = outgoing.shift()!
    if (!("id" in message) || message.id === null || message.id === undefined) throw new Error("Expected a request")
    return message as AnyMessage & { id: string | number }
  }
  return { through, input, sent }
}

test("moving a shell to the background names its call and answers the task it runs on", async () => {
  const { through, input, sent } = channel()
  const moved = through.backgroundShell(SESSION, CALL)
  const request = await sent()

  expect(request).toMatchObject({ method: SHELL_BACKGROUND, params: { sessionId: SESSION, ...CALL } })
  input.enqueue({ jsonrpc: "2.0", id: request.id, result: { taskId: TASK } })
  expect(await moved).toBe(TASK)
  through.close()
})

test("a refused stop says which conflict changed nothing", async () => {
  const { through, input, sent } = channel()
  const stopped = through.stopShell(SESSION, CALL)
  const request = await sent()

  expect(request).toMatchObject({ method: SHELL_STOP, params: { sessionId: SESSION, ...CALL } })
  const data = { details: IN_BACKGROUND, kind: "inBackground" }
  input.enqueue({ jsonrpc: "2.0", id: request.id, error: { code: INVALID_REQUEST, message: IN_BACKGROUND, data } })
  const refusal = await stopped.then(() => null, (error: unknown) => error)
  expect(shellConflict(refusal)).toBe("inBackground")
  through.close()
})

test("an unknown call is no conflict", async () => {
  const { through, input, sent } = channel()
  const stopped = through.stopShell(SESSION, CALL)
  const request = await sent()

  input.enqueue({ jsonrpc: "2.0", id: request.id, error: { code: INVALID_PARAMS, message: UNKNOWN_CALL } })
  const refusal = await stopped.then(() => null, (error: unknown) => error)
  expect(refusal).not.toBeNull()
  expect(shellConflict(refusal)).toBeNull()
  through.close()
})
