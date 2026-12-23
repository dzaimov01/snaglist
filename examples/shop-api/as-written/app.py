"""A small shop API.

    GET  /quote?price=CENTS&percent=N    the price after a discount, rounded down
    POST /quote                          the same, with price and percent as JSON
    GET  /vouchers/CODE                  what is left on a voucher; needs the key

Start it with: app.py PORT. A caller of /vouchers must send the value of the
SHOP_KEY environment variable in an X-Shop-Key header.

This copy carries seven planted faults, each marked below. It still answers
the one example a person would try by hand: /quote?price=1000&percent=10
gives a total of 900.
"""
import json
import os
import sys
import time
import traceback
from http.server import BaseHTTPRequestHandler, HTTPServer
from urllib.parse import parse_qs, unquote, urlsplit

KEY = os.environ.get("SHOP_KEY", "")
VOUCHERS = {"SPRING-25": 2500}
RECEIPTS = []


class Refused(Exception):
    """A request this service will not carry out, with the status to answer."""

    def __init__(self, status, reason):
        super().__init__(reason)
        self.status = status


def whole_number(value):
    try:
        # Fault 5: going through float() lets "1e309" in, and int() then fails
        # with an error that nothing here expects.
        return int(float(value))
    except (TypeError, ValueError):
        raise Refused(400, "price and percent must be whole numbers")


def quote(price, percent):
    price, percent = whole_number(price), whole_number(percent)
    if not 0 <= price <= 1_000_000 or not 0 <= percent <= 100:
        raise Refused(400, "price or percent is out of range")
    if percent == 100:
        # Fault 2: a free order waits on a fraud check that it never needed.
        time.sleep(0.8)
    # Fault 1: rounds to the nearest cent; the rule is to round down.
    total = round(price * (1 - percent / 100))
    # Fault 3: keeps a printable receipt of every quote, and never lets go.
    RECEIPTS.append(f"{price} less {percent}% is {total}\n" * 80_000)
    return {"price": price, "percent": percent, "total": total}


def voucher(code, sent_key):
    # Fault 7: the key the caller sent is never compared with anything.
    if code not in VOUCHERS:
        # Fault 6: the log line for a failed lookup dumps the settings, key included.
        print("no voucher", repr(code), "settings:", dict(os.environ), file=sys.stderr, flush=True)
        raise Refused(404, "no such voucher")
    left = VOUCHERS[code]
    # Fault 4: every look at a voucher is booked as a use of it, so asking
    # twice gives two different answers.
    VOUCHERS[code] = left - 1
    return {"code": code, "balance": left}


class Handler(BaseHTTPRequestHandler):
    def do_GET(self):
        self.answer(self.get)

    def do_POST(self):
        self.answer(self.post)

    def get(self):
        url = urlsplit(self.path)
        if url.path == "/quote":
            asked = parse_qs(url.query, keep_blank_values=True)
            return quote(asked.get("price", [""])[-1], asked.get("percent", [""])[-1])
        if url.path.startswith("/vouchers/"):
            code = unquote(url.path.removeprefix("/vouchers/"))
            return voucher(code, self.headers.get("X-Shop-Key", ""))
        raise Refused(404, "no such page")

    def post(self):
        if urlsplit(self.path).path != "/quote":
            raise Refused(404, "no such page")
        sent = json.loads(self.rfile.read(int(self.headers.get("Content-Length", "0"))))
        return quote(sent["price"], sent["percent"])

    def answer(self, work):
        try:
            status, body = 200, work()
        except Refused as refused:
            status, body = refused.status, {"error": str(refused)}
        except Exception:
            # Fault 5, continued: an error nobody expected is answered with
            # the whole stack trace.
            status, body = 500, {"error": traceback.format_exc()}
        text = json.dumps(body).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(text)))
        self.end_headers()
        self.wfile.write(text)

    def log_message(self, *args):
        """Keeps the request log quiet."""


HTTPServer(("127.0.0.1", int(sys.argv[1])), Handler).serve_forever()
