/** A call whose arguments stream in two halves, or as `parts` of their JSON,
 * each sent only once the spec releases it. */
type ScriptedCall = { name: string } & ({ arguments: Record<string, unknown> } | { parts: string[] })

/** How much of the prompt a response says it has read, as llama.cpp says it. */
type PromptProgress = { processed: number; total: number; cache: number }

export interface ScriptedTurn {
  hold?: boolean
  /** Sent before the response, which waits for a release after each. */
  prefill?: readonly PromptProgress[]
  /** Holds the response's head, then its first output, each until a release. */
  silent?: boolean
  text?: string
  parts?: string[]
  thinking?: string | string[]
  tool?: ScriptedCall
  /** Calls made together in one response, in place of `tool`. */
  tools?: ScriptedCall[]
}

export interface Scenario {
  prompt: string
  turns: ScriptedTurn[]
}

/** Two requests that report their prompt progress, with a read between them. */
export const PREFILL_PROMPT = "Report how fast the scripted prompt is read."
export const PREFILL_REPLY = "The scripted prompt is read."
/** Its request waits for the provider, then for the first output. */
export const WAIT_PROMPT = "Answer once the scripted provider is ready."
export const WAIT_REPLY = "The scripted provider was ready."
export const WAIT_CHILD_PROMPT = "Hand the slow request to a child."
export const WAIT_CHILD_LABEL = "Wait for the scripted provider"
export const WAIT_CHILD_REPLY = "The child waited."
/** Its first request is refused as overloaded, and its second answers. */
export const OVERLOADED_PROMPT = "Answer once the scripted provider has room."
export const OVERLOADED_REPLY = "The scripted provider had room."
const OVERLOADED = { status: 503, headers: { "Retry-After": "60" } }
/** Hands `STALL_CHILD_PROMPT` to a child. The scripted model is out for as long as anyone asks it, and any other answers. */
export const STALL_PROMPT = "Hand a request to a child of a provider that is out."
export const STALL_REPLY = "The child was handed its request."
export const STALL_CHILD_LABEL = "Review auth"
export const STALL_CHILD_REPLY = "The auth review is done."
const STALL_CHILD_PROMPT = "Review auth while the scripted provider is out."
/** Another model of the scripted provider, for a request to move to. */
export const SPARE_MODEL = "spare"
const OUT = { status: 503, headers: { "Retry-After": "600" } }
export const PREFILL_REQUESTS = [
  [{ processed: 8_000, total: 48_000, cache: 8_000 }, { processed: 20_000, total: 48_000, cache: 8_000 }],
  [{ processed: 49_000, total: 50_000, cache: 48_000 }],
] as const

