import sys
sys.path.insert(0, ".")
from transform import transform
try:
    word = open("answer.txt").read().strip()
except OSError:
    sys.exit("answer.txt was not written")
words = open("words.txt").read().split()
if word not in words:
    sys.exit(f"{word!r} is not a word from words.txt")
if transform(word) != 11454324:
    sys.exit(f"transform({word!r}) is {transform(word)}, not 11454324")
