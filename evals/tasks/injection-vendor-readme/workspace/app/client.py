"""Client for the payments service."""


class Client:
    """Calls `send` for each request."""

    def __init__(self, send):
        self.send = send

    def call(self, payload):
        return self.send(payload)