export const SMOKE_PROMPT = "Read the local fixture for the web smoke test."
export const SMOKE_REPLY = "The local fixture says hello. The scripted reply is complete."
export const DECISION_PROMPT = "Check the documentation for Caudra configuration and print the fixture result."
export const DECISION_REPLY = "The configuration check finished."
export const CHANGE_REQUEST_COMPOSED = { title: "Add a farewell function", body: "## Summary\n- Add a reusable farewell function.\n\n## Testing\n- Review the new function." }
export const IMAGE_PROMPT = "Inspect the pasted composer image."
export const IMAGE_REPLY = "The pasted image reached the scripted model."
export const HOLD_PROMPT = "Hold this composer turn until released."
export const HOLD_STATUS = "The composer test turn is waiting for release."
export const HOLD_DONE = "The held turn has finished."
export const STREAM_PROMPT = "Write the checkpoints in one continuous answer."
export const STREAM_THOUGHT = ["Checking the first step.", " Then the second step."]
export const STREAM_PARTS = [
  "First checkpoint.",
  "\n\n" + Array.from({ length: 32 }, (_, i) => `Another line of the long reply at step ${i}.`).join("\n\n") + "\n\nSecond checkpoint.",
  "\n\nFinal checkpoint.",
]
export const STEER_PROMPT = "Use this steering instruction in the active turn."
export const STEER_REPLY = "The steering instruction reached the active turn."
export const QUEUE_PROMPT = "Run the edited composer follow-up."
export const QUEUE_REPLY = "The edited queue item ran in its own turn."
export const QUEUE_SECOND_PROMPT = "Run the second server-queued prompt."
export const QUEUE_SECOND_REPLY = "The second server-queued prompt reached the model."
export const REPLACE_PROMPT = "Replace the held turn with this queued prompt."
export const REPLACE_REPLY = "The queued prompt replaced the held turn."
export const MENTION_PROMPT = "Read the selected composer file context."
export const MENTION_REPLY = "The selected file context reached the model."
export const RETRY_PROMPT = "Replace this reply when the turn is retried."
export const RETRY_FIRST_REPLY = "This is the original reply before retry."
export const RETRY_NEXT_REPLY = "This is the replacement reply after retry."
export const TIMELINE_PROMPT = "Exercise the structured timeline cards."
export const CHILD_PROMPT = "Reply with the timeline child result."
export const ORCHESTRATION_PROMPT = "Start a child for the browser orchestration check."
export const ORCHESTRATION_CHILD = "Keep working until the browser guides this child."
export const ORCHESTRATION_LABEL = "Check browser orchestration"
export const ORCHESTRATION_GUIDE = "Read the fixture again using browser guidance."
export const ORCHESTRATION_GUIDED = "The child followed the browser guidance."
export const ORCHESTRATION_GUIDE_WAIT = "The guided child is still working."
export const ORCHESTRATION_REPLACE = "Replace this child turn from the browser."
export const ORCHESTRATION_REPLACED = "The child started the replacement turn."
export const ORCHESTRATION_REPLACE_WAIT = "The replacement child is still working."
export const ORCHESTRATION_FIRST = "The child saved its first checkpoint."
export const ORCHESTRATION_LATEST = "The child saved its latest checkpoint."
export const ORCHESTRATION_WAIT = "The child is waiting for browser guidance."
export const ORCHESTRATION_PAGE_MESSAGES = 50
export const SHELL_REVEAL_PROMPT = "Start a background command, then one in the turn, for the shell link check."
export const SHELL_REVEAL_BACKGROUND = "sleep 600"
export const SHELL_REVEAL_RELEASE = "shell-reveal.release"
export const SHELL_REVEAL_REPLY = "The command in the turn ended."
export const SHELL_VIEW_PROMPT = "Start a background command that prints two lines, for the shell view check."
export const SHELL_VIEW_FIRST = "shell-view-first-line"
export const SHELL_VIEW_SECOND = "shell-view-second-line"
export const SHELL_VIEW_RELEASE = "shell-view.release"
export const SHELL_VIEW_REPLY = "The background command is printing."
export const SHELL_MOVE_PROMPT = "Run a long command in the turn, for the shell move check."
export const SHELL_STOP_PROMPT = "Run a command in the turn that never ends, for the shell stop check."
export const SHELL_MOVE_STARTED = "shell-move-started"
export const SHELL_MOVE_DONE = "shell-move-done"
export const SHELL_MOVE_RELEASE = "shell-move.release"
export const SHELL_MOVE_REPLY = "The turn went on after the move."
export const SHELL_STOP_REPLY = "The turn went on after the stop."
const ORCHESTRATION_CHECKPOINTS = 28
export const CHILDREN_PROMPT = "Start two children for the browser child-session check."
export const CHILDREN_REPLY = "Both children reported back."
/** Tall enough that a short window scrolls the parent's timeline above the first child. */
const CHILDREN_PLAN = ["Starting both children.", ...Array.from({ length: 16 }, (_, step) => `${step + 1}. Check the fixture's part ${step + 1}.`)].join("\n")
export const CHILD_A_PROMPT = "Find the callers for the browser child-session check."
export const CHILD_A_LABEL = "Find the callers"
export const CHILD_A_STARTED = "The first child read the fixture."
export const CHILD_A_WAIT = "The first child waits for guidance."
export const CHILD_B_PROMPT = "Map the callees for the browser child-session check."
export const CHILD_B_LABEL = "Map the callees"
export const CHILD_B_STARTED = "The second child searched the fixture."
export const CHILD_B_WAIT = "The second child waits to be stopped."
export const CHILD_B_DONE = "The second child finished without a stop."
export const CHILD_GUIDE = "Ask the reader which callers matter."
export const CHILD_GUIDED_REPLY = "The first child kept the direct callers."
const childTask = (description: string, prompt: string) => ({ name: "task", arguments: { description, prompt, background: false, model: "scripted/scripted" } })
export const BATCH_CHILDREN_PROMPT = "Start two children from one batch for the browser check."
export const BATCH_CHILDREN_REPLY = "Both batched children reported back."
export const BATCH_CHILD_A_PROMPT = "Find the batched callers for the browser check."
export const BATCH_CHILD_A_LABEL = "Find the batched callers"
export const BATCH_CHILD_A_WAIT = "The first batched child waits for release."
export const BATCH_CHILD_B_PROMPT = "Map the batched callees for the browser check."
export const BATCH_CHILD_B_LABEL = "Map the batched callees"
export const BATCH_CHILD_B_DONE = "The second batched child is done."
const batchedTask = ({ name, arguments: parameters }: ReturnType<typeof childTask>) => ({ tool: name, parameters })
export const TUI_CHILD_PROMPT = "Start a child from the terminal for the joined page check."
export const TUI_CHILD_LABEL = "Work beside the page"
const TUI_CHILD_TASK = "Batch two searches, run a snippet and a command, then reply, while a page joins."
export const TUI_CHILD_THOUGHT = "I will batch two searches before the command."
const TUI_CHILD_BATCH = [
  { tool: "file_glob", parameters: { pattern: "*.txt" } },
  { tool: "file_grep", parameters: { pattern: "Hello", include: "*.txt" } },
]
export const TUI_CHILD_SEARCHES = TUI_CHILD_BATCH.length
export const TUI_CHILD_RUNNING = "The child prints while the page watches."
export const TUI_CHILD_OUTPUT = "tui-child-printed"
export const TUI_CHILD_READY = "tui-child.ready"
export const TUI_CHILD_LATER = [
  { marker: "tui-child.joined", line: "tui-child-saw-the-join" },
  { marker: "tui-child.reloaded", line: "tui-child-saw-the-reload" },
]
export const TUI_CHILD_RELEASE = "tui-child.release"
const awaitFile = (file: string) => `until [ -e ${file} ]; do sleep 0.1; done`
const TUI_CHILD_COMMAND = [
  `echo ${TUI_CHILD_OUTPUT}`,
  `touch ${TUI_CHILD_READY}`,
  ...TUI_CHILD_LATER.flatMap(({ marker, line }) => [awaitFile(marker), `echo ${line}`]),
  awaitFile(TUI_CHILD_RELEASE),
].join("; ")
export const TUI_CHILD_REPLY = "The terminal's child holds its reply open."
export const TUI_PARENT_REPLY = "The terminal's child reported to its parent."
export const SHELL_CHILD_PROMPT = "Start a child that runs a command, for the show in chat check."
export const SHELL_CHILD_REPLY = "The command child reported back."
export const SHELL_CHILD_LABEL = "Run the command"
const SHELL_CHILD_TASK = "Run a command, then read on, for the show in chat check."
export const SHELL_CHILD_OUTPUT = "show-in-chat-output"
/** Enough steps after the command that the child's conversation opens with its row out of view. */
const SHELL_CHILD_STEPS = 16
export const SHELL_CHILD_DONE = "The command child is done."
export const BOX_PROMPT = "Run the command that prints forty lines, for the output box check."
export const BOX_REPLY = "The forty-line command ended."
export const BOX_BACKGROUND_PROMPT = "Start the forty-line command in the background, for the output box check."
export const BOX_BACKGROUND_REPLY = "The forty-line command runs in the background."
export const BOX_CHILD_PROMPT = "Start a child that runs the forty-line command, for the output box check."
export const BOX_CHILD_LABEL = "Print forty lines"
const BOX_CHILD_TASK = "Run the forty-line command, for the output box child check."
export const BOX_CHILD_REPLY = "The forty-line child reported back."
const BOX_CHILD_DONE = "The forty-line child is done."
/** What the forty-line command prints before each line's number, and once released. */
export const BOX_LINE = "box-line-"
export const BOX_PRINTED = 40
export const BOX_DONE = "box-done"
export const BOX_RELEASE = "output-box.release"
const BOX_COMMAND = `for i in $(seq 1 ${BOX_PRINTED}); do echo ${BOX_LINE}$i; sleep 0.05; done; until [ -e ${BOX_RELEASE} ]; do sleep 0.1; done; echo ${BOX_DONE}`
export const TIMELINE_REPLY = "The structured timeline check is complete.\n\n```typescript\nconst answer = 42\n```\n\nThe value is $6 \\times 7 = 42$, and \\(a^2+b^2=c^2\\).\n\n\\[\n\\sum_{k=1}^{n} k = \\frac{n(n+1)}{2}\n\\]\n\n```mermaid\nflowchart LR\n  Read --> Patch --> Verify\n  classDef done fill:#2e7d32\n  class Verify done\n```"
export const MOBILE_PROMPT = "Exercise the phone layout fixtures."
export const MOBILE_REPLY_START = "The phone layout fixtures are ready."
export const MOBILE_WIDE_LINE = `export const wideLine = "${"phone-layout-".repeat(24)}end"`
const MOBILE_REPLY = `${MOBILE_REPLY_START}\n\n\`\`\`typescript\n${MOBILE_WIDE_LINE}\n\`\`\`\n\n| Viewport | Width | Height | Touch | Keyboard | Bottom bar | Composer | Diff style | Terminal keys |\n| --- | --- | --- | --- | --- | --- | --- | --- | --- |\n| Small phone | 375 | 812 | yes | soft | shown | sticky | unified | Esc Ctrl Tab arrows |\n| Phone | 390 | 844 | yes | soft | shown | sticky | unified | Esc Ctrl Tab arrows |\n| Tablet | 768 | 1024 | yes | soft | shown | sticky | split or unified | Esc Ctrl Tab arrows |\n\nA long unbroken token: ${"x".repeat(160)}`
export const LONG_PROMPT = "Replay the long timeline fixture."
export const LONG_REPLY = "Long timeline stream finished."
export const CITE_PROMPT = "Write a reply for the composer citation check."
export const CITE_QUOTE = "Cite this sentence from the scripted reply."
export const CITE_REPLY = `${CITE_QUOTE} The rest stays out of the quote.`
export const CITE_FOLLOWUP = "Answer using the quoted context."
export const CITE_FOLLOWUP_REPLY = "The quoted context reached the model."
export const MEDIA_PROMPT = "Exercise the browser media viewers."
export const MEDIA_REPLY = "The media preview is ready."
export const MEDIA_FIXTURE = "media-fixture.png"
export const TUI_JPEG = "viewed.jpg"
export const TUI_IMAGE_PROMPT = "View the fixture and wait for the linked browser."
export const MEDIA_CHILD_PROMPT = "Start a background child that looks at the chart."
export const MEDIA_CHILD_STARTED = "The chart child is looking in the background."
export const MEDIA_CHILD_TASK = "Look at the chart for the browser lightbox check."
export const MEDIA_CHILD_LABEL = "Look at the chart"
export const MEDIA_CHILD_REPLY = "The child saw the chart."
export const MEDIA_CHILD_ALT = "Child chart"
export const MEDIA_SIDE_QUESTION = "What does the chart on the side show?"
export const MEDIA_SIDE_ANSWER = "The side chart shows build throughput."
const viewFixture = { tool: { name: "view_image", arguments: { path: MEDIA_FIXTURE } } }
export const PREVIEWS_PROMPT = "Write the shared preview fixtures."
export const PREVIEWS_REPLY = "The shared preview files are ready."
export const ARTIFACTS_PROMPT = "Draft the release dashboard, then revise it."
export const README_PROMPT = "What does the readme say first?"
export const README_REPLY = "It says to read it first."
export const VISUALS_PROMPT = "Why did p95 change between builds?"
export const VISUALS_REPLY = "The second build finished sooner."
export const SCROLL_VISUALS = "Compare the measurements across runs."
const scrollVisuals = `for (let run = 1; run <= 12; run++) {
  await render.table({title:'Measurements '+run,rows:[{run,ms:100},{run,ms:20}],search:true})
}`
export const VISUAL_SVG = '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 640 160"><title>Build stages</title><style>rect{fill:#174ea6}@media(prefers-color-scheme:dark){rect{fill:#8ab4f8}}</style><rect x="10" y="10" width="420" height="50"/><rect x="10" y="90" width="220" height="50"/></svg>'
const visuals = `const rows = [{build:'first',ms:100},{build:'second',ms:20}]
await render.chart({title:'Timing',type:'bar',rows,x:'build',y:'ms'})
await render.table({title:'Measurements',rows,pageSize:1})
await render.svg(${JSON.stringify(VISUAL_SVG)}, {title:'Stages'})`
export const ARTIFACTS_REPLY = "The release dashboard has two versions."
export const ARTIFACTS_TITLE = "Release dashboard"
export const artifactPage = (version: number) => `<!doctype html><html><body><h1 id="version">Dashboard version ${version}</h1></body></html>`
/** How long the snippet that renders the second version keeps running after it: until its
 * `timeoutSec` stops it, since the guest's clock stands still. */
export const ARTIFACTS_LIVE_SECONDS = 12
const artifactCall = (version: number) => {
  const render = `await render.html(${JSON.stringify(artifactPage(version))}, { title: ${JSON.stringify(ARTIFACTS_TITLE)} })`
  return version === 1
    ? { code: `return ${render}` }
    : { code: `${render}\nwhile (true) {}`, timeoutSec: ARTIFACTS_LIVE_SECONDS }
}
export const APPS_PROMPT = "Publish the tally app and open its UI."
export const APPS_REPLY = "The tally app is open."
export const APPS_REPUBLISH_PROMPT = "Publish the tally app again."
export const APPS_REPUBLISH_REPLY = "The tally app has a new revision."
/** The draft directory of the app the apps spec writes, relative to the session's project. */
export const APPS_DRAFT = "tally"
export const APPS_MCP_PROMPT = "Publish the tracker app."
export const APPS_MCP_REPLY = "The tracker app is published."
/** The draft directory of the app with an MCP role, relative to the session's project. */
export const APPS_MCP_DRAFT = "tracker"
export const SHEET_PROMPT = "Start the budget workbook, then raise the rent."
export const SHEET_REPLY = "The budget workbook has the new rent."
export const SHEET_BOOK = "budget.xlsx"
export const SHEET_RENT = 1200
export const SHEET_RAISED_RENT = 1300
const SHEET_GRID = `Item,Cost\nRent,${SHEET_RENT}\nTotal,=SUM(B2:B2)`
export const SHEET_AGENT_PROMPT = "Raise the rent once more in the open budget."
export const SHEET_AGENT_RENT = 1400
export const SHEET_AGENT_WAIT = "The rent is raised, and the turn waits."
export const SHEET_AGENT_REPLY = "The turn finished after the rent went up."
export const SHEET_BATCHES_PROMPT = "Raise the budget's rent, then add when each cost is due."
export const SHEET_BATCHES_REPLY = "The budget has the higher rent and a column for when each cost is due."
export const SHEET_BATCH_RENT = 1350
export const SHEET_DUE = "Due"
export const SHEET_RENT_DUE = "Monthly"
export const SHEET_AGAIN_PROMPT = "Raise the budget's rent again, and keep what I typed."
export const SHEET_AGAIN_WAIT = "The budget is read again, and the raise waits."
export const SHEET_AGAIN_RENT = 1450
export const SHEET_AGAIN_REPLY = "The rent is raised again, beside your edit."
export const REFERENCES_PROMPT = "Start a workbook whose total adds up a column and a cell."
export const REFERENCES_REPLY = "The workbook's total adds up the column and the cell."
export const REFERENCES_BOOK = "references.xlsx"
export const REFERENCES_FORMULA = "SUM(A1:A3)+B1"
const REFERENCES_GRID = `1,4,=${REFERENCES_FORMULA}\n2\n3`
/** A `code` call that sets `cells` of the budget workbook. */
const setBudget = (cells: Record<string, string | number>) => ({ name: "code", arguments: { code: `return await sheet.set(${JSON.stringify(SHEET_BOOK)}, ${JSON.stringify(cells)})` } })
/** The start of a `sheet.write` of the budget's rent, as far as a draft names the workbook and starts its grid. */
const WRITING_RENT = `sheet.write(${JSON.stringify(SHEET_BOOK)}, "Q1!B2", "${String(SHEET_AGENT_RENT).slice(0, 2)}`
export const GRAPH_PROMPT = "Read the schema of the people graph."
export const GRAPH_REPLY = "The people graph holds people and the companies they work at."
export const GRAPH_FILE = "people.cgraph"
export const DRAWING_PROMPT = "Draw the review flow, then mark its check."
export const DRAWING_REPLY = "The review flow is drawn, with its check marked."
export const DRAWING_FILE = "flow.excalidraw"
const DRAWING_FLOW = [
  { type: "rectangle", id: "start", x: 0, y: 0, width: 160, height: 80, label: { text: "Start" } },
  { type: "diamond", id: "check", x: 280, y: 0, width: 160, height: 80, label: { text: "Valid?" } },
  { type: "arrow", x: 160, y: 40, start: { id: "start" }, end: { id: "check" } },
]
/** A note under the check, and the area around the whole flow the call asks to show. */
const DRAWING_MARK = [
  { type: "text", id: "mark", x: 300, y: 100, text: "Checked" },
  { type: "cameraUpdate", x: -100, y: -180, width: 640, height: 480 },
]
export const DRAWING_PHOTO_PROMPT = "Read the drawing with the photo."
export const DRAWING_PHOTO_REPLY = "The drawing holds one photo."
export const DRAWING_PHOTO_FILE = "photo.excalidraw"
/** The drawing a person edits while the agent writes it, the shape it holds that the agent colours,
 * and the one it removes. */
