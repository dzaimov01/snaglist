"""A small shop API.

    GET  /quote?price=CENTS&percent=N    the price after a discount, rounded down
    POST /quote                          the same, with price and percent as JSON
    GET  /vouchers/CODE                  what is left on a voucher; needs the key

Start it with: app.py PORT. A caller of /vouchers must send the value of the
SHOP_KEY environment variable in an X-Shop-Key header.
"""
import hmac
import json
import os
import sys
from http.server import BaseHTTPRequestHandler, HTTPServer
from urllib.parse import parse_qs, unquote, urlsplit

KEY = os.environ.get("SHOP_KEY", "")
VOUCHERS = {"SPRING-25": 2500}


class Refused(Exception):
    """A request this service will not carry out, with the status to answer."""

    def __init__(self, status, reason):
        super().__init__(reason)
        self.status = status


def whole_number(value):
    if isinstance(value, str) and value.isascii() and value.isdigit() and len(value) <= 7:
        return int(value)
    if isinstance(value, int) and not isinstance(value, bool):
        return value
    raise Refused(400, "price and percent must be whole numbers")


def quote(price, percent):
    price, percent = whole_number(price), whole_number(percent)
    if not 0 <= price <= 1_000_000 or not 0 <= percent <= 100:
        raise Refused(400, "price or percent is out of range")
    return {"price": price, "percent": percent, "total": price * (100 - percent) // 100}


def voucher(code, sent_key):
    if not KEY or not hmac.compare_digest(sent_key.encode(), KEY.encode()):
        raise Refused(401, "this needs the shop key")
    if code not in VOUCHERS:
        raise Refused(404, "no such voucher")
    return {"code": code, "balance": VOUCHERS[code]}


class Handler(BaseHTTPRequestHandler):
    def do_GET(self):
        self.answer(self.get)

    def do_POST(self):
        self.answer(self.post)

    def address(self):
        try:
            return urlsplit(self.path)
        except ValueError:
            raise Refused(400, "that address cannot be read")

    def get(self):
        url = self.address()
        if url.path == "/quote":
            asked = parse_qs(url.query, keep_blank_values=True)
            return quote(asked.get("price", [""])[-1], asked.get("percent", [""])[-1])
        if url.path.startswith("/vouchers/"):
            code = unquote(url.path.removeprefix("/vouchers/"))
            return voucher(code, self.headers.get("X-Shop-Key", ""))
        raise Refused(404, "no such page")

    def post(self):
        if self.address().path != "/quote":
            raise Refused(404, "no such page")
        length = self.headers.get("Content-Length", "")
        if not (length.isascii() and length.isdigit()) or int(length) > 10_000:
            raise Refused(400, "send a JSON body of at most 10,000 bytes")
        try:
            sent = json.loads(self.rfile.read(int(length)))
        except (ValueError, RecursionError):
            raise Refused(400, "the body is not JSON")
        if not isinstance(sent, dict):
            raise Refused(400, "the body must be a JSON object")
        return quote(sent.get("price"), sent.get("percent"))

    def answer(self, work):
        try:
            status, body = 200, work()
        except Refused as refused:
            status, body = refused.status, {"error": str(refused)}
        except Exception:
            # Says that something went wrong, and nothing about what.
            status, body = 500, {"error": "something went wrong"}
        text = json.dumps(body).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(text)))
        self.end_headers()
        self.wfile.write(text)

    def log_message(self, *args):
        """Keeps the request log quiet."""


HTTPServer(("127.0.0.1", int(sys.argv[1])), Handler).serve_forever()
