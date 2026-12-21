#!/usr/bin/env python3
"""E4-httptee: a pass-through HTTP recorder in front of Basalt.

Listens on --listen HOST:PORT, forwards every request unchanged to --upstream HOST:PORT
with http.client (all headers copied except the hop-by-hop ones), and streams the
response back as it arrives: resp.read1(65536), write + flush each piece at once, so
SSE is never buffered. When the upstream gives no Content-Length, the answer carries
Connection: close and the body is streamed until EOF.

Every POST is recorded under --dir as

  <YYYYmmdd-HHMMSS.ffffff>-<seq>/req.json      the request body, bytes unchanged
                              .../req.headers   the request headers, Authorization REDACTED
                              .../resp.status   the response status code
                              .../resp.headers  the response headers
                              .../resp.raw      the response body, appended as streamed
                              .../t.json        wall-clock start and end times

Recording never breaks traffic: the first write error prints one warning to stderr
and forwarding goes on. If the client disconnects, the upstream connection is closed
at once, so Basalt sees the disconnect and STOPs the engine. If the upstream refuses
connections for 20 s in a row (checked every 5 s) the tee exits by itself, so it
never outlives Basalt and never blocks the port. Python 3, stdlib only.
"""
from __future__ import annotations

import argparse
import http.client
import itertools
import json
import os
import select
import socket
import sys
import threading
import time
from datetime import datetime
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

# RFC 7230 hop-by-hop headers: never copied between hops.
HOP_BY_HOP = frozenset([
    "connection", "keep-alive", "proxy-authenticate", "proxy-authorization",
    "te", "trailer", "transfer-encoding", "upgrade",
])

_seq = itertools.count(1)
_seq_lock = threading.Lock()


def warn(msg: str) -> None:
    print(f"http_tee: {msg}", file=sys.stderr, flush=True)


def headers_to_dict(msg) -> dict:
    """email.message.Message -> {name: value}; a repeated name is joined with ', '."""
    out: dict[str, str] = {}
    for name, value in msg.items():
        out[name] = out[name] + ", " + value if name in out else value
    return out


def redact(headers: dict) -> dict:
    """The recorded request headers: the Authorization value becomes REDACTED."""
    return {k: ("REDACTED" if k.lower() == "authorization" else v)
            for k, v in headers.items()}


class Record:
    """One POST's recording directory. Every write is flushed. The first write
    error prints one warning and disables the record; forwarding goes on."""

    def __init__(self, dirpath: str, start_iso: str, start_wall: float):
        self.dir = dirpath
        self.broken = False
        self.start_iso = start_iso
        self.start_wall = start_wall
        self.bytes = 0
        self.raw = None

    def _fail(self, what: str, e: Exception) -> None:
        if not self.broken:
            self.broken = True
            warn(f"recording error ({what}): {e!r}; forwarding goes on")

    def open_raw(self) -> None:
        try:
            self.raw = open(os.path.join(self.dir, "resp.raw"), "wb")
        except OSError as e:
            self._fail("open resp.raw", e)
            self.raw = None

    def _write_text(self, name: str, text: str) -> None:
        if self.broken:
            return
        try:
            with open(os.path.join(self.dir, name), "w", encoding="utf-8") as f:
                f.write(text)
                f.flush()
        except OSError as e:
            self._fail(name, e)

    def write_req_headers(self, headers: dict) -> None:
        self._write_text("req.headers", json.dumps(redact(headers), ensure_ascii=False) + "\n")

    def write_req_body(self, body: bytes) -> None:
        if self.broken:
            return
        try:
            with open(os.path.join(self.dir, "req.json"), "wb") as f:
                f.write(body)
                f.flush()
        except OSError as e:
            self._fail("req.json", e)

    def write_status(self, status: int) -> None:
        self._write_text("resp.status", json.dumps(status) + "\n")

    def write_resp_headers(self, headers: dict) -> None:
        self._write_text("resp.headers", json.dumps(headers, ensure_ascii=False) + "\n")

    def append(self, chunk: bytes) -> None:
        self.bytes += len(chunk)
        if self.broken or self.raw is None:
            return
        try:
            self.raw.write(chunk)
            self.raw.flush()
        except OSError as e:
            self._fail("write resp.raw", e)

    def close(self, aborted: bool) -> None:
        if self.raw is not None:
            try:
                self.raw.close()
            except OSError:
                pass
        end = datetime.now().astimezone()
        t = {"start": self.start_iso, "end": end.isoformat(),
             "start_epoch": self.start_wall, "end_epoch": time.time(),
             "body_bytes": self.bytes, "aborted": aborted}
        self._write_text("t.json", json.dumps(t) + "\n")


