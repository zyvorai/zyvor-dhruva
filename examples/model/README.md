# Model programs

`dhruva summarize --ai` asks a model through a program you name. The program
reads one JSON object, `{"instructions": ..., "context": ...}`, on standard
input and writes the answer on standard output. These two need Python 3 and
nothing else. Read them before use, as you would any program.

The program gets `PATH`, `HOME` and variables starting `ZYVOR_DHRUVA_MODEL_`,
and no others, so proxy variables do not reach it. It is stopped after 120
seconds.

## A local Ollama server

```sh
ollama pull llama3.2
dhruva summarize --ai --model-command "$PWD/examples/model/ollama.py" \
  --app shop --repo https://example.com/shop.git
```

`ZYVOR_DHRUVA_MODEL_NAME` chooses another model, and `ZYVOR_DHRUVA_MODEL_URL`
another address than `http://127.0.0.1:11434/api/chat`.

## The Anthropic API

This sends the plan's names to Anthropic and is billed to your account.

```sh
# Type the key at the prompt, so that it is in no history or process list.
read -rs ZYVOR_DHRUVA_MODEL_KEY && export ZYVOR_DHRUVA_MODEL_KEY
dhruva summarize --ai --model-command "$PWD/examples/model/anthropic.py" \
  --app shop --repo https://example.com/shop.git
```

The model is `claude-opus-5-6` unless `ZYVOR_DHRUVA_MODEL_NAME` names another.
The request asks for server-side fallback, a beta, so that a declined request is
tried on another model. A model that does not take `output_config.effort` or
`fallbacks` needs those lines removed. Some models are not available under zero
data retention.

API references: [Messages](https://platform.claude.com/docs/en/api/messages/create),
[Ollama chat](https://docs.ollama.com/api/chat).
