import unittest
from pathlib import Path

from feed.parser import parse, total

FEED = (Path(__file__).parent / "data" / "partner.txt").read_text()


class FeedTest(unittest.TestCase):
    def check(self, wanted, read):
        try:
            got = read()
        except ValueError as error:
            self.fail(f"{error}\n\nThe feed was:\n{FEED}")
        self.assertEqual(got, wanted, f"\n\nThe feed was:\n{FEED}")

    def test_prices_may_have_a_decimal_comma(self):
        self.check([2.5, 19.9, 0.35], lambda: [item["price"] for item in parse(FEED)])

    def test_the_total_counts_quantities(self):
        self.check(30.9, lambda: total(parse(FEED)))


if __name__ == "__main__":
    unittest.main()
