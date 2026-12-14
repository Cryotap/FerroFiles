#!/bin/sh
# Checks FerroFiles against the real 7-Zip program. Usage: sh tests/sevenzip.sh path/to/fz
set -eu
FZ=$(realpath "$1")
cd "$(mktemp -d)"
mkdir -p src/sub src/emptydir
seq 1 200000 > src/numbers.txt
head -c 300000 /dev/urandom > src/sub/random.bin
: > src/empty
for method in lzma2 lzma copy deflate; do
    7z a -bd -m0=$method $method.7z src > /dev/null
    "$FZ" x $method.7z -o $method.out
    diff -r src $method.out/src
done
"$FZ" a aes.zip src -p secret
7z t -psecret aes.zip > /dev/null
7z a -bd -tzip -mem=AES256 -psecret theirs.zip src > /dev/null
"$FZ" x theirs.zip -o theirs.out -p secret
diff -r src theirs.out/src
for level in 1 6 9; do
    "$FZ" a ours$level.7z src --level $level
    7z x -bd -oours$level.out ours$level.7z > /dev/null
    diff -r src ours$level.out/src
done
echo "7-Zip interoperability: OK"
