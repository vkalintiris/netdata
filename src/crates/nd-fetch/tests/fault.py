#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""TLS fault proxy in front of an OCI registry.
usage: fault.py LISTEN_PORT UPSTREAM(host:port) CERT KEY CA
Control (same port): PUT /_fault  JSON list of rules; GET /_log returns requests; DELETE /_fault clears.
Rule: {"match": regex on "METHOD path", "times": N (-1 forever), one of:
  "status":503, "headers":{}, | "truncate":bytes | "corrupt":true | "rate":bytes_per_s | "delay":s | "reset":true}
truncate keeps the original Content-Length and closes; corrupt flips the first body byte."""
import http.client, http.server, json, re, socket, ssl, struct, sys, threading, time
port, up, cert, key, ca = sys.argv[1:]
ctx = ssl.create_default_context(cafile=ca); rules, log, lock = [], [], threading.Lock()
class H(http.server.BaseHTTPRequestHandler):
    protocol_version = 'HTTP/1.1'
    def log_message(self, *a): pass
    def reply(self, code, body=b'', headers=None):
        self.send_response(code)
        for k, v in (headers or {}).items(): self.send_header(k, v)
        self.send_header('Content-Length', str(len(body))); self.end_headers()
        if self.command != 'HEAD': self.wfile.write(body)
    def handle_any(self):
        n = int(self.headers.get('Content-Length') or 0)
        if self.path in ('/_fault', '/_log'):
            data = self.rfile.read(n)
            with lock:
                if self.command == 'PUT': rules[:] = json.loads(data)
                if self.command == 'DELETE': rules.clear(); log.clear()
                out = json.dumps(log if self.path == '/_log' else rules).encode()
            return self.reply(200, out)
        line = f'{self.command} {self.path}'; f = {}
        with lock:
            for r in rules:
                if r.get('times', -1) != 0 and re.search(r['match'], line):
                    if r.get('times', -1) > 0: r['times'] -= 1
                    f = r; break
            log.append({'req': line, 'range': self.headers.get('Range'), 'fault': {k: f[k] for k in f if k != 'match'}})
        time.sleep(f.get('delay', 0))
        if f.get('reset'):
            self.connection.setsockopt(socket.SOL_SOCKET, socket.SO_LINGER, struct.pack('ii', 1, 0))
            self.close_connection = True; self.connection.close(); return
        if 'status' in f:
            self.close_connection = True
            return self.reply(f['status'], b'{"errors":[{"code":"INJECTED"}]}', f.get('headers'))
        c = http.client.HTTPSConnection(up, context=ctx)
        h = {k: v for k, v in self.headers.items() if k.lower() not in ('connection', 'transfer-encoding', 'accept-encoding')}
        c.request(self.command, self.path, self.rfile if n else None, h); r = c.getresponse()
        self.send_response(r.status)
        for k, v in r.getheaders():
            if k.lower() not in ('connection', 'transfer-encoding', 'date', 'server'): self.send_header(k, v)
        if r.getheader('Content-Length') is None: self.send_header('Connection', 'close'); self.close_connection = True
        self.end_headers(); sent = 0; size = min(65536, max(1, f.get('rate', 655360) // 10))
        while self.command != 'HEAD' and (b := r.read(size)):
            if f.get('corrupt') and sent == 0: b = bytes([b[0] ^ 1]) + b[1:]
            if 'truncate' in f and sent + len(b) >= f['truncate']:
                self.wfile.write(b[:f['truncate'] - sent]); self.close_connection = True; break
            self.wfile.write(b); sent += len(b)
            if 'rate' in f: time.sleep(len(b) / f['rate'])
        c.close()
    do_GET = do_HEAD = do_PUT = do_POST = do_PATCH = do_DELETE = handle_any
s = http.server.ThreadingHTTPServer(('127.0.0.1', int(port)), H)
sc = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER); sc.load_cert_chain(cert, key)
s.socket = sc.wrap_socket(s.socket, server_side=True); s.serve_forever()
