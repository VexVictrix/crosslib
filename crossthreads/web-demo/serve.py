#!/usr/bin/env python3
"""Serves this folder on 127.0.0.1. By default it sends the COOP/COEP headers that make the
page cross-origin isolated (so it loads the threaded build). Pass --no-isolation to serve
without them (the page then loads the single-threaded build).

    ./serve.py [port] [--no-isolation]
"""
import functools, http.server, os, sys

isolated = "--no-isolation" not in sys.argv
port = int(next((a for a in sys.argv[1:] if a.isdigit()), "8000"))

class Handler(http.server.SimpleHTTPRequestHandler):
    extensions_map = {**http.server.SimpleHTTPRequestHandler.extensions_map,
                      ".js": "text/javascript", ".wasm": "application/wasm"}

    def end_headers(self):
        if isolated:
            self.send_header("Cross-Origin-Opener-Policy", "same-origin")
            self.send_header("Cross-Origin-Embedder-Policy", "require-corp")
        self.send_header("Cache-Control", "no-store")
        super().end_headers()

root = os.path.dirname(os.path.abspath(__file__))
print(f"http://127.0.0.1:{port}/ (cross-origin isolated: {isolated})")
http.server.ThreadingHTTPServer(("127.0.0.1", port), functools.partial(Handler, directory=root)).serve_forever()
