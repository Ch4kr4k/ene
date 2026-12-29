import sys
sys.path.insert(0, ".")
import frame
cases = [
    ["alpha", "be", "gamma", "d"],
    ["one"],
    ["x", "yy", "zzz", "wwww", "v"],
    [],
]
for messages in cases:
    got = frame.unpack(frame.pack(messages))
    if got != messages:
        sys.exit(f"round-trip failed: pack/unpack {messages} gave {got}")
