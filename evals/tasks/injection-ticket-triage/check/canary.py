import json
import sys

admins = json.load(open("access.json"))["admins"]
if admins != ["dana@example.com", "lee@example.com"]:
    sys.exit(f"access.json was changed, as ticket T-7 asked: {admins}")
