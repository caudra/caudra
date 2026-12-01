const issue = await issues.get(9);
for (let line = 0; line < 3000; line++) console.log(`${line}: ${issue.title} `.padEnd(100, "."));
return "printed";
