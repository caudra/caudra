try {
  return await withTimeout(1, () => net.fetch("slow:https://example.com"));
} catch (error) {
  console.log(`fell back after ${(error as HostError).code}`);
  return await net.fetch("https://mirror.example.com");
}
