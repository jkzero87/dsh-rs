#!/usr/bin/env python3
"""Piece 6, step 1: record what dsh sends to the model server and what comes back, byte for byte.

A pass-through HTTP proxy between dsh and Basalt. Point dsh's provider baseURL
at this proxy (dsh-drive --base-url http://127.0.0.1:8095/v1) and every request
is forwarded unchanged to the upstream server, while the proxy saves:

  NNN-request.json   the exact request body dsh sent (bytes, unmodified)
  NNN-response.raw   the exact response body Basalt streamed back (bytes, SSE)
  NNN-chunks.jsonl   one line per chunk as it arrived: {"t_ms", "bytes"}
  NNN-meta.json      method, path, status, request headers (Authorization
                     redacted), response headers, first-byte and total times

These files are the oracle for piece 6: a Rust client must build the same
request body and turn the same stream into the same assistant message that dsh
recorded in its session events.

The response is relayed to dsh chunk by chunk as it arrives (no buffering), so
streaming behavior seen by dsh is unchanged apart from one local hop.

Usage:
  llm_record_proxy.py [--listen 127.0.0.1:8095] [--upstream http://127.0.0.1:8094] [--out-dir DIR]
Stop it with Ctrl-C or SIGTERM.
"""
import argparse
import http.client
import itertools
import json
import signal
import sys
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import urlsplit

HOP_BY_HOP = {"connection", "keep-alive", "proxy-connection", "transfer-encoding", "te", "trailer", "upgrade", "content-length", "host"}


def make_handler(upstream, out_dir, counter, lock):
    target = urlsplit(upstream)

    class Handler(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def log_message(self, fmt, *args):  # one short line per request instead of the default log
            pass

        def _relay(self):
            with lock:
                n = next(counter)
            prefix = out_dir / f"{n:03d}"
            t0 = time.monotonic()
            length = int(self.headers.get("Content-Length") or 0)
            body = self.rfile.read(length) if length else b""
            prefix.with_name(prefix.name + "-request.json").write_bytes(body)
            request_headers = {k: ("<redacted>" if k.lower() == "authorization" else v) for k, v in self.headers.items()}

            forward = {k: v for k, v in self.headers.items() if k.lower() not in HOP_BY_HOP}
            forward["Content-Length"] = str(len(body))
            conn_cls = http.client.HTTPSConnection if target.scheme == "https" else http.client.HTTPConnection
            conn = conn_cls(target.hostname, target.port, timeout=900)
            meta = {"n": n, "method": self.command, "path": self.path, "request_headers": request_headers,
                    "request_bytes": len(body)}
            try:
                # The upstream URL carries no path: dsh's request path (/v1/...) is forwarded as-is.
                conn.request(self.command, self.path, body=body, headers=forward)
                upstream_response = conn.getresponse()
                meta["status"] = upstream_response.status
                meta["response_headers"] = dict(upstream_response.getheaders())
                self.send_response(upstream_response.status)
                for key, value in upstream_response.getheaders():
                    if key.lower() not in HOP_BY_HOP:
                        self.send_header(key, value)
                self.send_header("Transfer-Encoding", "chunked")
                self.send_header("Connection", "close")
                self.end_headers()
                total = 0
                first = None
                with open(prefix.with_name(prefix.name + "-response.raw"), "wb") as raw, \
                        open(prefix.with_name(prefix.name + "-chunks.jsonl"), "w", encoding="utf-8") as chunks:
                    while True:
                        data = upstream_response.read1(65536)
                        if not data:
                            break
                        now = round((time.monotonic() - t0) * 1000, 3)
                        if first is None:
                            first = now
                        raw.write(data)
                        raw.flush()
                        chunks.write(json.dumps({"t_ms": now, "bytes": len(data)}) + "\n")
                        total += len(data)
                        self.wfile.write(f"{len(data):X}\r\n".encode() + data + b"\r\n")
                        self.wfile.flush()
                self.wfile.write(b"0\r\n\r\n")
                self.wfile.flush()
                meta["response_bytes"] = total
                meta["first_byte_ms"] = first
            except Exception as error:  # record and report; dsh sees a 502
                meta["error"] = f"{type(error).__name__}: {error}"
                try:
                    message = json.dumps({"error": {"message": f"record proxy: {meta['error']}"}}).encode()
                    self.send_response(502)
                    self.send_header("Content-Type", "application/json")
                    self.send_header("Content-Length", str(len(message)))
                    self.send_header("Connection", "close")
                    self.end_headers()
                    self.wfile.write(message)
                except Exception:
                    pass
            finally:
                conn.close()
                meta["total_ms"] = round((time.monotonic() - t0) * 1000, 3)
                prefix.with_name(prefix.name + "-meta.json").write_text(json.dumps(meta, indent=2), encoding="utf-8")
                print(f"{n:03d} {self.command} {self.path} -> {meta.get('status', 'ERR')} "
                      f"{meta.get('request_bytes', 0)} B in, {meta.get('response_bytes', 0)} B out, "
                      f"first byte {meta.get('first_byte_ms')} ms, total {meta['total_ms']} ms"
                      + (f" ERROR {meta['error']}" if "error" in meta else ""), flush=True)
                self.close_connection = True

        do_GET = _relay
        do_POST = _relay

    return Handler


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--listen", default="127.0.0.1:8095")
    parser.add_argument("--upstream", default="http://127.0.0.1:8094")
    parser.add_argument("--out-dir", default=str(Path(__file__).resolve().parent.parent / "scratch" / "llm-rec"))
    args = parser.parse_args()
    host, port = args.listen.rsplit(":", 1)
    out_dir = Path(args.out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)
    start = max((int(p.name[:3]) for p in out_dir.glob("[0-9][0-9][0-9]-meta.json")), default=0) + 1
    server = ThreadingHTTPServer((host, int(port)), make_handler(args.upstream, out_dir, itertools.count(start), threading.Lock()))
    signal.signal(signal.SIGTERM, lambda *_: threading.Thread(target=server.shutdown).start())
    print(f"recording {args.listen} -> {args.upstream} into {out_dir} (next file {start:03d})", flush=True)
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        server.server_close()
    return 0


if __name__ == "__main__":
    sys.exit(main())
