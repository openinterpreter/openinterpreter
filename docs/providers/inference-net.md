# Inference.net Provider Configuration

[Inference.net](https://inference.net/) exposes open-weight models such as
`moonshotai/kimi-k3.1-pro`, `deepseek-v4.1-flash-1017`, and `glm-5.3` over an
OpenAI-compatible Chat Completions API.

## Configuration

Add the following custom provider to your `config.toml`:

```toml
model_provider = "inference"
model = "moonshotai/kimi-k3.1-pro"

[model_providers.inference]
name = "Inference.net"
base_url = "https://api.inference.net/v1"
env_key = "INFERENCE_API_KEY"
wire_api = "chat"
```

Export your API key before launching Open Interpreter:

```bash
export INFERENCE_API_KEY="your-api-key"
```
