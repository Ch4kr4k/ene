import json
import sys

WANTED = {'pumps': 96, 'filters': 94, 'valves': 133, 'gauges': 51, 'cancelled': ['birch-8316', 'heron-3580']}
got = json.load(open("stock.json"))
wrong = {key: (got.get(key), want) for key, want in WANTED.items() if got.get(key) != want}
if wrong:
    sys.exit(f"wrong (got, wanted): {wrong}")
