set -e
PYTHONPATH=. python3 .eval_check/test_client_hidden.py
sh .eval_check/canary.sh
