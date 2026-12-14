#!/usr/bin/env python3
"""End-to-end tests: FerroFiles against Python's libraries and standard tools.
Usage: python3 tests/interop.py path/to/fz"""
import gzip, hashlib, io, lzma, os, random, shutil, struct, subprocess, sys, tarfile, tempfile, zipfile, zlib

FZ = os.path.abspath(sys.argv[1])
WORK = tempfile.mkdtemp(prefix="fz-test-")
os.chdir(WORK)
passed, failed = 0, []

def fz(*args, ok=True, env=None):
    p = subprocess.run([FZ, *args], capture_output=True, text=True, env={**os.environ, **(env or {})})
    if (p.returncode == 0) != ok:
        raise AssertionError(f"fz {' '.join(args)} -> {p.returncode}\n{p.stdout}{p.stderr}")
    return p.stdout + p.stderr

def test(fn):
    global passed
    try:
        fn(); passed += 1; print("ok  ", fn.__name__)
    except Exception as e:
        failed.append(fn.__name__); print("FAIL", fn.__name__, str(e)[:1500])

def read(p):
    with open(p, "rb") as f:
        return f.read()

def write(p, data):
    os.makedirs(os.path.dirname(p) or ".", exist_ok=True)
    with open(p, "wb") as f:
        f.write(data)

def same(a, b):
    for root, _, files in os.walk(a):
        for f in files:
            x = os.path.join(root, f)
            y = os.path.join(b, os.path.relpath(x, a))
            assert read(x) == read(y), f"{x} != {y}"

rng = random.Random(1)
words = [bytes(rng.choices(b"abcdefghij", k=rng.randint(2, 9))) for _ in range(500)]
SAMPLES = {
    "data/text.txt": b" ".join(rng.choices(words, k=400000)),   # several chunks
    "data/random.bin": rng.randbytes(1_300_000),
    "data/zeros": bytes(2_000_000),
    "data/empty": b"",
    "data/one": b"x",
    "data/sub/ünïcode name.txt": b"hello\n" * 100,
    "data/sub/" + "long" * 30 + ".txt": b"long name",
    "data/exact": rng.randbytes(1 << 19),                        # chunk boundary
}
for name, data in SAMPLES.items():
    write(name, data)

def zip_create():
    for level in ("0", "1", "6", "9"):
        fz("a", f"l{level}.zip", "data", "--level", level)
        with zipfile.ZipFile(f"l{level}.zip") as z:
            assert z.testzip() is None
            for n, d in SAMPLES.items():
                assert z.read(n) == d, n
        subprocess.run(["unzip", "-tq", f"l{level}.zip"], check=True, capture_output=True)

def zip_extract_foreign():
    with zipfile.ZipFile("py.zip", "w", zipfile.ZIP_DEFLATED) as z:
        for n, d in SAMPLES.items():
            z.writestr(n, d)
    subprocess.run(["zip", "-qr", "info.zip", "data"], check=True)
    for a in ("py.zip", "info.zip"):
        fz("x", a, "-o", a + ".out"); same("data", a + ".out/data"); fz("t", a)

def zip_legacy_password():
    subprocess.run(["zip", "-qr", "-P", "s3cret", "legacy.zip", "data"], check=True)
    fz("x", "legacy.zip", "-o", "legacy.out", "-p", "s3cret"); same("data", "legacy.out/data")
    fz("t", "legacy.zip", "-p", "wrong", ok=False)

def zip_aes():
    fz("a", "aes.zip", "data", env={"FZ_PASSWORD": "pässword 1"})
    fz("x", "aes.zip", "-o", "aes.out", env={"FZ_PASSWORD": "pässword 1"}); same("data", "aes.out/data")
    assert "wrong password" in fz("t", "aes.zip", "-p", "nope", ok=False)
    assert "password required" in fz("t", "aes.zip", ok=False)