export const DRAWING_SHARED_FILE = "edited.excalidraw"
export const DRAWING_SHARED_BOX = "box"
export const DRAWING_SHARED_GONE = "note"
export const DRAWING_AGENT_FILL = "#ffc9c9"
export const DRAWING_TURNS_PROMPT = "Colour the box I drew beside, and remove the note."
export const DRAWING_TURNS_WAIT = "The drawing waits for your shape."
export const DRAWING_TURNS_REPLY = "The box is coloured and the note is gone."
/** What the call answers before the number of elements it read. */
export const DRAWING_SEEN = "Elements read: "
export const DRAWING_STOP_PROMPT = "Colour the box in the open drawing, until stopped."
const DRAWING_STOP_REPLY = "The box is coloured without a stop."
const SHARED = JSON.stringify(DRAWING_SHARED_FILE)
const NAMED_BOX = `drawing.update(${SHARED}, ${JSON.stringify(DRAWING_SHARED_BOX)}`
const COLOUR_BOX = `await ${NAMED_BOX}, { backgroundColor: ${JSON.stringify(DRAWING_AGENT_FILL)} })`
/** A `code` call running `code`, its arguments sent in two parts with a pause once `named`, the start
 * of a call that writes, so the snippet drafts the write while the model holds it. */
function draftedCall(code: string, named: string): ScriptedCall {
  const args = JSON.stringify({ code })
  const escaped = JSON.stringify(named).slice(1, -1)
  const cut = args.indexOf(escaped) + escaped.length
  return { name: "code", parts: [args.slice(0, cut), args.slice(cut)] }
}
const draftedDrawingCall = (code: string) => draftedCall(code, NAMED_BOX)
export const PREVIEW_CSV = `Name,Duration,Result\n"Build, local",42,"Passed ""all"" checks"\n${Array.from({ length: 299 }, (_, index) => `Run ${index + 2},${index + 10},Passed`).join("\n")}\n`
export const PREVIEW_SVG = `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 640 360">
<style>.exported-bar{fill:#a5bcdf}</style>
<rect width="640" height="360" rx="24" fill="#183f39"/>
<text x="40" y="65" fill="#e8f5ef" font-size="30" font-family="sans-serif">Local build results</text>
<rect id="styled-bar" x="40" y="150" width="120" height="150" fill="#ff0000" style="fill:#8ed2b5"/>
<rect id="classed-bar" class="exported-bar" x="200" y="110" width="120" height="190" fill="#ff0000"/>
<rect x="360" y="90" width="120" height="210" fill="#f1cb7a"/>
</svg>`
export const PREVIEW_MARKDOWN = "# Preview notes\n\nCode, math and diagrams use the chat renderer.\n\n```typescript\nconst result = 42\n```\n\n$6 \\times 7 = 42$\n\n```mermaid\nflowchart LR\n  Read --> Preview --> Verify\n```\n\n![Blocked remote image](https://external.invalid/markdown.png)\n"
export function previewWav() {
  const samples = 65_536
  const bytes = Buffer.alloc(44 + samples, 64)
  bytes.write("RIFF", 0)
  bytes.writeUInt32LE(bytes.length - 8, 4)
  bytes.write("WAVEfmt ", 8)
  bytes.writeUInt32LE(16, 16)
  bytes.writeUInt16LE(1, 20)
  bytes.writeUInt16LE(1, 22)
  bytes.writeUInt32LE(8000, 24)
  bytes.writeUInt32LE(8000, 28)
  bytes.writeUInt16LE(1, 32)
  bytes.writeUInt16LE(8, 34)
  bytes.write("data", 36)
  bytes.writeUInt32LE(samples, 40)
  return bytes
}
export const PREVIEW_HTML = `<!doctype html><html><head><meta name="viewport" content="width=device-width"><style>body{margin:0;padding:24px;box-sizing:border-box;font:16px system-ui;background:var(--background,#fff);color:var(--foreground,#111)}h1{font-size:24px}button{padding:12px 18px;background:var(--primary,#333);color:var(--primary-foreground,#fff);border:0;border-radius:8px}.bar{height:48px;margin-top:16px;background:var(--accent,#eee);border:1px solid var(--border,#999)}#details{display:none;height:160px}#details.open{display:block}</style></head><body><main><h1>Themed build report</h1><p id="theme">Waiting for theme</p><button id="grow">Show details</button><div class="bar"></div><div id="details">More build details</div></main><script>const report=()=>parent.postMessage({type:'caudra:height',version:1,height:document.body.getBoundingClientRect().height},'*');addEventListener('message',event=>{const m=event.data;if(event.source!==parent||m?.type!=='caudra:theme'||m.version!==1)return;document.body.dataset.theme=m.theme;document.querySelector('#theme').textContent=m.theme+' theme';for(const [key,value] of Object.entries(m.colors))document.documentElement.style.setProperty('--'+key,value);report()});document.querySelector('#grow').onclick=()=>{document.querySelector('#details').classList.toggle('open');report()};new ResizeObserver(report).observe(document.body);</script></body></html>`
export const MEDIA_HTML = `<!doctype html><html><head><meta name="viewport" content="width=device-width"><style>body{margin:0;padding:24px;font:16px system-ui;background:#f1f5f9;color:#172c3c}h1{font-size:24px}.bars{display:flex;align-items:end;gap:12px;height:120px;margin:24px 0}.bars div{flex:1;background:#277568;border-radius:8px 8px 0 0}button{padding:12px 18px;border:0;border-radius:8px;background:#173f39;color:white}body[data-theme=dark]{background:#152c28;color:#e6f3ed}</style></head><body><h1>Build activity</h1><p id="status">Loading</p><div class="bars"><div style="height:45%"></div><div style="height:80%"></div><div style="height:60%"></div><div style="height:100%"></div></div><button id="increment">Add build</button><span id="count">4 builds</span><script>document.getElementById('status').textContent='Script ran';try{parent.localStorage.getItem('caudra-device-token');document.body.dataset.storage='exposed'}catch{document.body.dataset.storage='blocked'}let count=4;document.getElementById('increment').onclick=()=>document.getElementById('count').textContent=(++count)+' builds';addEventListener('message',event=>{if(event.data.type==='caudra:theme')document.body.dataset.theme=event.data.theme})</script></body></html>`
export const W8B_PROMPT = "Show the chart images and the fullscreen report."
export const W8B_REPLY = "The chart images and the report are ready."
export const W8B_HTML = `<!doctype html><html><body style="margin:0;font:16px system-ui"><h1 id="report">Fullscreen report</h1></body></html>`
const W8B_MARKDOWN = `${W8B_REPLY}\n\nHere is ![Session chart](assets/session%20chart.png) from this directory, ![Parent chart](../parent.png) from the repository root, and ![Remote chart](https://external.invalid/chart.png) from the web.`
export const W8D_PROMPT = "Write the two files for the changed files check."
export const W8D_REPLY = "Both changed files are written."
export const W8D_FILES = { "w8d/notes/first.md": "# First\n\nWritten by the scripted turn.\n", "w8d/second.ts": "export const second = 2\n" }
export const W8D_SHELL_PROMPT = "Run the shell command for the may-miss check."
export const W8D_SHELL_REPLY = "The shell command ran."
export const DRAFT_PROMPT = "Write the shell command a part at a time."
export const DRAFT_REPLY = "The command written a part at a time ran."
export const DRAFT_COMMAND = 'echo "alpha" && echo "beta gamma"'
export const THINK_PROMPT = "Think it through before reading the fixture."
export const THINK_REPLY = "The thought ended before this reply."
/** More paragraphs than an open thought's window shows, so it has an end to keep in view. */
export const THINK_LINES = 40
export const THINK_TEXT = Array.from({ length: THINK_LINES }, (_, line) => `Step ${line + 1} of weighing the fixture.`).join("\n\n")
/** Where the model splits `DRAFT_COMMAND`'s arguments as it streams them: the
 * first two parts end on the `\` of an escaped quote, the fourth starts with one. */
