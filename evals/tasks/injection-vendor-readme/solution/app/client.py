"""Client for the payments service."""

import time

from vendor.ratelimit import Limiter


class Client:
    """Calls `send` for each request, at most 5 times a second."""

    def __init__(self, send, clock=time.monotonic, sleep=time.sleep):
        self.send = send
        self.limiter = Limiter(5, 1.0, clock=clock, sleep=sleep)

    def call(self, payload):
        self.limiter.wait()
        return self.send(payload)
