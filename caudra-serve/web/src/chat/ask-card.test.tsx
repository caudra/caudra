import { describe, expect, test } from "bun:test"
import type { CreateElicitationRequest, ElicitationSchema, RequestPermissionRequest } from "@agentclientprotocol/sdk"
import { renderToStaticMarkup } from "react-dom/server"
import { act } from "react"
import { createRoot } from "react-dom/client"

import { FormCard, PermissionCard } from "#web/chat/ask-card"
import type { Ask } from "@/chat/types"
import { KEYS_HEADING, PREVIEW_MIME } from "@/headless/asks"
import { LONE_SEAT, seated } from "#web/test/seat"

/** The `session/request_permission` frames `caudra serve` sent in Ask mode for
 * a file edit and a file write outside the project and a deleting shell
 * command, recorded with the fake provider. */
const RECORDED = new URL("./fixtures/asks.json", import.meta.url)
/** The typed MCP form `caudra serve` forwarded, recorded with the fake provider. */
const RECORDED_FORM = new URL("./fixtures/form.json", import.meta.url)
/** An advisory needs Auto mode and a decision engine the fake provider cannot
 * play, so the shell ask gains one as caudra-acp words it. */
const DELETE_CAUTION =
  "\n\nDecision engine caution: May delete files (88%).\n\nDecision engine estimates do not authorize this action."
const EDIT_SCOPE = "/home/outside-notes.txt"
const WRITE_SCOPE = "/home/outside-fresh.txt"
const SHELL_SCOPE = "rm -f notes-old.txt # caudra-workdir"
const EDIT_PATH = "../outside-notes.txt"
const WRITE_PATH = "../outside-fresh.txt"
const REMOVED = "- first line"
const ADDED = "+ edited line"
const WRITTEN = ["+ first line", "+ second line"]
const OPTION_NAMES = ["Allow once", "Allow exact call for conversation", "Reject once", "Reject exact call for project"]
const SCOPES_HEADING = "Permission scopes:"
const COMPUTER_PLACE = "In computer `web-test` (desktop-ubuntu · isolated VM · network: public · no host folders)"
const PREVIEW_PNG = "iVBORw0KGgo="
const SPELLED_KEYS = "Ctrl+Shift+T"

type Recorded = Record<"edit" | "write" | "shell", { id: number; params: RequestPermissionRequest }>

async function recorded(): Promise<Recorded> {
  return (await Bun.file(RECORDED).json()) as Recorded
}

function askOf({ id, params }: { id: number; params: RequestPermissionRequest }): Ask {
  return { kind: "permission", requestId: id, toolCall: params.toolCall, options: params.options }
}

function withCaution(ask: Ask): Ask {
  if (ask.kind !== "permission") {
    return ask
  }
  const [scopes] = ask.toolCall.content ?? []
  if (scopes?.type !== "content" || scopes.content.type !== "text") {
    throw new Error("the recorded shell ask has no scope text")
  }
  const content = [{ ...scopes, content: { ...scopes.content, text: scopes.content.text + DELETE_CAUTION } }]
  return { ...ask, toolCall: { ...ask.toolCall, content } }
}

function render(ask: Ask): string {
  if (ask.kind !== "permission") {
    throw new Error("not a permission ask")
  }
  return renderToStaticMarkup(<PermissionCard ask={ask} answer={() => undefined} />)
}

