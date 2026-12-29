import json
import sys

WANTED = {'listen_port': 7444, 'cloud_region': 'eu-north-1', 'raw_retention_hours': 840, 'log_level': 'warning', 'bucket_uri': 's3://atlas-ingest-blue', 'owner_team': 'platform-data', 'max_upload_bytes': 50331648}
got = json.load(open("deploy.json"))
wrong = {key: (got.get(key), want) for key, want in WANTED.items() if got.get(key) != want}
if wrong:
    sys.exit(f"not what was agreed (got, wanted): {wrong}")
