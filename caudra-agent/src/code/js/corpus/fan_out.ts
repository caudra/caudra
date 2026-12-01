const found = await Promise.all([1, 2, 3, 4, 5].map((id) => issues.get(id)));
return found.filter((issue) => issue.open).map((issue) => issue.id);
