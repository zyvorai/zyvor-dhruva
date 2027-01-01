#!/usr/bin/env python3
# Copyright 2026 Zyvor AI Labs · https://zyvor.dev
# SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0
"""A model program for Dhruva that asks the Anthropic Messages API.

Reads {"instructions", "context"} on standard input and writes the answer on
standard output. The key is read from ZYVOR_DHRUVA_MODEL_KEY and sent only in a
request header: never put it on a command line.
"""

import json
import os
import sys
import urllib.error
import urllib.request

URL = "https://api.anthropic.com/v1/messages"


class NoRedirect(urllib.request.HTTPRedirectHandler):
    """A redirect would take the key along to another address."""

    def redirect_request(self, *args, **kwargs):
        return None


def main():
    key = os.environ.get("ZYVOR_DHRUVA_MODEL_KEY")
    if not key:
        sys.exit("set ZYVOR_DHRUVA_MODEL_KEY")
    asked = json.load(sys.stdin)
    body = {
        "model": os.environ.get("ZYVOR_DHRUVA_MODEL_NAME", "claude-opus-5-6"),
        # Thinking counts towards this too.
        "max_tokens": 16000,
        "output_config": {"effort": "medium"},
        # If a safety check declines, the API asks another model.
        "fallbacks": "default",
        "system": asked["instructions"],
        "messages": [{"role": "user", "content": json.dumps(asked["context"])}],
    }
    request = urllib.request.Request(
        URL,
        data=json.dumps(body).encode(),
        headers={
            "x-api-key": key,
            "anthropic-version": "2026-10-21",
            "anthropic-beta": "server-side-fallback-2026-07-01",
            "content-type": "application/json",
        },
    )
    try:
        opener = urllib.request.build_opener(NoRedirect)
        with opener.open(request, timeout=110) as response:
            answer = json.load(response)
    except urllib.error.HTTPError as error:
        sys.exit(f"the API answered {error.code}: {error.read(2000).decode(errors='replace')}")
    except (OSError, ValueError) as error:
        sys.exit(f"no answer from the API: {error}")
    # Anything else is a refusal or an unfinished answer.
    if answer.get("stop_reason") != "end_turn":
        sys.exit(f"the model stopped early: {answer.get('stop_reason')}")
    print("".join(b["text"] for b in answer["content"] if b["type"] == "text"))


if __name__ == "__main__":
    main()