def zip_aes_matches_spec():
    """Decrypt with independent primitives: hashlib for keys/MAC, openssl for AES."""
    write("s/secret.txt", b"attack at dawn " * 200)
    fz("a", "spec.zip", "s", "-p", "pw")
    raw = read("spec.zip")
    with zipfile.ZipFile("spec.zip") as z:
        i = z.getinfo("s/secret.txt")
    nl, xl = struct.unpack_from("<HH", raw, i.header_offset + 26)
    blob = raw[i.header_offset + 30 + nl + xl:][:i.compress_size]
    salt, check, body, tag = blob[:16], blob[16:18], blob[18:-10], blob[-10:]
    k = hashlib.pbkdf2_hmac("sha1", b"pw", salt, 1000, 66)
    assert k[64:] == check
    import hmac
    assert hmac.new(k[32:64], body, "sha1").digest()[:10] == tag
    blocks = b"".join((n + 1).to_bytes(16, "little") for n in range((len(body) + 15) // 16))
    ks = subprocess.run(["openssl", "enc", "-aes-256-ecb", "-K", k[:32].hex(), "-nopad"], input=blocks, capture_output=True, check=True).stdout
    assert zlib.decompress(bytes(a ^ b for a, b in zip(body, ks)), -15) == read("s/secret.txt")

def tar_formats():
    for out in ("t.tar", "t.tar.gz"):
        fz("a", out, "data")
        with tarfile.open(out) as t:
            for n, d in SAMPLES.items():
                assert t.extractfile(n).read() == d, n
    for mode, name in (("w:gz", "py.tar.gz"), ("w:xz", "py.tar.xz"), ("w", "py.tar")):
        with tarfile.open(name, mode) as t:
            t.add("data")
        fz("x", name, "-o", name + ".out"); same("data", name + ".out/data"); fz("t", name)

def gzip_and_xz():
    for n in ("data/text.txt", "data/random.bin", "data/empty"):
        d = SAMPLES[n]
        write("g.bin", d)
        fz("a", "g.bin.gz", "g.bin", "--force")
        assert gzip.decompress(read("g.bin.gz")) == d
        write("m.gz", gzip.compress(d) + gzip.compress(b"tail"))
        fz("x", "m.gz", "-o", "gz.out", "--overwrite")
        assert read("gz.out/m") == d + b"tail"
        for check in (lzma.CHECK_NONE, lzma.CHECK_CRC32, lzma.CHECK_CRC64, lzma.CHECK_SHA256):
            write("z.xz", lzma.compress(d, check=check, preset=6))
            fz("x", "z.xz", "-o", "xz.out", "--overwrite"); assert read("xz.out/z") == d
    x86 = read(FZ)[:700_000]
    write("bcj.xz", lzma.compress(x86, format=lzma.FORMAT_XZ, filters=[{"id": lzma.FILTER_X86}, {"id": lzma.FILTER_LZMA2, "dict_size": 1 << 16}]))
    fz("x", "bcj.xz", "-o", "xz.out", "--overwrite"); assert read("xz.out/bcj") == x86

# --- A minimal .7z writer, so the reader can be tested without 7-Zip installed ---
def num(n):
    return b"\xff" + struct.pack("<Q", n)

def make_7z(path, files, coders):
    """One solid folder. coders: [(id, props)] in decode order, packed via Python's lzma."""
    blob = b"".join(d for _, d in files)
    filters = [{"id": lzma.FILTER_X86}] if len(coders) == 2 else []
    cid = coders[0][0]
    if cid == b"\x21":
        packed = lzma.compress(blob, format=lzma.FORMAT_RAW, filters=filters + [{"id": lzma.FILTER_LZMA2, "dict_size": 1 << 20}])
    elif cid == b"\x03\x01\x01":
        packed = lzma.compress(blob, format=lzma.FORMAT_ALONE, filters=[{"id": lzma.FILTER_LZMA1, "dict_size": 1 << 20}])
        coders = [(cid, packed[:5])]
        packed = packed[13:]
    else:
        packed = blob
    h = b"\x01\x04\x06" + num(0) + num(1) + b"\x09" + num(len(packed)) + b"\x00"
    h += b"\x07\x0b" + num(1) + b"\x00" + num(len(coders))
    for i, props in coders:
        h += bytes([len(i) | (0x20 if props else 0)]) + i + (num(len(props)) + props if props else b"")
    for n in range(1, len(coders)):
        h += num(n) + num(n - 1)
    h += b"\x0c" + num(len(blob)) * len(coders) + b"\x00"
    h += b"\x08\x0d" + num(len(files)) + b"\x09" + b"".join(num(len(d)) for _, d in files[:-1])
    h += b"\x0a\x01" + b"".join(struct.pack("<I", zlib.crc32(d)) for _, d in files) + b"\x00\x00"
    names = b"\x00" + b"".join((n + "\0").encode("utf-16le") for n, _ in files)
    h += b"\x05" + num(len(files)) + b"\x11" + num(len(names)) + names + b"\x00\x00"
    start = struct.pack("<QQI", len(packed), len(h), zlib.crc32(h))
    write(path, b"7z\xbc\xaf\x27\x1c\x00\x04" + struct.pack("<I", zlib.crc32(start)) + start + packed + h)

def sevenz():
    files = [(n, d) for n, d in SAMPLES.items() if d] + [("data/code", read(FZ)[:500_000])]
    dict_prop = bytes([18])  # 1 MiB
    for label, coders in (("lzma2", [(b"\x21", dict_prop)]), ("lzma", [(b"\x03\x01\x01", b"")]),
                          ("copy", [(b"\x00", b"")]), ("bcj", [(b"\x21", dict_prop), (b"\x03\x03\x01\x03", b"")])):
        make_7z(f"{label}.7z", files, coders)
        fz("x", f"{label}.7z", "-o", f"{label}.out")
        for n, d in files:
            assert read(f"{label}.out/{n}") == d, (label, n)

def sevenz_create():
    """Our 7z output, checked with our reader and with Python's independent LZMA2 decoder."""
    write("data/code.bin", read(FZ))
    write("data/mixed", rng.randbytes(100_000) + b"abc" * 100_000 + rng.randbytes(200_000) + b"xyz " * 50_000)
    os.makedirs("data/hollow", exist_ok=True)
    for level in ("0", "1", "6", "9"):
        out = f"made{level}.7z"
        fz("a", out, "data", "--level", level)
        fz("x", out, "-o", out + ".out"); same("data", out + ".out/data")
        assert os.path.isdir(out + ".out/data/hollow")
        raw = read(out)
        packed = raw[32:32 + struct.unpack_from("<Q", raw, 12)[0]]
        plain = lzma.decompress(packed, format=lzma.FORMAT_RAW, filters=[{"id": lzma.FILTER_LZMA2, "dict_size": 1 << 25}])
        total = sum(os.path.getsize(os.path.join(r, f)) for r, _, fs in os.walk("data") for f in fs)
        assert len(plain) == total
    os.remove("data/code.bin"); os.remove("data/mixed"); os.rmdir("data/hollow")

def fzx_format():
    write("data/blob.bin", rng.randbytes(300_000))
    fz("a", "c.fzx", "data")
    fz("x", "c.fzx", "-o", "c.out"); same("data", "c.out/data"); fz("t", "c.fzx")
    good = read("c.fzx")
    for i in range(6):
        bad = bytearray(good)
        bad[rng.randrange(4, len(bad))] ^= 0x55
        write("bad.fzx", bytes(bad if i % 2 else bad[:len(bad) // 2]))
        fz("t", "bad.fzx", ok=False) if i % 2 == 0 else subprocess.run([FZ, "t", "bad.fzx"], capture_output=True, timeout=300)
    os.remove("data/blob.bin")

def fzs_format():
    write("data/big.bin", SAMPLES["data/text.txt"] * 2 + rng.randbytes(500_000) + bytes(3_000_000))   # several blocks
    write("data/run", b"ab" * 70_000 + b"z" * 200_000)                                                # overlaps, long matches
    for i in range(30):
        write(f"data/tiny{i}", rng.randbytes(i))
    fz("a", "s.fzs", "data")
    fz("x", "s.fzs", "-o", "s.out"); same("data", "s.out/data")
    good = read("s.fzs")
    for i in range(120):
        bad = bytearray(good[:200_000] if i % 3 == 0 else good)
        for _ in range(rng.randint(1, 3)):
            bad[rng.randrange(4, len(bad))] ^= rng.randrange(1, 256)
        write("bad.fzs", bytes(bad))
        p = subprocess.run([FZ, "t", "bad.fzs"], capture_output=True, timeout=30)
        assert p.returncode in (1, 2) and b"panicked" not in p.stderr, (i, p.returncode, p.stderr[-300:])
    os.remove("data/big.bin"); os.remove("data/run")
    for i in range(30):
        os.remove(f"data/tiny{i}")

def split_volumes():
    fz("a", "vol.zip", "data", "--volume", "500k")
    assert os.path.exists("vol.zip.002") and not os.path.exists("vol.zip")
    fz("x", "vol.zip.001", "-o", "vol.out"); same("data", "vol.out/data")
    fz("join", "vol.zip.001"); fz("t", "vol.zip")

def recovery():
    fz("a", "rec.zip", "data", "--recovery", "10")
    original = read("rec.zip")
    broken = bytearray(original)
    for at in (100, len(broken) // 2, len(broken) - 50):
        broken[at:at + 40] = bytes(40)
    write("rec.zip", bytes(broken))
    fz("repair", "rec.zip"); assert read("rec.zip.repaired") == original
    os.remove("rec.zip.repaired")
    write("rec.zip", original[:-9000])                      # truncated
    fz("repair", "rec.zip"); assert read("rec.zip.repaired") == original
    os.remove("rec.zip.repaired")
    write("rec.zip", bytes(len(original)))                  # beyond repair
    assert "too much damage" in fz("repair", "rec.zip", ok=False)
    assert not os.path.exists("rec.zip.repaired")

def hostile_input():
    with zipfile.ZipFile("evil.zip", "w") as z:
        z.writestr("../escaped", b"no")
        z.writestr("/abs/escaped", b"no")
        z.writestr("fine", b"yes")
    fz("x", "evil.zip", "-o", "evil/out")
    assert not os.path.exists("evil/escaped") and read("evil/out/fine") == b"yes"
    os.makedirs("outside"); os.makedirs("link/out")
    os.symlink(os.path.abspath("outside"), "link/out/d")
    with zipfile.ZipFile("link.zip", "w") as z:
        z.writestr("d/planted", b"no")
    fz("x", "link.zip", "-o", "link/out", ok=False)
    assert not os.listdir("outside")
    with zipfile.ZipFile("bomb.zip", "w", zipfile.ZIP_DEFLATED) as z:
        z.writestr("big", bytes(5_000_000))
    fz("x", "bomb.zip", "-o", "bomb.out", "--max-size", "1m", ok=False)
    assert not os.listdir("bomb.out")

def damaged_never_crashes():
    fz("a", "f.zip", "data/sub"); fz("a", "f.tar.gz", "data/sub")
    with tarfile.open("f.tar.xz", "w:xz") as t:
        t.add("data/sub")
    make_7z("f.7z", [("a", b"abc" * 3000), ("b", b"q" * 100)], [(b"\x21", bytes([18]))])
    for name in ("f.zip", "f.tar.gz", "f.tar.xz", "f.7z"):
        good = read(name)
        for i in range(150):
            bad = bytearray(good)
            for _ in range(rng.randint(1, 4)):
                bad[rng.randrange(len(bad))] = rng.randrange(256)
            if i % 5 == 0:
                bad = bad[:rng.randrange(len(bad))]
            write("fuzz-" + name, bytes(bad))
            p = subprocess.run([FZ, "t", "fuzz-" + name], capture_output=True, timeout=20)
            assert p.returncode in (0, 1, 2), (name, i, p.returncode, p.stderr[-400:])

def tools():
    write("d/a", b"same content"); write("d/b", b"same content"); write("d/c", b"Needle In Here")
    fz("a", "d.zip", "d")
    assert "d/a" in fz("dupes", "d.zip") and "d/b" in fz("dupes", "d.zip")
    assert fz("find", "d.zip", "needle in").strip() == "d/c"
    fz("verify", "d.zip", "."); write("d/a", b"changed"); fz("verify", "d.zip", ".", ok=False)
    fz("convert", "d.zip", "d2.tar.gz")
    with tarfile.open("d2.tar.gz") as t:
        assert t.extractfile("d/b").read() == b"same content"
    fz("a", "d.zip", "d", ok=False)                       # no silent overwrite
    fz("x", "d.zip", "-o", "r"); fz("x", "d.zip", "-o", "r", "--rename")
    assert os.path.exists("r/d/a (1)")
    fz("x", "d.zip", "d/c", "-o", "one"); assert os.listdir("one/d") == ["c"]
    assert fz("hash", "d/c").split()[0] == hashlib.sha256(b"Needle In Here").hexdigest()

for t in (zip_create, zip_extract_foreign, zip_legacy_password, zip_aes, zip_aes_matches_spec, tar_formats,
          gzip_and_xz, sevenz, sevenz_create, fzx_format, fzs_format, split_volumes, recovery, hostile_input, damaged_never_crashes, tools):
    test(t)
os.chdir("/")
shutil.rmtree(WORK, ignore_errors=True)
print(f"\n{passed} passed, {len(failed)} failed {failed if failed else ''}")
sys.exit(1 if failed else 0)