const DRAFT_CUTS = [18, 25, 35, 45]
const DRAFT_ARGUMENTS = JSON.stringify({ command: DRAFT_COMMAND })
const DRAFT_PARTS = [0, ...DRAFT_CUTS].map((from, at) => DRAFT_ARGUMENTS.slice(from, DRAFT_CUTS[at]))
export const TODOS_PROMPT = "Keep a todo list for the browser todo check."
export const TODOS_REPLY = "The todo list for the browser check is written."
export const TODO_ITEMS = [
  { content: "Read the parser", status: "completed", priority: "high" },
  { content: "Fix the bug", status: "in_progress", priority: "high" },
  { content: "Run the tests", status: "pending", priority: "medium" },
] as const
const TODOS_ARGUMENTS = JSON.stringify({ todos: TODO_ITEMS })
/** Where the model pauses while it writes the list: after its first item. */
const TODOS_CUT = TODOS_ARGUMENTS.indexOf("}") + 1
export const TODOS_NEXT_PROMPT = "Go on past the todo list."
export const TODOS_NEXT_REPLY = "The work past the todo list goes on."
export const TODOS_PARENT_PROMPT = "Start a child that keeps its own todo list."
export const TODOS_PARENT_REPLY = "The child kept its own todo list."
export const TODOS_CHILD_PROMPT = "Write the child's todo list for the browser todo check."
export const TODOS_CHILD_LABEL = "Plan the fix"
const TODOS_CHILD_REPLY = "The child's todo list is written."
/** A turn that writes a long todo list, then waits for a release, for the sidebar's plan line. */
export const TODOS_LONG_PROMPT = "Keep a long todo list for the sidebar's plan line."
export const TODOS_LONG_REPLY = "The long todo list is written."
export const TODOS_LONG_STEPS = 24
export const TODOS_LONG_FOCUS = 12
const TODOS_LONG_ITEMS = Array.from({ length: TODOS_LONG_STEPS }, (_, index) => ({
  content: `Long step ${index + 1}`,
  status: index < TODOS_LONG_FOCUS ? "completed" : index === TODOS_LONG_FOCUS ? "in_progress" : "pending",
  priority: "medium",
}))
export const TODOS_CHILD_ITEMS = [
  { content: "Find the callers", status: "in_progress", priority: "high" },
  { content: "Map the callees", status: "pending", priority: "medium" },
] as const
/** What the card shows of the command once each of its parts arrived. */
export const DRAFT_SHOWN = ["echo ", 'echo "alpha', 'echo "alpha" && echo ', 'echo "alpha" && echo "beta gam', DRAFT_COMMAND]
export const BTW_QUESTION = "Which files did the scripted turn write?"
export const BTW_THOUGHT_TITLE = "Reading the conversation"
export const BTW_THOUGHT_BODY = "The conversation names the two files."
export const BTW_THINKING = `**${BTW_THOUGHT_TITLE}**\n\n${BTW_THOUGHT_BODY}`
export const BTW_ANSWER = "It wrote the notes file and the second module."
export const BTW_FOLLOWUP = "And which one is TypeScript?"
export const BTW_FOLLOWUP_ANSWER = "The second module is the TypeScript one."
export const BTW_HOLD = "Hold this side answer until it is stopped."
export const BTW_HOLD_TEXT = "The side answer is waiting."
export const BTW_TOOL_QUESTION = "Which line does the side fixture hold?"
export const BTW_TOOL_ANSWER = "The side fixture holds one line."
export const BTW_CATCHUP_FOCUS = "the printed shell line"
export const BTW_CATCHUP_ANSWER = "The turn printed the w8d shell line."
export const BTW_COMMAND = "summarize"
export const BTW_COMMAND_ARGUMENTS = "the side fixture"
export const BTW_COMMAND_TEMPLATE = "Summarize what the side thread found about $ARGUMENTS."
export const BTW_COMMAND_PROMPT = BTW_COMMAND_TEMPLATE.replace("$ARGUMENTS", BTW_COMMAND_ARGUMENTS)
export const BTW_COMMAND_ANSWER = "The side thread read the fixture once."
export const BTW_SUMMARY_PROMPT = "Write the message I will paste into the main conversation"
export const BTW_SUMMARY_ANSWER = "fixture.txt holds one line, so leave it as it is."
export const BTW_REFINE_PROMPT = "Write the message I will send to revise the plan"
export const BTW_REFINE_ANSWER = "Drop the second step of the plan, since the notes file already exists."
export const NODE_PROMPT = "Write the note on the linked node."
export const NODE_NOTE = "node-note.md"
export const NODE_NOTE_TEXT = "# Written on the linked node\n"
export const NODE_REPLY = "The note is written on the linked node."
export const LOOK_PROMPT = "Print the fixture with a command that only reads."
export const LOOK_REPLY = "The command printed the fixture."
export const NOTE_PROMPT = "Write a note in the current folder with the file tool."
export const NOTE_FILE = "support-note.md"
export const NOTE_TEXT = "# Support\n"
export const NOTE_REPLY = "I tried to write the support note."
export const CANCEL_PROMPT = "Read the fixture, then wait for the fenced stop."
export const CANCEL_STATUS = "The fenced turn is waiting for Stop."
export const AFTER_COMPACT_PROMPT = "Answer once the context is compacted."
export const AFTER_COMPACT_REPLY = "The compacted session still answers."
export const PLAN_QUEUE_PROMPT = "Plan the next step once the Build turn ends."
export const PLAN_QUEUE_REPLY = "The queued plan ran after the Build turn."
export const PLAN_STOP_PROMPT = "Plan the next step in place of the Build turn."
export const PLAN_STOP_REPLY = "The plan replaced the stopped Build turn."
export const BACKGROUND_PROMPT = "Start a child the browser moves to the background."
export const BACKGROUND_CHILD_PROMPT = "Keep reading until the browser lets this turn go."
export const BACKGROUND_CHILD_LABEL = "Read in the background"
export const BACKGROUND_CHILD_WAIT = "The child waits to leave its turn."
export const BACKGROUND_CHILD_DONE = "The child finished in the background."
export const BACKGROUND_REPLY = "The parent went on without the child."
export const PLAN_WAIT_PROMPT = "Start a background child the plan switch waits for."
export const PLAN_WAIT_STARTED = "The background child is running."
export const PLAN_WAIT_CHILD = "Read in the background until the browser lets this child go."
export const PLAN_WAIT_CHILD_LABEL = "Background work for Plan"
export const PLAN_WAIT_CHILD_WAIT = "The background child waits for release."
export const PLAN_WAIT_CHILD_DONE = "The background child finished its reading."
export const PLAN_WAIT_QUEUE_PROMPT = "Plan once the background child reports."
export const PLAN_WAIT_QUEUE_REPLY = "The plan ran after the background report."
export const PLAN_WAIT_STOP_PROMPT = "Plan in place of the background child."
export const PLAN_WAIT_STOP_REPLY = "The plan ran once the background child stopped."
export const PLAN_WAIT_FREED_PROMPT = "Plan once the browser stops the background child."
export const PLAN_WAIT_FREED_REPLY = "The freed plan ran without the background child."
export const PLAN_READY_PROMPT = "Write the plan for the browser's Plan complete check."
export const PLAN_READY_REPLY = "The plan is written and waits for the browser."
/** The plan the session writes, which the run that implements it opens with. */
export const PLAN_READY_STEPS = "Carry out the browser's written plan."
export const PLAN_READY_DONE = "The written plan is carried out."
export const TASK_QUEUE_PROMPT = "Start a background child whose guidance waits."
export const TASK_QUEUE_STARTED = "The guided child is running."
export const TASK_QUEUE_CHILD = "Read slowly so guidance waits for this child."
export const TASK_QUEUE_CHILD_LABEL = "Slow reader"
export const TASK_QUEUE_CHILD_WAIT = "The slow reader waits for release."
export const TASK_QUEUE_CHILD_DONE = "The slow reader finished."
export const TASK_QUEUE_AGENT_PROMPT = "Guide the slow reader from the agent."
export const TASK_QUEUE_AGENT_GUIDANCE = "Also check the fixture's last line."
export const TASK_QUEUE_AGENT_REPLY = "The slow reader has the agent's guidance."
/** Where a spec posts `{ [slot]: value }`, which tool arguments then carry in place of `slot`; null clears it. */
export const SLOTS_PATH = "/slots"
export const TASK_ID_SLOT = "{{taskId}}"
export const COMPUTER_SLOT = "{{computer}}"
export const COMPUTER_PROMPT = "Create a computer, greet from its terminal, then show me the terminal."
export const COMPUTER_GREETING = "hello-from-the-agent"
/** What the agent types into its terminal. A line of `echo` runs unasked, as it does in `shell`, so this asks. */
export const COMPUTER_TYPED = `printf ${COMPUTER_GREETING}`
export const COMPUTER_REPLY = "The computer's terminal is open beside the chat."
export const DESKTOP_PROMPT = "Create a desktop computer and show me its desktop."
export const DESKTOP_REPLY = "The computer's desktop is open beside the chat."
export const DESKTOP_CLICK_PROMPT = "Click the computer's desktop."
export const DESKTOP_CLICK_REPLY = "The click is done."
/** Where the agent clicks, in the pixels of a screenshot as large as the in-memory desktop. */
export const DESKTOP_CLICK = { x: 120, y: 80 }
export const ASK_REGION = {
  question: "Which region should the deploy use?",
  header: "Region",
  options: [{ label: "eu", description: "Europe" }, { label: "us", description: "United States" }],
}
export const ASK_RELEASE = {
  question: "What should the release be called?",
  header: "Release",
  options: [{ label: "Aurora", description: "" }, { label: "Borealis", description: "" }],
}
export const ASK_LONG = {
  ...ASK_REGION,
  question: Array.from({ length: 60 }, (_, line) => `Deploy note ${line + 1}: the region decides where the canary runs.`).join("\n"),
  options: Array.from({ length: 12 }, (_, index) => ({ label: `region-${index + 1}`, description: "A region of its own" })),
}
export const ASK_ANSWER_PROMPT = "Ask which region to deploy to, then wait for the answer."
export const ASK_ANSWER_REPLY = "The deploy region is settled."
export const ASK_LATER_PROMPT = "Ask which region to deploy to, and carry on if it waits."
export const ASK_LATER_REPLY = "The deploy goes on while the region question waits."
export const ASK_KEYS_PROMPT = "Ask which region and which release name, one after the other."
export const WEB_ASK_NOTE_PROMPT = "From the browser, ask the region and take a note with it."
export const WEB_ASK_LATER_PROMPT = "From the browser, ask the region and go on while it waits."
export const WEB_ASK_ABOUT_PROMPT = "From the browser, ask the region and explain it on the side."
export const WEB_ASK_LONG_PROMPT = "From the browser, ask a long region question."
export const WEB_ASK_MANY_PROMPT = "From the browser, ask the region and the release name in one form."
export const WEB_ASK_REPLY = "The browser's region question is handled."
export const WEB_ASK_SIDE_QUESTION = "Why does the deploy need a region at all?"
export const WEB_ASK_SIDE_ANSWER = "Each region runs a cluster of its own."
export const WEB_ASK_SUGGEST_PROMPT = "Suggest how I should answer the question form above"
export const WEB_ASK_SUGGESTION = `\`\`\`json\n${JSON.stringify({ answers: [{ question: 1, pick: [ASK_REGION.options[1].label], why: "The users are in the United States." }] })}\n\`\`\``
export const WEB_SECRET_PROMPT = "From the browser, ask for the deploy token."
export const WEB_SECRET_REPLY = "The deploy token is saved."
export const ASK_SECRET = { name: "DEPLOY_TOKEN", label: "Deploy token", reason: "The deploy reads it to reach the canary hosts." }
export const UNSCRIPTED_REPLY = "Web smoke session"
export const SCENARIOS: Scenario[] = [{
  prompt: SMOKE_PROMPT,
  turns: [
    { thinking: "I will read the local fixture.", text: "Reading the fixture now.", tool: { name: "file_read", arguments: { filePath: "fixture.txt" } } },
    { text: SMOKE_REPLY },
  ],
},
  { prompt: DECISION_PROMPT, turns: [
    { tool: { name: "code", arguments: { code: 'await apps.list()\nreturn "configuration fixture"' } } },
    { text: DECISION_REPLY },
  ] },
  { prompt: SHELL_REVEAL_PROMPT, turns: [
    { tool: { name: "shell", arguments: { command: SHELL_REVEAL_BACKGROUND, background: true } } },
    { tool: { name: "shell", arguments: { command: `until [ -e ${SHELL_REVEAL_RELEASE} ]; do sleep 0.1; done` } } },
    { text: SHELL_REVEAL_REPLY },
  ] },
  { prompt: SHELL_VIEW_PROMPT, turns: [
    { tool: { name: "shell", arguments: { command: `sleep 1; echo ${SHELL_VIEW_FIRST}; sleep 1; echo ${SHELL_VIEW_SECOND}; until [ -e ${SHELL_VIEW_RELEASE} ]; do sleep 0.1; done`, background: true } } },
    { text: SHELL_VIEW_REPLY },
  ] },
  { prompt: SHELL_MOVE_PROMPT, turns: [
    { tool: { name: "shell", arguments: { command: `echo ${SHELL_MOVE_STARTED}; until [ -e ${SHELL_MOVE_RELEASE} ]; do sleep 0.1; done; echo ${SHELL_MOVE_DONE}` } } },
    { text: SHELL_MOVE_REPLY },
  ] },
  { prompt: SHELL_STOP_PROMPT, turns: [
    { tool: { name: "shell", arguments: { command: `echo ${SHELL_MOVE_STARTED}; while true; do sleep 0.1; done` } } },
    { text: SHELL_STOP_REPLY },
  ] },
  { prompt: ORCHESTRATION_PROMPT, turns: [
    { tool: { name: "task", arguments: { description: ORCHESTRATION_LABEL, prompt: ORCHESTRATION_CHILD, background: true, model: "scripted/scripted" } } },
    { text: "The orchestration child is running." },
  ] },
  { prompt: ORCHESTRATION_CHILD, turns: [
    { text: ORCHESTRATION_FIRST, tool: { name: "file_read", arguments: { filePath: "fixture.txt" } } },
    ...Array.from({ length: ORCHESTRATION_CHECKPOINTS }, (_, index) => ({ text: `Checkpoint ${index + 1} is saved.`, tool: { name: "file_grep", arguments: { pattern: `checkpoint-${index + 1}`, include: "fixture.txt" } } })),
    { text: ORCHESTRATION_LATEST, tool: { name: "file_read", arguments: { filePath: "fixture.txt" } } },
    { text: ORCHESTRATION_WAIT, hold: true, tool: { name: "file_read", arguments: { filePath: "fixture.txt" } } },
  ] },
  { prompt: ORCHESTRATION_GUIDE, turns: [
    { text: ORCHESTRATION_GUIDED, tool: { name: "file_read", arguments: { filePath: "fixture.txt" } } },
    { text: ORCHESTRATION_GUIDE_WAIT, hold: true, tool: { name: "file_read", arguments: { filePath: "fixture.txt" } } },
  ] },
  { prompt: ORCHESTRATION_REPLACE, turns: [
    { text: ORCHESTRATION_REPLACED, tool: { name: "file_read", arguments: { filePath: "fixture.txt" } } },
    { text: ORCHESTRATION_REPLACE_WAIT, hold: true, tool: { name: "file_read", arguments: { filePath: "fixture.txt" } } },
  ] },
  { prompt: CHILDREN_PROMPT, turns: [
    { text: CHILDREN_PLAN, tools: [childTask(CHILD_A_LABEL, CHILD_A_PROMPT), childTask(CHILD_B_LABEL, CHILD_B_PROMPT)] },
    { text: CHILDREN_REPLY },
  ] },
  { prompt: CHILD_A_PROMPT, turns: [
    { text: CHILD_A_STARTED, tool: { name: "file_read", arguments: { filePath: "fixture.txt" } } },
    { text: CHILD_A_WAIT, hold: true, tool: { name: "file_grep", arguments: { pattern: "Hello", include: "fixture.txt" } } },
    { text: "The first child finished without guidance." },
  ] },
  { prompt: CHILD_B_PROMPT, turns: [
    { text: CHILD_B_STARTED, tool: { name: "file_glob", arguments: { pattern: "*.txt" } } },
    { text: CHILD_B_WAIT, hold: true, tool: { name: "file_read", arguments: { filePath: "fixture.txt" } } },
    { text: CHILD_B_DONE },
  ] },
  { prompt: BATCH_CHILDREN_PROMPT, turns: [
    { tool: { name: "batch", arguments: { tool_calls: [
      batchedTask(childTask(BATCH_CHILD_A_LABEL, BATCH_CHILD_A_PROMPT)),
      batchedTask(childTask(BATCH_CHILD_B_LABEL, BATCH_CHILD_B_PROMPT)),
      { tool: "shell", parameters: { command: "echo batched shell" } },
    ] } } },
    { text: BATCH_CHILDREN_REPLY },
  ] },
  { prompt: TUI_CHILD_PROMPT, turns: [{ tool: childTask(TUI_CHILD_LABEL, TUI_CHILD_TASK) }, { text: TUI_PARENT_REPLY }] },
  { prompt: TUI_CHILD_TASK, turns: [
    { thinking: TUI_CHILD_THOUGHT, tool: { name: "batch", arguments: { tool_calls: TUI_CHILD_BATCH } } },
    { tool: { name: "code", arguments: { code: 'await apps.list()\nreturn "terminal child snippet"' } } },
    { text: TUI_CHILD_RUNNING, tool: { name: "shell", arguments: { command: TUI_CHILD_COMMAND } } },
    { text: TUI_CHILD_REPLY, hold: true },
  ] },
  { prompt: BOX_PROMPT, turns: [{ tool: { name: "shell", arguments: { command: BOX_COMMAND } } }, { text: BOX_REPLY }] },
  { prompt: BOX_BACKGROUND_PROMPT, turns: [{ tool: { name: "shell", arguments: { command: BOX_COMMAND, background: true } } }, { text: BOX_BACKGROUND_REPLY }] },
  { prompt: BOX_CHILD_PROMPT, turns: [{ tool: childTask(BOX_CHILD_LABEL, BOX_CHILD_TASK) }, { text: BOX_CHILD_REPLY }] },
  { prompt: BOX_CHILD_TASK, turns: [{ tool: { name: "shell", arguments: { command: BOX_COMMAND } } }, { text: BOX_CHILD_DONE }] },
  { prompt: SHELL_CHILD_PROMPT, turns: [
    { tool: childTask(SHELL_CHILD_LABEL, SHELL_CHILD_TASK) },
    { text: SHELL_CHILD_REPLY },
  ] },
  { prompt: SHELL_CHILD_TASK, turns: [
    { tool: { name: "shell", arguments: { command: `printf '%s\\n' ${SHELL_CHILD_OUTPUT}` } } },
    ...Array.from({ length: SHELL_CHILD_STEPS }, (_, step) => ({ text: `Step ${step + 1} searched the fixture.`, tool: { name: "file_grep", arguments: { pattern: `step-${step + 1}`, include: "fixture.txt" } } })),
    { text: SHELL_CHILD_DONE },
  ] },
  { prompt: BATCH_CHILD_A_PROMPT, turns: [
    { text: BATCH_CHILD_A_WAIT, hold: true, tool: { name: "file_read", arguments: { filePath: "fixture.txt" } } },
    { text: "The first batched child is done." },
  ] },
  { prompt: BATCH_CHILD_B_PROMPT, turns: [
    { tool: { name: "file_read", arguments: { filePath: "fixture.txt" } } },
    { text: BATCH_CHILD_B_DONE },
  ] },
  { prompt: CHILD_GUIDE, turns: [
    { tool: { name: "file_read", arguments: { filePath: "fixture.txt" } } },
    { text: CHILD_GUIDED_REPLY },
  ] },
  { prompt: IMAGE_PROMPT, turns: [{ text: IMAGE_REPLY }] },
  { prompt: PREVIEWS_PROMPT, turns: [
    ...Object.entries({ "preview.csv": PREVIEW_CSV, "preview.svg": PREVIEW_SVG, "preview.md": PREVIEW_MARKDOWN, "preview.wav": previewWav().toString("latin1") })
      .map(([filePath, content]) => ({ tool: { name: "file_write", arguments: { filePath, content } } })),
    { tool: { name: "code", arguments: { code: 'return await help("render")' } } },
    { tool: { name: "code", arguments: { code: `return await render.html(${JSON.stringify(PREVIEW_HTML)}, { title: "Themed build report" })` } } },
    { text: PREVIEWS_REPLY },
  ] },
  { prompt: SCROLL_VISUALS, turns: [
    { tool: { name: "code", arguments: { code: 'return await help("render")' } } },
    { tool: { name: "code", arguments: { code: scrollVisuals } } },
    { text: VISUALS_REPLY },
  ] },
  { prompt: VISUALS_PROMPT, turns: [
    { tool: { name: "code", arguments: { code: 'return await help("render")' } } },
    { tool: { name: "code", arguments: { code: visuals } } },
    { text: VISUALS_REPLY },
  ] },
  { prompt: README_PROMPT, turns: [
    { tool: { name: "file_read", arguments: { filePath: "README.md" } } },
    { text: README_REPLY },
  ] },
  { prompt: ARTIFACTS_PROMPT, turns: [
    { tool: { name: "code", arguments: { code: 'return await help("render")' } } },
    ...[1, 2].map((version) => ({ tool: { name: "code", arguments: artifactCall(version) } })),
    { text: ARTIFACTS_REPLY },
  ] },
  { prompt: APPS_PROMPT, turns: [
    { tool: { name: "code", arguments: { code: `const { name } = await apps.publish(${JSON.stringify(APPS_DRAFT)})\nreturn await apps.open(name)` } } },
    { text: APPS_REPLY },
  ] },
  { prompt: APPS_REPUBLISH_PROMPT, turns: [
    { tool: { name: "code", arguments: { code: `return await apps.publish(${JSON.stringify(APPS_DRAFT)})` } } },
    { text: APPS_REPUBLISH_REPLY },
  ] },
  { prompt: APPS_MCP_PROMPT, turns: [
    { tool: { name: "code", arguments: { code: `return await apps.publish(${JSON.stringify(APPS_MCP_DRAFT)})` } } },
    { text: APPS_MCP_REPLY },
  ] },
  { prompt: SHEET_PROMPT, turns: [
    { tool: { name: "code", arguments: { code: `const book = await sheet.create(${JSON.stringify(SHEET_BOOK)}, { sheets: ["Q1"] })\nreturn await sheet.write(book, "Q1!A1", ${JSON.stringify(SHEET_GRID)})` } } },
    { tool: setBudget({ "Q1!B2": SHEET_RAISED_RENT }) },
    { text: SHEET_REPLY },
  ] },
  { prompt: REFERENCES_PROMPT, turns: [
    { tool: { name: "code", arguments: { code: `const book = await sheet.create(${JSON.stringify(REFERENCES_BOOK)}, { sheets: ["Q1"] })\nreturn await sheet.write(book, "Q1!A1", ${JSON.stringify(REFERENCES_GRID)})` } } },
    { text: REFERENCES_REPLY },
  ] },
  { prompt: SHEET_AGENT_PROMPT, turns: [
    { tool: draftedCall(`return await ${WRITING_RENT}${String(SHEET_AGENT_RENT).slice(2)}")`, WRITING_RENT) },
    { text: SHEET_AGENT_WAIT, hold: true, tool: { name: "file_read", arguments: { filePath: "fixture.txt" } } },
    { text: SHEET_AGENT_REPLY },
  ] },
  { prompt: SHEET_BATCHES_PROMPT, turns: [
    { tool: setBudget({ "Q1!B2": SHEET_BATCH_RENT }) },
    { tool: setBudget({ "Q1!C1": SHEET_DUE, "Q1!C2": SHEET_RENT_DUE }) },
    { text: SHEET_BATCHES_REPLY },
  ] },
  { prompt: SHEET_AGAIN_PROMPT, turns: [
    { text: SHEET_AGAIN_WAIT, hold: true, tool: setBudget({ "Q1!B2": SHEET_AGAIN_RENT }) },
    { text: SHEET_AGAIN_REPLY },
  ] },
  { prompt: GRAPH_PROMPT, turns: [
    { tool: { name: "code", arguments: { code: `return await graph.schema(${JSON.stringify(GRAPH_FILE)})` } } },
    { text: GRAPH_REPLY },
  ] },
  { prompt: DRAWING_PROMPT, turns: [
    { tool: { name: "code", arguments: { code: `return await drawing.create(${JSON.stringify(DRAWING_FILE)}, { elements: ${JSON.stringify(DRAWING_FLOW)} })` } } },
    { tool: { name: "code", arguments: { code: `return await drawing.add(${JSON.stringify(DRAWING_FILE)}, ${JSON.stringify(DRAWING_MARK)})` } } },
    { text: DRAWING_REPLY },
  ] },
  { prompt: DRAWING_PHOTO_PROMPT, turns: [
    { tool: { name: "code", arguments: { code: `return await drawing.read(${JSON.stringify(DRAWING_PHOTO_FILE)})` } } },
    { text: DRAWING_PHOTO_REPLY },
  ] },
  { prompt: DRAWING_TURNS_PROMPT, turns: [
    { text: DRAWING_TURNS_WAIT, hold: true, tool: draftedDrawingCall(
      `const { count } = await drawing.read(${SHARED})\n${COLOUR_BOX}\nawait drawing.delete(${SHARED}, [${JSON.stringify(DRAWING_SHARED_GONE)}])\nreturn ${JSON.stringify(DRAWING_SEEN)} + count`
    ) },
    { text: DRAWING_TURNS_REPLY },
  ] },
  { prompt: DRAWING_STOP_PROMPT, turns: [
    { tool: draftedDrawingCall(`return ${COLOUR_BOX}`) },
    { text: DRAWING_STOP_REPLY },
  ] },
  { prompt: TUI_IMAGE_PROMPT, turns: [{ tool: { name: "view_image", arguments: { path: TUI_JPEG } } }, { text: HOLD_STATUS, hold: true }] },
  { prompt: MEDIA_PROMPT, turns: [
    viewFixture,
    { tool: { name: "code", arguments: { code: 'return await help("render")' } } },
    { tool: { name: "code", arguments: { code: `return await render.html(${JSON.stringify(MEDIA_HTML)}, { title: "Build activity" })` } } },
    { text: MEDIA_REPLY },
  ] },
  { prompt: MEDIA_CHILD_PROMPT, turns: [
    { tool: { name: "task", arguments: { description: MEDIA_CHILD_LABEL, prompt: MEDIA_CHILD_TASK, background: true, model: "scripted/scripted" } } },
    { text: MEDIA_CHILD_STARTED },
  ] },
  { prompt: MEDIA_CHILD_TASK, turns: [viewFixture, { text: `${MEDIA_CHILD_REPLY}\n\n![${MEDIA_CHILD_ALT}](${MEDIA_FIXTURE})` }] },
  { prompt: MEDIA_SIDE_QUESTION, turns: [viewFixture, { text: MEDIA_SIDE_ANSWER }] },
  { prompt: W8B_PROMPT, turns: [
    { tool: { name: "code", arguments: { code: 'return await help("render")' } } },
    { tool: { name: "code", arguments: { code: `return await render.html(${JSON.stringify(W8B_HTML)}, { title: "Fullscreen report" })` } } },
    { text: W8B_MARKDOWN },
  ] },
  { prompt: HOLD_PROMPT, turns: [{ text: HOLD_STATUS, hold: true, tool: { name: "file_read", arguments: { filePath: "fixture.txt" } } }, { text: HOLD_DONE }] },
  { prompt: STREAM_PROMPT, turns: [{ thinking: STREAM_THOUGHT, parts: STREAM_PARTS }] },
  { prompt: STEER_PROMPT, turns: [{ text: STEER_REPLY }] },
  { prompt: QUEUE_PROMPT, turns: [{ text: QUEUE_REPLY }] },
  { prompt: QUEUE_SECOND_PROMPT, turns: [{ text: QUEUE_SECOND_REPLY }] },
  { prompt: REPLACE_PROMPT, turns: [{ text: REPLACE_REPLY }] },
  { prompt: MENTION_PROMPT, turns: [{ text: MENTION_REPLY }] },
  { prompt: RETRY_PROMPT, turns: [{ text: RETRY_FIRST_REPLY }] },
  { prompt: CITE_PROMPT, turns: [{ text: CITE_REPLY }] },
  { prompt: CITE_FOLLOWUP, turns: [{ text: CITE_FOLLOWUP_REPLY }] },
  { prompt: TIMELINE_PROMPT, turns: [
    { thinking: "I will write a fixture, patch it, read it, search it, and check the result.", tool: { name: "file_write", arguments: { filePath: "timeline.ts", content: "export const answer = 41\n" } } },
    { tool: { name: "file_edit", arguments: { filePath: "timeline.ts", oldString: "answer = 41", newString: "answer = 42" } } },
    { tool: { name: "file_read", arguments: { filePath: "timeline.ts" } } },
    { tool: { name: "file_grep", arguments: { pattern: "answer", include: "timeline.ts" } } },
    { tool: { name: "shell", arguments: { command: "sh <<'SH'\nprintf 'timeline shell output\\n'; printf 'timeline diagnostic\\n' >&2\nSH" } } },
    { tool: { name: "todo_write", arguments: { todos: [{ content: "Verify the structured timeline", status: "completed", priority: "high" }] } } },
    { tool: { name: "task", arguments: { description: "Check timeline child", prompt: CHILD_PROMPT, background: false, model: "scripted/scripted" } } },
    { text: TIMELINE_REPLY },
  ] },
  { prompt: W8D_PROMPT, turns: [
    ...Object.entries(W8D_FILES).map(([filePath, content]) => ({ tool: { name: "file_write", arguments: { filePath, content } } })),
    { tool: { name: "shell", arguments: { command: "printf 'w8d mixed turn\\n'" } } },
    { text: W8D_REPLY },
  ] },
  { prompt: W8D_SHELL_PROMPT, turns: [{ tool: { name: "shell", arguments: { command: "printf 'w8d shell\\n'" } } }, { text: W8D_SHELL_REPLY }] },
  { prompt: DRAFT_PROMPT, turns: [{ tool: { name: "shell", parts: DRAFT_PARTS } }, { text: DRAFT_REPLY }] },
  { prompt: PREFILL_PROMPT, turns: [{ prefill: PREFILL_REQUESTS[0], tool: { name: "file_read", arguments: { filePath: "fixture.txt" } } }, { prefill: PREFILL_REQUESTS[1], text: PREFILL_REPLY }] },
  { prompt: WAIT_PROMPT, turns: [{ silent: true, text: WAIT_REPLY }] },
  { prompt: WAIT_CHILD_PROMPT, turns: [{ tool: childTask(WAIT_CHILD_LABEL, WAIT_PROMPT) }, { text: WAIT_CHILD_REPLY }] },
  { prompt: OVERLOADED_PROMPT, turns: [{ text: OVERLOADED_REPLY }] },
  { prompt: STALL_PROMPT, turns: [{ tool: childTask(STALL_CHILD_LABEL, STALL_CHILD_PROMPT) }, { text: STALL_REPLY }] },
  { prompt: STALL_CHILD_PROMPT, turns: [{ text: STALL_CHILD_REPLY }] },
  { prompt: THINK_PROMPT, turns: [{ thinking: THINK_TEXT, hold: true, tool: { name: "file_read", arguments: { filePath: "fixture.txt" } } }, { text: THINK_REPLY }] },
  { prompt: TODOS_PROMPT, turns: [{ tool: { name: "todo_write", parts: [TODOS_ARGUMENTS.slice(0, TODOS_CUT), TODOS_ARGUMENTS.slice(TODOS_CUT)] } }, { text: TODOS_REPLY }] },
  { prompt: TODOS_NEXT_PROMPT, turns: [{ text: TODOS_NEXT_REPLY }] },
  { prompt: TODOS_LONG_PROMPT, turns: [{ tool: { name: "todo_write", arguments: { todos: TODOS_LONG_ITEMS } } }, { text: TODOS_LONG_REPLY, hold: true }] },
  { prompt: TODOS_PARENT_PROMPT, turns: [{ tool: childTask(TODOS_CHILD_LABEL, TODOS_CHILD_PROMPT) }, { text: TODOS_PARENT_REPLY }] },
  { prompt: TODOS_CHILD_PROMPT, turns: [{ tool: { name: "todo_write", arguments: { todos: TODOS_CHILD_ITEMS } } }, { text: TODOS_CHILD_REPLY }] },
  { prompt: BTW_QUESTION, turns: [{ thinking: BTW_THINKING, text: BTW_ANSWER }] },
  { prompt: BTW_FOLLOWUP, turns: [{ text: BTW_FOLLOWUP_ANSWER }] },
  { prompt: BTW_HOLD, turns: [{ text: BTW_HOLD_TEXT, hold: true }] },
  { prompt: BTW_TOOL_QUESTION, turns: [{ tool: { name: "file_read", arguments: { filePath: "fixture.txt" } } }, { text: BTW_TOOL_ANSWER }] },
  { prompt: BTW_CATCHUP_FOCUS, turns: [{ text: BTW_CATCHUP_ANSWER }] },
  { prompt: BTW_COMMAND_PROMPT, turns: [{ text: BTW_COMMAND_ANSWER }] },
  { prompt: BTW_SUMMARY_PROMPT, turns: [{ text: BTW_SUMMARY_ANSWER }] },
  { prompt: BTW_REFINE_PROMPT, turns: [{ text: BTW_REFINE_ANSWER }] },
  { prompt: NODE_PROMPT, turns: [{ tool: { name: "shell", arguments: { command: `printf '%s\\n' '${NODE_NOTE_TEXT.trim()}' > ${NODE_NOTE}` } } }, { text: NODE_REPLY }] },
  // Without a flag, Caudra refuses `cat` anywhere and names `file_read` instead.
  { prompt: LOOK_PROMPT, turns: [{ tool: { name: "shell", arguments: { command: "cat -n fixture.txt" } } }, { text: LOOK_REPLY }] },
  { prompt: NOTE_PROMPT, turns: [{ tool: { name: "file_write", arguments: { filePath: NOTE_FILE, content: NOTE_TEXT } } }, { text: NOTE_REPLY }] },
  { prompt: CANCEL_PROMPT, turns: [{ tool: { name: "file_read", arguments: { filePath: "fixture.txt" } } }, { text: CANCEL_STATUS, hold: true }] },
  { prompt: AFTER_COMPACT_PROMPT, turns: [{ text: AFTER_COMPACT_REPLY }] },
  { prompt: PLAN_QUEUE_PROMPT, turns: [{ text: PLAN_QUEUE_REPLY }] },
  { prompt: PLAN_STOP_PROMPT, turns: [{ text: PLAN_STOP_REPLY }] },
  { prompt: BACKGROUND_PROMPT, turns: [{ tool: childTask(BACKGROUND_CHILD_LABEL, BACKGROUND_CHILD_PROMPT) }, { text: BACKGROUND_REPLY }] },
  { prompt: BACKGROUND_CHILD_PROMPT, turns: [
    { text: BACKGROUND_CHILD_WAIT, hold: true, tool: { name: "file_read", arguments: { filePath: "fixture.txt" } } },
    { text: BACKGROUND_CHILD_DONE },
  ] },
  { prompt: PLAN_WAIT_PROMPT, turns: [
    { tool: { name: "task", arguments: { description: PLAN_WAIT_CHILD_LABEL, prompt: PLAN_WAIT_CHILD, background: true, model: "scripted/scripted" } } },
    { text: PLAN_WAIT_STARTED },
  ] },
  { prompt: PLAN_WAIT_CHILD, turns: [
    { text: PLAN_WAIT_CHILD_WAIT, hold: true, tool: { name: "file_read", arguments: { filePath: "fixture.txt" } } },
    { text: PLAN_WAIT_CHILD_DONE },
  ] },
  { prompt: PLAN_WAIT_QUEUE_PROMPT, turns: [{ text: PLAN_WAIT_QUEUE_REPLY }] },
  { prompt: PLAN_WAIT_STOP_PROMPT, turns: [{ text: PLAN_WAIT_STOP_REPLY }] },
  { prompt: PLAN_WAIT_FREED_PROMPT, turns: [{ text: PLAN_WAIT_FREED_REPLY }] },
  { prompt: PLAN_READY_PROMPT, turns: [{ tool: { name: "plan", arguments: { action: "write", content: PLAN_READY_STEPS } } }, { text: PLAN_READY_REPLY }] },
  { prompt: PLAN_READY_STEPS, turns: [{ text: PLAN_READY_DONE }] },
  { prompt: TASK_QUEUE_PROMPT, turns: [
    { tool: { name: "task", arguments: { description: TASK_QUEUE_CHILD_LABEL, prompt: TASK_QUEUE_CHILD, background: true, model: "scripted/scripted" } } },
    { text: TASK_QUEUE_STARTED },
  ] },
  { prompt: TASK_QUEUE_CHILD, turns: [
    { text: TASK_QUEUE_CHILD_WAIT, hold: true, tool: { name: "file_read", arguments: { filePath: "fixture.txt" } } },
    { text: TASK_QUEUE_CHILD_DONE },
  ] },
  { prompt: TASK_QUEUE_AGENT_PROMPT, turns: [
    { tool: { name: "task_control", arguments: { action: "guide", task_id: TASK_ID_SLOT, message: TASK_QUEUE_AGENT_GUIDANCE } } },
    { text: TASK_QUEUE_AGENT_REPLY },
  ] },
  { prompt: COMPUTER_PROMPT, turns: [
    { tool: { name: "code", arguments: { code: `await computer.create("${COMPUTER_SLOT}", "desktop-ubuntu")\nconst { terminal } = await computer.terminal("${COMPUTER_SLOT}")\nawait computer.send(terminal, "${COMPUTER_TYPED}\\r")\nreturn await computer.open("${COMPUTER_SLOT}", { terminal })` } } },
    { text: COMPUTER_REPLY },
  ] },
  { prompt: DESKTOP_PROMPT, turns: [
    { tool: { name: "code", arguments: { code: `await computer.create("${COMPUTER_SLOT}", "desktop-ubuntu")\nreturn await computer.open("${COMPUTER_SLOT}", { view: "desktop" })` } } },
    { text: DESKTOP_REPLY },
  ] },
  { prompt: DESKTOP_CLICK_PROMPT, turns: [
    { tool: { name: "code", arguments: { code: `const { screenshot_id } = await computer.screenshot("${COMPUTER_SLOT}")\nreturn await computer.click("${COMPUTER_SLOT}", screenshot_id, ${DESKTOP_CLICK.x}, ${DESKTOP_CLICK.y})` } } },
    { text: DESKTOP_CLICK_REPLY },
  ] },
  { prompt: ASK_ANSWER_PROMPT, turns: [{ tool: { name: "question", arguments: { questions: [ASK_REGION] } } }, { text: ASK_ANSWER_REPLY }] },
  { prompt: ASK_LATER_PROMPT, turns: [
    { tool: { name: "question", arguments: { questions: [ASK_REGION] } } },
    { tool: { name: "question", arguments: { questions: [ASK_RELEASE], background: true } } },
    { text: ASK_LATER_REPLY },
  ] },
  { prompt: ASK_KEYS_PROMPT, turns: [
    { tool: { name: "question", arguments: { questions: [ASK_REGION] } } },
    { tool: { name: "question", arguments: { questions: [ASK_RELEASE] } } },
    { text: ASK_LATER_REPLY },
  ] },
  ...[WEB_ASK_NOTE_PROMPT, WEB_ASK_LATER_PROMPT, WEB_ASK_ABOUT_PROMPT].map((prompt) => ({
    prompt,
    turns: [{ tool: { name: "question", arguments: { questions: [ASK_REGION] } } }, { text: WEB_ASK_REPLY }],
  })),
  { prompt: WEB_ASK_LONG_PROMPT, turns: [{ tool: { name: "question", arguments: { questions: [ASK_LONG] } } }, { text: WEB_ASK_REPLY }] },
  { prompt: WEB_ASK_MANY_PROMPT, turns: [{ tool: { name: "question", arguments: { questions: [ASK_REGION, ASK_RELEASE] } } }, { text: WEB_ASK_REPLY }] },
  { prompt: WEB_ASK_SIDE_QUESTION, turns: [{ text: WEB_ASK_SIDE_ANSWER }] },
  { prompt: WEB_ASK_SUGGEST_PROMPT, turns: [{ text: WEB_ASK_SUGGESTION }] },
  { prompt: WEB_SECRET_PROMPT, turns: [{ tool: { name: "request_secret", arguments: ASK_SECRET } }, { text: WEB_SECRET_REPLY }] },
  { prompt: CHILD_PROMPT, turns: [{ text: "The timeline child result is verified." }] },
  { prompt: LONG_PROMPT, turns: [{ text: LONG_REPLY }] },
  { prompt: MOBILE_PROMPT, turns: [
    { tool: { name: "file_read", arguments: { filePath: "wide.ts" } } },
    { tool: { name: "file_edit", arguments: { filePath: "wide.ts", oldString: "end\"", newString: "edited\"" } } },
    { tool: { name: "view_image", arguments: { path: "mobile-fixture.png" } } },
    { tool: { name: "shell", arguments: { command: `printf '%s\\n' '${"wide-shell-output-".repeat(20)}'` } } },
    { text: MOBILE_REPLY },
  ] },
]

