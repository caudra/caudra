export const meta = {
    name: "commission-watch",
    description: "Hand a completed commission back to the model and tell the user about the rest",
    triggers: [{ kind: "commission_finished" }],
};
const assignee = event.assignee ?? "an agent";
if (event.state === "completed") {
    await message(`Commission ${event.commission} from ${assignee} completed. Check its result before relying on it.`, { attach: event });
} else {
    await notify(`Commission ${event.commission} for ${assignee} ended as ${event.state}`);
}
