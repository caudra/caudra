export const meta = {
    name: "spend-guard",
    description: "Pause automations once this session has spent $20",
    triggers: [{ kind: "idle" }],
    arm: "always",
};
if ((event.session.cost ?? 0) > 20) {
    await pause_automations("spend-guard: this session passed $20");
    await notify("Automations paused: this session has spent over $20.");
}
