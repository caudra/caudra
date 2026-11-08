export const meta = {
    name: "goal-chain",
    description: "Pursue a list of goals in order, starting with the first when armed",
    triggers: [{ kind: "armed" }, { kind: "goal_finished" }],
    args: {
        goals: { type: "list", min: 1, description: "Goal conditions, in order" },
        continuation_limit: { type: "int", default_value: 24, min: 1, max: 100 },
    },
};
const finished: string[] = state.done ?? [];
if (event.trigger === "goal_finished" && event.condition === state.current) {
    state.current = null;
    if (event.verdict !== "met") {
        await notify(`goal-chain stopped: verdict ${event.verdict}`);
        return;
    }
    finished.push(event.condition);
    state.done = finished;
} else if (event.session.goal !== null) {
    skip("another goal is active");
}
const next = args.goals.find((goal) => !finished.includes(goal));
if (next === undefined) {
    await notify(`goal-chain: all ${args.goals.length} goals are met`);
    return;
}
state.current = (await set_goal(next, { continuation_limit: args.continuation_limit })).condition;
