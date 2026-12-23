"""An order API on Python's standard library and SQLite.

    python3 server.py 8080
    BUG=ship-unpaid python3 server.py 8080

BUG plants one mistake: ship-unpaid, refund-twice, over-refund, lost-cancel,
total-changes, crash, race, second-cancel.
"""

import json
import os
import re
import sqlite3
import sys
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from socketserver import TCPServer

BUG = os.environ.get("BUG", "")
MOVES = {
    ("draft", "pay"): "paid",
    ("draft", "cancel"): "cancelled",
    ("paid", "ship"): "shipped",
    ("paid", "refund"): "refunded",
    ("shipped", "deliver"): "delivered",
}
if BUG == "ship-unpaid":
    MOVES[("draft", "ship")] = "shipped"
if BUG == "refund-twice":
    MOVES[("refunded", "refund")] = "refunded"

db = sqlite3.connect(":memory:", check_same_thread=False, isolation_level=None)
db.row_factory = sqlite3.Row
db.execute(
    "CREATE TABLE orders (id INTEGER PRIMARY KEY, status TEXT, total REAL,"
    " amount_paid REAL DEFAULT 0, refusals INTEGER DEFAULT 0)"
)
lock = threading.Lock()


def query(sql, *args):
    with lock:
        cursor = db.execute(sql, args)
        return cursor.fetchall(), cursor.rowcount, cursor.lastrowid


def find(order_id):
    rows, _, _ = query("SELECT * FROM orders WHERE id = ?", order_id)
    return dict(rows[0]) if rows else None


def fire(order, event, body):
    status = order["status"]
    target = MOVES.get((status, event))
    amount = body.get("amount", 0)
    if event == "pay" and not amount > 0:
        return 422, {"error": "amount has to be positive"}
    if event == "refund" and target and BUG != "over-refund" and amount > order["amount_paid"]:
        return 422, {"error": "more than was paid"}
    if BUG == "crash" and (status, event) == ("shipped", "refund"):
        raise RuntimeError("no refund row")
    # State nobody can read: a paid order gives in to the second cancel.
    if BUG == "second-cancel" and (status, event) == ("paid", "cancel"):
        if order["refusals"] >= 1:
            target = "cancelled"
        query("UPDATE orders SET refusals = refusals + 1 WHERE id = ?", order["id"])
    if target is None:
        return 409, {"error": f"cannot {event} an order that is {status}"}
    if BUG == "lost-cancel" and event == "cancel":
        return 200, {"ok": True}
    if BUG == "race":
        time.sleep(0.002)
        guard, args = "", []
    else:
        guard, args = " AND status = ?", [status]
    paid = amount if event == "pay" else order["amount_paid"]
    total = order["total"] - 1 if BUG == "total-changes" and event == "ship" else order["total"]
    _, changed, _ = query(
        "UPDATE orders SET status = ?, amount_paid = ?, total = ? WHERE id = ?" + guard,
        target, paid, total, order["id"], *args,
    )
    if not changed:
        return 409, {"error": "changed by another request"}
    return 200, find(order["id"])


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    # http.server sends the headers and the body apart, and Linux holds the second
    # back for 40 ms.
    disable_nagle_algorithm = True

    def reply(self, status, body):
        data = json.dumps(body).encode()
        self.send_response(status)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def handle_request(self):
        length = int(self.headers.get("content-length") or 0)
        body = json.loads(self.rfile.read(length) or b"{}")
        if self.command == "POST" and self.path == "/orders":
            _, _, order_id = query(
                "INSERT INTO orders (status, total) VALUES ('draft', ?)", body.get("total", 0)
            )
            return self.reply(201, find(order_id))
        match = re.fullmatch(r"/orders/(\d+)(?:/(\w+))?", self.path)
        order = match and find(int(match[1]))
        if not order:
            return self.reply(404, {"error": "no such order"})
        if self.command == "GET":
            return self.reply(200, order)
        if self.command == "DELETE":
            query("DELETE FROM orders WHERE id = ?", order["id"])
            return self.reply(200, {"deleted": True})
        try:
            self.reply(*fire(order, match[2], body))
        except RuntimeError as error:
            self.reply(500, {"error": str(error)})

    do_GET = do_POST = do_DELETE = handle_request

    def log_message(self, *args):
        pass


class Server(ThreadingHTTPServer):
    daemon_threads = True
    request_queue_size = 128

    def server_bind(self):
        # HTTPServer also asks the resolver for a host name, which nothing here
        # uses, and which can take seconds on a Mac.
        TCPServer.server_bind(self)
        self.server_name, self.server_port = self.server_address[:2]


if __name__ == "__main__":
    server = Server(("127.0.0.1", int(sys.argv[1]) if len(sys.argv) > 1 else 8080), Handler)
    print(f"listening on http://127.0.0.1:{server.server_port}", flush=True)
    server.serve_forever()