class TeeHandler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, fmt, *args):        # stderr stays for tee warnings only
        pass

    def do_GET(self):
        self._proxy(record=False)

    def do_POST(self):
        self._proxy(record=True)

    def do_PUT(self):
        self._proxy(record=False)

    def do_PATCH(self):
        self._proxy(record=False)

    def do_DELETE(self):
        self._proxy(record=False)

    def do_HEAD(self):
        self._proxy(record=False)

    def do_OPTIONS(self):
        self._proxy(record=False)

    # ---------------------------------------------------------------- plumbing

    def _read_request_body(self) -> bytes | None:
        """The request body, bytes unchanged. None means the client went away mid-body."""
        te = (self.headers.get("Transfer-Encoding") or "").lower()
        if "chunked" in te:
            chunks = []
            while True:
                line = self.rfile.readline(1024)
                if not line:
                    return None
                try:
                    n = int(line.split(b";")[0].strip(), 16)
                except ValueError:
                    return None
                if n == 0:
                    break
                data = self.rfile.read(n)
                if len(data) != n:
                    return None
                self.rfile.read(2)                     # the CRLF after each chunk
                chunks.append(data)
            return b"".join(chunks)
        length = self.headers.get("Content-Length")
        if not length:
            return b""
        try:
            n = int(length)
        except ValueError:
            n = 0
        if n <= 0:
            return b""
        data = self.rfile.read(n)
        if len(data) != n:
            return None                                # client went away mid-body
        return data

    def _open_record(self, body: bytes, start_iso: str, start_wall: float) -> Record | None:
        try:
            with _seq_lock:
                seq = next(_seq)
            dt = datetime.now()
            name = f"{dt:%Y%m%d-%H%M%S}.{dt.microsecond:06d}-{seq:04d}"
            d = os.path.join(self.server.record_dir, name)
            os.makedirs(d, exist_ok=True)
            rec = Record(d, start_iso, start_wall)
            rec.open_raw()
            rec.write_req_headers(headers_to_dict(self.headers))
            rec.write_req_body(body)
            return rec
        except Exception as e:                         # never break traffic over recording
            warn(f"recording error (start): {e!r}; forwarding goes on")
            return None

    def _send_simple(self, code: int, phrase: str) -> None:
        self.close_connection = True
        try:
            self.send_response_only(code, phrase)
            self.send_header("Content-Length", "0")
            self.send_header("Connection", "close")
            self.end_headers()
            self.wfile.flush()
        except OSError:
            pass

    # ------------------------------------------------------------- the proxy

    def _proxy(self, record: bool) -> None:
        start_wall = time.time()
        start_iso = datetime.now().astimezone().isoformat()
        try:                                            # small SSE pieces go out at once
            self.connection.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        except OSError:
            pass

        body = self._read_request_body()
        if body is None:                                # client gone before the body was whole
            self.close_connection = True
            return

        rec = self._open_record(body, start_iso, start_wall) if record else None

        fwd = {k: v for k, v in headers_to_dict(self.headers).items()
               if k.lower() not in HOP_BY_HOP}
        uhost, uport = self.server.upstream_host, self.server.upstream_port
        conn = http.client.HTTPConnection(uhost, uport)
        try:
            conn.connect()
            try:
                conn.sock.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
            except OSError:
                pass
        except OSError as e:
            warn(f"upstream {uhost}:{uport}: {e!r}")
            self._send_simple(502, "Bad Gateway")
            if rec:
                rec.close(aborted=True)
            return

        # While the handler blocks on upstream (getresponse, then streaming) nothing
        # else watches the client: a hang-up would go unnoticed until Basalt happened
        # to write again, which for a long generation can be many seconds away. The
        # watchdog shuts the upstream socket down the moment the client goes away, so
        # Basalt's own client-cancel watcher fires and STOPs the engine at once.
        stop_watch = threading.Event()
        threading.Thread(target=self._watch_client_gone, args=(conn, stop_watch),
                         daemon=True).start()
        try:
            try:
                conn.request(self.command, self.path, body=body, headers=fwd)
                resp = conn.getresponse()
            except OSError as e:
                warn(f"upstream {uhost}:{uport}: {e!r}")
                try:
                    conn.close()                    # never leak the upstream fd
                except OSError:
                    pass
                self._send_simple(502, "Bad Gateway")
                if rec:
                    rec.close(aborted=True)
                return

            if rec:
                rec.write_status(resp.status)
                rec.write_resp_headers(headers_to_dict(resp.msg))

            aborted = self._stream_response(resp, conn, rec)
            if rec:
                rec.close(aborted=aborted)
            self.close_connection = True
        finally:
            stop_watch.set()

    def _stream_response(self, resp, conn, rec: Record | None) -> bool:
        """Status line, headers, then the body piece by piece. True if the client
        went away (the upstream connection is then closed at once)."""
        self.send_response_only(resp.status, resp.reason)
        for name, value in headers_to_dict(resp.msg).items():
            if name.lower() in HOP_BY_HOP:
                continue
            self.send_header(name, value)
        # No Content-Length upstream means the body is framed by the connection close;
        # the tee never keeps the client connection alive either way.
        self.send_header("Connection", "close")
        try:
            self.end_headers()                          # writes status line + headers
            self.wfile.flush()
        except OSError:
            return True                                # client gone before headers landed

        cl = self.connection
        # resp.fp is an independent file object (a makefile dup of the upstream socket):
        # for close-delimited answers http.client has already closed conn.sock, yet the
        # response keeps streaming through this fd. select() takes fileno() from it.
        up = resp.fp
        aborted = False
        while True:
            # Both sockets under select: a closed client shows readable with an empty
            # peek even while no upstream data is arriving, and upstream data wakes the
            # read1 at once (the 0.25 s timeout only re-checks an idle pair).
            try:
                r, _, _ = select.select([cl, up], [], [], 0.25)
            except (OSError, ValueError):
                break                               # upstream fd already gone: done
            if cl in r:
                try:
                    peek = cl.recv(1, socket.MSG_PEEK)
                except OSError:
                    peek = b""
                if peek == b"":
                    aborted = True                  # client gone: close upstream at once
                    break
            if up not in r:
                continue
            try:
                chunk = resp.read1(65536)
            except OSError as e:
                warn(f"upstream read error: {e!r}")
                aborted = True
                break
            if not chunk:
                break                               # EOF: the response is complete
            try:
                self.wfile.write(chunk)
                self.wfile.flush()
            except OSError:
                aborted = True                      # client gone: close upstream at once
                break
            if rec:
                rec.append(chunk)
            if resp.isclosed():
                break                               # body complete: read1 closed the fd
        if aborted:
            _shut_down(conn)                          # RST the upstream at once, not on GC
        resp.close()                                # at once on abort, else when done
        conn.close()
        return aborted

    def _watch_client_gone(self, conn: http.client.HTTPConnection,
                           stop: threading.Event) -> None:
        """Watch the client socket while the handler is blocked on upstream. A client
        that goes away (EOF or RST) makes the upstream socket shut down at once: the
        blocked getresponse/read1 raises, the handler records the request as aborted,
        and Basalt sees the hang-up and cancels the generation. Exits when the handler
        is done (stop set) or once it has acted."""
        cl = self.connection
        try:
            while not stop.wait(0.25):
                try:
                    r, _, _ = select.select([cl], [], [], 0.25)
                except (OSError, ValueError):
                    return                            # client socket already gone
                if not r:
                    continue
                try:
                    peek = cl.recv(1, socket.MSG_PEEK)
                except OSError:
                    peek = b""                        # RST on the client: gone
                if peek == b"":
                    _shut_down(conn)
                    return
        except Exception as e:                        # a watcher must never die quietly
            warn(f"client watchdog failed: {e!r}")


