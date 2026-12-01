let attempt = load<number>("attempt") ?? 0;
for (;;) {
  attempt += 1;
  store("attempt", attempt);
  const status = await jobs.status("build", attempt);
  if (status.done) return attempt;
}
