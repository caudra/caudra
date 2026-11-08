export const meta = {
    name: "research-desk",
    description: "Answer research requests from other sessions with deep-research",
    triggers: [
        { kind: "message_received", audiences: ["direct"], consume: true },
        { kind: "workflow_finished", workflows: ["deep-research"] },
    ],
    workflows: ["deep-research"],
    messaging: { reply: true, send: ["*"] },
};
const requests: Record<string, { to: string; message: string }> = state.requests ?? {};
if (event.trigger === "message_received") {
    if (event.sender === null || !event.text.startsWith("research:")) release("not a research request");
    const run = await start_workflow("deep-research", { query: event.text.slice(9) });
    requests[run.run_id] = { to: event.sender, message: event.message_id };
    try {
        await reply(`Started ${run.name}. The report follows when it finishes.`);
    } catch (error) {
        await log(`Could not acknowledge the request: ${(error as AutomationError).message}`);
    }
} else if (event.run_id in requests) {
    const request = requests[event.run_id];
    delete requests[event.run_id];
    await send(request.to, `Report from ${event.name} (${event.status})\n\n${event.report}`, { reply_to: request.message });
}
state.requests = requests;
