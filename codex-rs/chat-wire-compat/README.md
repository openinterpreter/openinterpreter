# Chat Completions compatibility

The transport, request conversion, stream translation, and fixtures originate
in the old fork at `cc09c2e27612fd23e3247d7e390d53a3a4bcb4d9`. The latest
pre-rebuild source change was `cb85aafa0a03a596733b91b047e8430c8e5b267c`, which
preserved parallel tool calls in synthetic chat streams.

This adapter takes a resolved provider and its auth implementation. It does
not choose a destination or credentials from chat input or request headers.
It uses upstream request authentication, and it does not dispatch if auth
fails or the request needs private Responses-only mechanisms. The legacy
per-request upstream hint is intentionally not carried.