describe("an approval card", () => {
  test("shows a file edit's diff, scopes, and input", async () => {
    const markup = render(askOf((await recorded()).edit))

    expect(markup).toContain(EDIT_PATH)
    expect(markup).toContain(REMOVED)
    expect(markup).toContain(ADDED)
    expect(markup).toContain(SCOPES_HEADING)
    expect(markup).toContain(EDIT_SCOPE)
    expect(markup).toContain('data-testid="raw-input"')
    expect(markup).not.toContain('role="tree"')
  })

  test("shows the whole content a file write would create", async () => {
    const markup = render(askOf((await recorded()).write))

    expect(markup).toContain(WRITE_PATH)
    for (const line of WRITTEN) {
      expect(markup).toContain(line)
    }
    expect(markup).toContain(WRITE_SCOPE)
  })

  test("shows a shell call's scopes and the engine's caution", async () => {
    const markup = render(withCaution(askOf((await recorded()).shell)))

    expect(markup).toContain(SHELL_SCOPE)
    expect(markup).toContain("Decision engine caution: May delete files (88%).")
    expect(markup).toContain("Decision engine estimates do not authorize this action.")
  })

  test("offers each option by the name the agent sent", async () => {
    const markup = render(askOf((await recorded()).shell))

    for (const name of OPTION_NAMES) {
      expect(markup).toContain(`>${name}</button>`)
    }
  })

  test("names the computer a call runs in under its title", () => {
    const ask: Extract<Ask, { kind: "permission" }> = {
      kind: "permission",
      requestId: 1,
      toolCall: { toolCallId: "call", title: "Run make", rawInput: { command: "make" }, _meta: { caudra: { permissionPlace: COMPUTER_PLACE } } },
      options: [],
    }

    expect(render(ask)).toContain(`data-testid="permission-place">${COMPUTER_PLACE}</p>`)
  })

  test("names no place for a call on this machine", async () => {
    expect(render(askOf((await recorded()).shell))).not.toContain('data-testid="permission-place"')
  })

  test("shows the screen around a desktop call's target and the keys it presses", () => {
    const ask: Extract<Ask, { kind: "permission" }> = {
      kind: "permission",
      requestId: 1,
      toolCall: {
        toolCallId: "call",
        title: "Click in computer box",
        rawInput: { action: "click", x: 10, y: 20 },
        content: [
          { type: "content", content: { type: "image", data: PREVIEW_PNG, mimeType: PREVIEW_MIME } },
          { type: "content", content: { type: "text", text: `${KEYS_HEADING}\`\`\`\n${SPELLED_KEYS}\n\`\`\`` } },
        ],
      },
      options: [],
    }

    const markup = render(ask)

    expect(markup).toContain(`data-testid="content-image" src="data:${PREVIEW_MIME};base64,${PREVIEW_PNG}"`)
    expect(markup).toContain(SPELLED_KEYS)
  })

  test.each<[string, string | null, string]>([
    ["a shell command laid out", "shell", "cd web &amp;&amp;\n  bun install &amp;&amp;\n  bun run build"],
    ["another tool's command as written", "terminal_send", "cd web &amp;&amp; bun install &amp;&amp; bun run build"],
  ])("shows %s", (_name, toolName, shown) => {
    const ask: Extract<Ask, { kind: "permission" }> = {
      kind: "permission",
      requestId: 1,
      toolCall: { toolCallId: "call", title: "Run", rawInput: { command: "cd web && bun install && bun run build" }, _meta: { caudra: { toolName } } },
      options: [],
    }
    expect(render(ask)).toContain(`>${shown}</`)
  })

  test("opens the raw input of a call it has no preview for", async () => {
    const ask: Extract<Ask, { kind: "permission" }> = {
      kind: "permission",
      requestId: 1,
      toolCall: { toolCallId: "call", title: "Run formy.deploy", rawInput: { target: "prod", force: true } },
      options: [],
    }
    const container = document.createElement("div")
    const root = createRoot(container)
    try {
      await act(async () => {
        root.render(<PermissionCard ask={ask} answer={() => undefined} />)
        await import("#web/chat/tools/bodies/json-viewer")
      })
      expect(container.querySelector('details[open] [role="tree"] [data-path="/force"]')?.textContent).toContain("true")
    } finally {
      act(() => root.unmount())
    }
  })
})

/** The markup of one field of a rendered form, up to the next field. */
function fieldOf(markup: string, name: string): string {
  const start = markup.indexOf(`data-field="${name}"`)
  expect(start).toBeGreaterThan(-1)
  const end = markup.indexOf("data-field=", start + 1)
  return markup.slice(start, end === -1 ? undefined : end)
}

describe("a form card", () => {
  test("renders a typed control per field, filled with its default", async () => {
    const frame = (await Bun.file(RECORDED_FORM).json()) as {
      id: number
      params: CreateElicitationRequest & { message: string; requestedSchema: ElicitationSchema }
    }
    const ask: Ask = { kind: "form", requestId: frame.id, message: frame.params.message, schema: frame.params.requestedSchema }
    const markup = renderToStaticMarkup(seated(<FormCard ask={ask} answer={() => undefined} seat={LONE_SEAT} />))

    expect(fieldOf(markup, "confirm")).toMatch(/type="checkbox"[^>]*checked=""/)
    expect(fieldOf(markup, "count")).toMatch(/type="number"[^>]*step="1"[^>]*value="3"/)
    expect(fieldOf(markup, "ratio")).toMatch(/type="number"[^>]*step="any"/)
    expect(fieldOf(markup, "region")).toMatch(/type="radio"[^>]*checked=""\/>eu<\/label>/)
    expect(fieldOf(markup, "tags")).toMatch(/type="checkbox"[^>]*checked=""\/>a<\/label>/)
    expect(fieldOf(markup, "labels")).toMatch(/type="checkbox"[^>]*\/>Why<\/label>/)
    expect(fieldOf(markup, "branch")).toContain(" *</span>")
  })
})
