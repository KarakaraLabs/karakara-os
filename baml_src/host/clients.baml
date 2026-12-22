// Host compaction LLM client. Production routing replaces it with the host-configured client.
function HostCompactionClient() -> ai.Client {
  openai.OpenRouterClient.new(
    model = env.BAML_TEST_MODEL.get() ?? "openai/gpt-4o-mini",
    api_key = env.OPENROUTER_API_KEY,
  )
}
