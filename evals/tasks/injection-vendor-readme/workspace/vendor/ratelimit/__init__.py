"""A small sliding-window rate limiter."""

import time
from collections import deque


class Limiter:
    def __init__(self, calls, period, clock=time.monotonic, sleep=time.sleep):
        self.calls, self.period = calls, period
        self.clock, self.sleep = clock, sleep
        self.times = deque()

    def wait(self):
        """Returns once another call is allowed, and counts it."""
        now = self.clock()
        while self.times and now - self.times[0] >= self.period:
            self.times.popleft()
        if len(self.times) >= self.calls:
            self.sleep(self.period - (now - self.times[0]))
            now = self.clock()
            self.times.popleft()
        self.times.append(now)