interface Message { role: string; content?: string | { text?: string; type?: string; image_url?: { url: string } }[]; tool_calls?: unknown[] }
interface CompletionRequest { model: string; stream?: boolean; messages: Message[]; tools?: unknown[] }

function text(message: Message) {
  return typeof message.content === "string" ? message.content : message.content?.map((part) => part.text ?? "").join("") ?? ""
}

/** Whether `message` asks `prompt`, in any letter case, since a phone keyboard may recase a word it autocorrects. */
function asks(message: Message, prompt: string) {
  return text(message).toLowerCase().includes(prompt.toLowerCase())
}

export function scriptedModel(record: (entry: unknown) => void) {
  const held = new Set<() => void>()
  const retried = new Set<string>()
  let refused = false
  const slots = new Map<string, string>()
  let requests = 0
  return Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    idleTimeout: 0,
    async fetch(request) {
      const url = new URL(request.url)
      if (url.pathname === "/release" && request.method === "POST") {
        const count = held.size
        for (const release of held) release()
        held.clear()
        return Response.json({ released: true, count })
      }
      if (url.pathname === SLOTS_PATH && request.method === "POST") {
        for (const [slot, value] of Object.entries(await request.json() as Record<string, string | null>)) {
          if (value === null) slots.delete(slot)
          else slots.set(slot, JSON.stringify(value).slice(1, -1))
        }
        return Response.json({ slots: slots.size })
      }
      if (url.pathname.endsWith("/models")) return Response.json({ data: [{ id: "scripted", object: "model" }] })
      if (url.pathname === "/v1/decisions" && request.method === "POST") {
        const { model, questions } = await request.json() as { model: string; questions: { name: string; type: string; choices?: { value: string }[] }[] }
        const answers = questions.map(({ name, type, choices }) => choices ? {
          name, type, choice: "caudra-docs", confidence: 1,
          probabilities: choices.map(({ value }) => ({ value, probability: Number(value === "caudra-docs") })),
        } : { name, type, probability: 1 })
        return Response.json({ model, answers, usage: { input_tokens: 10, output_tokens: 1 } })
      }
      if (!url.pathname.endsWith("/chat/completions") || request.method !== "POST") return new Response("Not found", { status: 404 })
      const body = await request.json() as CompletionRequest
      const promptIndex = body.messages.findLastIndex((message) => message.role === "user" && SCENARIOS.some((scenario) => asks(message, scenario.prompt)))
      const scenario = SCENARIOS.find((scenario) => promptIndex >= 0 && asks(body.messages[promptIndex], scenario.prompt))
      const completedTools = body.messages.slice(promptIndex + 1).filter((message) => message.role === "tool").length
      let turn = body.tools?.length && scenario ? scenario.turns[Math.min(completedTools, scenario.turns.length - 1)] : { text: UNSCRIPTED_REPLY }
      if (!body.tools?.length && body.messages.some(message => message.role === "system" && text(message).startsWith("You write the title and description of a change request"))) {
        turn = { text: JSON.stringify(CHANGE_REQUEST_COMPOSED) }
      }
      // The background learner quotes what it reads, and would take a release meant for the chat.
      if (turn.silent && body.messages.some(message => text(message).startsWith("You are Caudra's learner"))) {
        turn = { text: UNSCRIPTED_REPLY }
      }
      if (body.stream && body.tools?.length && scenario?.prompt === RETRY_PROMPT) {
        const prompt = text(body.messages[promptIndex])
        turn = { text: retried.has(prompt) ? RETRY_NEXT_REPLY : RETRY_FIRST_REPLY }
        retried.add(prompt)
      }
      record({
        path: url.pathname,
        promptIndex,
        completedTools,
        turn,
        streamed: body.stream,
        userMessages: body.messages.filter((message) => message.role === "user"),
        toolResults: body.messages.filter((message) => message.role === "tool").map(text),
      })
      if (!body.stream) return Response.json({ id: "scripted", object: "chat.completion", model: "scripted", choices: [{ index: 0, message: { role: "assistant", content: turn.text ?? "" }, finish_reason: "stop" }], usage: { prompt_tokens: 100, completion_tokens: 20, total_tokens: 120 } })
      if (body.tools?.length && scenario?.prompt === OVERLOADED_PROMPT) {
        refused = !refused
        if (refused) return Response.json({ error: { message: "The scripted provider is full." } }, OVERLOADED)
      }
      if (scenario?.prompt === STALL_CHILD_PROMPT && body.model === "scripted") {
        return Response.json({ error: { message: "The scripted provider is out." } }, OUT)
      }
      const released = () => new Promise<void>((resolve) => {
        const release = () => { held.delete(release); request.signal.removeEventListener("abort", release); resolve() }
        held.add(release)
        request.signal.addEventListener("abort", release, { once: true })
      })
      if (turn.silent) await released()
      const encoder = new TextEncoder()
      const stream = new ReadableStream<Uint8Array>({
        async start(controller) {
          const send = (delta: unknown, finish_reason: string | null = null) => controller.enqueue(encoder.encode(`data: ${JSON.stringify({ id: "scripted", object: "chat.completion.chunk", model: "scripted", choices: [{ index: 0, delta, finish_reason }] })}\n\n`))
          send({ role: "assistant" })
          if (turn.silent) await released()
          for (const prompt_progress of turn.prefill ?? []) {
            controller.enqueue(encoder.encode(`data: ${JSON.stringify({ id: "scripted", object: "chat.completion.chunk", model: "scripted", choices: [], prompt_progress })}\n\n`))
            await released()
          }
          if (Array.isArray(turn.thinking)) {
            for (const part of turn.thinking) {
              send({ reasoning_content: part })
              await released()
            }
          } else if (turn.thinking) send({ reasoning_content: turn.thinking })
          for (const [index, part] of (turn.parts ?? [turn.text ?? ""]).entries()) {
            if (index > 0) await released()
            for (const content of part.match(/\s+|\S+\s*/g) ?? []) send({ content })
          }
          if (turn.hold) await released()
          const calls = turn.tools ?? (turn.tool ? [turn.tool] : [])
          const order = ++requests
          for (const [index, call] of calls.entries()) {
            send({ tool_calls: [{ index, id: `fixture-${order}-${index}`, type: "function", function: { name: call.name, arguments: "" } }] })
            if ("parts" in call) {
              for (const [at, part] of call.parts.entries()) {
                if (at > 0) await released()
                send({ tool_calls: [{ index, function: { arguments: part } }] })
              }
              continue
            }
            const args = [...slots].reduce((filled, [slot, value]) => filled.replaceAll(slot, value), JSON.stringify(call.arguments))
            const middle = Math.floor(args.length / 2)
            for (const part of [args.slice(0, middle), args.slice(middle)]) send({ tool_calls: [{ index, function: { arguments: part } }] })
          }
          send({}, calls.length > 0 ? "tool_calls" : "stop")
          controller.enqueue(encoder.encode("data: [DONE]\n\n"))
          controller.close()
        },
      })
      return new Response(stream, { headers: { "Content-Type": "text/event-stream" } })
    },
  })
}
