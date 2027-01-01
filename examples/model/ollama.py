#!/usr/bin/env python3
# Copyright 2026 Zyvor AI Labs · https://zyvor.dev
# SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0
"""A model program for Dhruva that asks a local Ollama server.

Reads {"instructions", "context"} on standard input and writes the answer on
standard output. Nothing leaves this machine unless ZYVOR_DHRUVA_MODEL_URL
points elsewhere or the model is one that Ollama runs in its cloud.
"""

import json
import os
import sys
import urllib.request


def main():
    asked = json.load(sys.stdin)
    body = {
        "model": os.environ.get("ZYVOR_DHRUVA_MODEL_NAME", "llama3.2"),
        "stream": False,
        "format": "json",
        # Room for a whole plan; the server's default may cut it off.
        "options": {"num_ctx": 16384},
        "messages": [
            {"role": "system", "content": asked["instructions"]},
            {"role": "user", "content": json.dumps(asked["context"])},
        ],
    }
    url = os.environ.get("ZYVOR_DHRUVA_MODEL_URL", "http://127.0.0.1:11434/api/chat")
    request = urllib.request.Request(
        url, data=json.dumps(body).encode(), headers={"content-type": "application/json"}
    )
    try:
        with urllib.request.urlopen(request, timeout=110) as response:
            answer = json.load(response)
    except (OSError, ValueError) as error:
        sys.exit(f"no answer from Ollama at {url}: {error}")
    if answer.get("done_reason") == "length":
        sys.exit("the model stopped early: it ran out of room")
    print(answer["message"]["content"])


if __name__ == "__main__":
    main()