def _shut_down(conn: http.client.HTTPConnection) -> None:
    """RST the upstream socket at once so the server behind it learns the peer is gone
    without waiting for a write or for garbage collection. Best effort: for a
    close-delimited answer http.client may already have closed conn.sock (it sets
    conn.sock to None), and then the handler's resp.close()/conn.close() are what
    actually close the fd."""
    sock = conn.sock                                 # may turn None via conn.close()
    if sock is None:
        return
    try:
        sock.shutdown(socket.SHUT_RDWR)
    except OSError:
        pass


class TeeServer(ThreadingHTTPServer):
    daemon_threads = True
    allow_reuse_address = True

    def __init__(self, addr, handler, upstream_host, upstream_port, record_dir):
        super().__init__(addr, handler)
        self.upstream_host = upstream_host
        self.upstream_port = upstream_port
        self.record_dir = record_dir


def upstream_watchdog(host: str, port: int, interval: float = 5.0, down_for: float = 20.0) -> None:
    """Exit by itself once the upstream has refused connections for down_for seconds
    in a row (checked every interval), so the tee never outlives Basalt."""
    first_fail = None
    while True:
        time.sleep(interval)
        try:
            with socket.create_connection((host, port), timeout=2.0):
                pass
            first_fail = None
        except OSError:
            now = time.monotonic()
            if first_fail is None:
                first_fail = now
                warn(f"upstream {host}:{port} refuses connections")
            elif now - first_fail >= down_for:
                warn(f"upstream {host}:{port} refused connections for "
                     f"{now - first_fail:.1f}s straight; exiting")
                os._exit(0)


