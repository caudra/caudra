try {
  return await issues.get(404);
} catch (error) {
  if ((error as HostError).code !== "not_found") throw error;
  return await issues.comment(1, "issue 404 is missing");
}
