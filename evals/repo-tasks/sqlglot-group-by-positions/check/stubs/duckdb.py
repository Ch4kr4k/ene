"""Stands in for duckdb, which the tests import but the chosen ones only use to
run queries they have already compared as text."""
from unittest.mock import MagicMock

connect = MagicMock()
