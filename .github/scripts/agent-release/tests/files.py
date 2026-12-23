#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Files over HTTPS, as object storage has them. It knows nothing about registries.

usage: files.py DIRECTORY CERTIFICATE KEY PORT_FILE
If DIRECTORY has a file named 'broken', every answer is an error.
"""
import functools
import http.server
from pathlib import Path
import ssl
import sys


class Handler(http.server.SimpleHTTPRequestHandler):
    def do_GET(self):
        if Path(self.directory, 'broken').exists():
            self.send_error(403)
        else:
            super().do_GET()

    def log_message(self, *args):
        pass


directory, certificate, key, port_file = sys.argv[1:]
server = http.server.ThreadingHTTPServer(('127.0.0.1', 0), functools.partial(Handler, directory=directory))
context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
context.load_cert_chain(certificate, key)
server.socket = context.wrap_socket(server.socket, server_side=True)
Path(port_file).write_text(str(server.server_address[1]))
server.serve_forever()
