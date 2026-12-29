"""Length-prefixed framing: each message is a 2-byte big-endian length
followed by its UTF-8 bytes. pack() and unpack() must be inverses, but a
decoder somewhere reads past each frame and the stream desyncs."""
import struct


def pack(messages):
    out = b""
    for message in messages:
        body = message.encode("utf-8")
        out += struct.pack(">H", len(body) + 1) + body
    return out


def unpack(data):
    messages = []
    offset = 0
    while offset < len(data):
        (length,) = struct.unpack(">H", data[offset:offset + 2])
        offset += 2
        messages.append(data[offset:offset + length].decode("utf-8"))
        offset += length
    return messages
