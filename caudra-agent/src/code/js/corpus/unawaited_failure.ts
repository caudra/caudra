issues.comment(404, "nobody waits for this");
const issue = await issues.get(2);
return issue.title;
