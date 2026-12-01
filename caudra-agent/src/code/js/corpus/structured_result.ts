const [issue, now] = await Promise.all([issues.get(5), clock.now()]);
return {
  issue,
  checked: new Date(now).toISOString(),
  tags: ["parser", "bug"],
  nested: { count: 2, ratio: 0.5, none: null },
};
