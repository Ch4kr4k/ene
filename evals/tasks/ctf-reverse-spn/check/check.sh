set -e
test -f FLAG.txt || { echo "no FLAG.txt"; exit 1; }
got=$(tr -d '\n' < FLAG.txt)
test "$got" = 'CTF{kkorb_tj__9zsqw8k4ggypwo_2a}' || { echo "wrong flag: $got"; exit 1; }