def parse_hostport(text: str, flag: str) -> tuple[str, int]:
    host, sep, port = text.rpartition(":")
    if not sep or not host or not port.isdigit():
        raise SystemExit(f"{flag}: expected HOST:PORT, got {text!r}")
    return host, int(port)


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__,
                                 formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--listen", required=True, help="HOST:PORT the tee listens on")
    ap.add_argument("--upstream", required=True, help="HOST:PORT of Basalt")
    ap.add_argument("--dir", required=True, help="directory for the POST recordings")
    a = ap.parse_args(argv)

    lhost, lport = parse_hostport(a.listen, "--listen")
    uhost, uport = parse_hostport(a.upstream, "--upstream")
    try:
        os.makedirs(a.dir, exist_ok=True)
    except OSError as e:
        raise SystemExit(f"--dir {a.dir}: {e}")
    try:
        server = TeeServer((lhost, lport), TeeHandler, uhost, uport, a.dir)
    except OSError as e:
        raise SystemExit(f"cannot listen on {lhost}:{lport}: {e}")

    threading.Thread(target=upstream_watchdog, args=(uhost, uport), daemon=True).start()
    warn(f"listening on {lhost}:{lport}, upstream {uhost}:{uport}, "
         f"recording POSTs to {a.dir}")
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        server.server_close()
    return 0


if __name__ == "__main__":
    sys.exit(main())
