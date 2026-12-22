// Fixture: Tool discovery demo. Generated phase executors supply narrowed unions, transcript, and constraints.
function ChooseDiscoverToolsQuery(user_message: string) -> SystemDiscoverToolsSessionPlan {
  client: DefaultClient()
  prompt: `
    Find tools that can help with: ${user_message}
  `
}

function DefaultClient() -> ai.Client {
  ai.clients.Retry.new(
    inner = openai.OpenRouterClient.new(
      model = env.BAML_TEST_MODEL.get() ?? "openai/gpt-4o-mini",
      api_key = env.OPENROUTER_API_KEY,
    ),
    max_attempts = 3,
  )
}
