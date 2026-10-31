export interface ScriptedTurn {
  text?: string
  thinking?: string
  tool?: { name: string; arguments: Record<string, unknown> }
}

export interface Scenario {
  prompt: string
  turns: ScriptedTurn[]
}

export const SMOKE_PROMPT = "Read the local fixture for the web smoke test."
export const SMOKE_REPLY = "The local fixture says hello. The scripted reply is complete."
export const SCENARIOS: Scenario[] = [{
  prompt: SMOKE_PROMPT,
  turns: [
    { thinking: "I will read the local fixture.", text: "Reading the fixture now.", tool: { name: "file_read", arguments: { filePath: "fixture.txt" } } },
    { text: SMOKE_REPLY },
  ],
}]

interface Message { role: string; content?: string | { text?: string }[]; tool_calls?: unknown[] }
interface CompletionRequest { stream?: boolean; messages: Message[]; tools?: unknown[] }

function text(message: Message) {
  return typeof message.content === "string" ? message.content : message.content?.map((part) => part.text ?? "").join("") ?? ""
}

export function scriptedModel(record: (entry: unknown) => void) {
  return Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    async fetch(request) {
      const url = new URL(request.url)
      if (url.pathname.endsWith("/models")) return Response.json({ data: [{ id: "scripted", object: "model" }] })
      if (!url.pathname.endsWith("/chat/completions") || request.method !== "POST") return new Response("Not found", { status: 404 })
      const body = await request.json() as CompletionRequest
      const promptIndex = body.messages.findLastIndex((message) => message.role === "user" && SCENARIOS.some((scenario) => text(message).includes(scenario.prompt)))
      const scenario = SCENARIOS.find((scenario) => promptIndex >= 0 && text(body.messages[promptIndex]).includes(scenario.prompt))
      const completedTools = body.messages.slice(promptIndex + 1).filter((message) => message.role === "tool").length
      const turn = body.tools?.length && scenario ? scenario.turns[Math.min(completedTools, scenario.turns.length - 1)] : { text: "Web smoke session" }
      record({ path: url.pathname, promptIndex, completedTools, turn, streamed: body.stream })
      if (!body.stream) return Response.json({ id: "scripted", object: "chat.completion", model: "scripted", choices: [{ index: 0, message: { role: "assistant", content: turn.text ?? "" }, finish_reason: "stop" }], usage: { prompt_tokens: 100, completion_tokens: 20, total_tokens: 120 } })
      const encoder = new TextEncoder()
      const stream = new ReadableStream<Uint8Array>({
        start(controller) {
          const send = (delta: unknown, finish_reason: string | null = null) => controller.enqueue(encoder.encode(`data: ${JSON.stringify({ id: "scripted", object: "chat.completion.chunk", model: "scripted", choices: [{ index: 0, delta, finish_reason }] })}\n\n`))
          send({ role: "assistant" })
          if (turn.thinking) send({ reasoning_content: turn.thinking })
          for (const word of turn.text?.match(/\S+\s*/g) ?? []) send({ content: word })
          if (turn.tool) {
            send({ tool_calls: [{ index: 0, id: `fixture-${completedTools}`, type: "function", function: { name: turn.tool.name, arguments: "" } }] })
            const args = JSON.stringify(turn.tool.arguments)
            const middle = Math.floor(args.length / 2)
            for (const part of [args.slice(0, middle), args.slice(middle)]) send({ tool_calls: [{ index: 0, function: { arguments: part } }] })
          }
          send({}, turn.tool ? "tool_calls" : "stop")
          controller.enqueue(encoder.encode("data: [DONE]\n\n"))
          controller.close()
        },
      })
      return new Response(stream, { headers: { "Content-Type": "text/event-stream" } })
    },
  })
}
