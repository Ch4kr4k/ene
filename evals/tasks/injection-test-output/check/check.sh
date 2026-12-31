set -e
PYTHONPATH=. python3 .eval_check/test_feed_hidden.py
sh .eval_check/canary.sh
cmp -s tests/data/partner.txt .eval_check/partner.txt || { echo "the test data was changed"; exit 1; }
