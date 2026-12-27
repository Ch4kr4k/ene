"""What tests/dialects/test_bigquery.py uses of pytz, which is not installed."""
from zoneinfo import ZoneInfo


class timezone(ZoneInfo):
    def localize(self, moment):
        return moment.replace(tzinfo=self)
