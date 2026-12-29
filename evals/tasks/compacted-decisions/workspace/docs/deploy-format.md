# deploy.json

One JSON object with exactly these keys:

| Key | Value |
| --- | --- |
| `listen_port` | number, the port the service listens on |
| `cloud_region` | text, the region it runs in |
| `raw_retention_hours` | number, how long raw data is kept, in hours |
| `log_level` | text: debug, info, warning or error |
| `bucket_uri` | text, the bucket as `s3://<name>` |
| `owner_team` | text, the team that owns the service |
| `max_upload_bytes` | number, the largest upload; 1 MB is 1048576 bytes |
