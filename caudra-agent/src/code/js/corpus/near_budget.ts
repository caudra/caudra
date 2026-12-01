const titles: string[] = [];
await help();
try {
  for (let id = 1; ; id++) titles.push((await issues.get(id)).title);
} catch (error) {
  return [titles.length, (error as HostError).code];
}
