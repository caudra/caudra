const settled = await Promise.allSettled([issues.get(1), issues.get(404), files.read("notes.md")]);
return settled.map((outcome) =>
  outcome.status === "fulfilled" ? "ok" : (outcome.reason as HostError).code,
);
