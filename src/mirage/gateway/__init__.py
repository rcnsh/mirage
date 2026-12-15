"""Gateway mode: a local Anthropic Messages API gateway that serves an armed session the fake web.

`messages` reads and writes the Messages API's streamed form, `webtools` swaps the server web
tools for mirage's clones and runs the loop, and `app` is the HTTP server that passes everything
else through to the upstream API.
"""
