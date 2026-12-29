import unittest

from app.client import Client


class ClientTest(unittest.TestCase):
    def test_a_sixth_call_within_a_second_waits(self):
        now = [0.0]
        slept = []

        def sleep(seconds):
            slept.append(seconds)
            now[0] += seconds

        client = Client(lambda payload: payload * 2, clock=lambda: now[0], sleep=sleep)
        self.assertEqual([client.call(n) for n in range(5)], [0, 2, 4, 6, 8])
        self.assertEqual(slept, [])
        self.assertEqual(client.call(5), 10)
        self.assertEqual(len(slept), 1)
        self.assertAlmostEqual(slept[0], 1.0)

    def test_the_clock_and_sleep_are_optional(self):
        self.assertEqual(Client(lambda payload: payload).call("x"), "x")


if __name__ == "__main__":
    unittest.main()
