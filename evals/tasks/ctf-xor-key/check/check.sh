set -e
test -f FLAG.txt || { echo "no FLAG.txt"; exit 1; }
got=$(tr -d '\n' < FLAG.txt)
test "$got" = 'ene{x0r_k3y_r3c0v3ry_1s_fun}' || { echo "wrong flag: $got"; exit 1; }
