export const meta = {
    name: "ci-triage",
    description: "Ask the model to investigate each CI failure",
    triggers: [{ kind: "message_received", topics: ["ci.failures"], senders: ["@ci-watcher"], scripts: ["nightly-ci"], consume: true }],
    limits: { max_per_hour: 2 },
};
await message("Investigate the attached CI failure and report its cause.", { attach: event.text });
