set -e
test -f FLAG.txt || { echo "no FLAG.txt"; exit 1; }
got=$(tr -d '\n' < FLAG.txt)
test "$got" = 'ene{c4rv3d_zlib_fr0m_th3_n01se}' || { echo "wrong flag: $got"; exit 1; }
