# bytes and bytearray translate(None, d) and strip/lstrip/rstrip(d) with a
# set d longer than 256 bytes, which is marked sixteen bytes a round with
# the rest one at a time: the one byte that differs sits in a full round,
# in the rest, first or last, for lengths on both sides of a multiple of 16.
data = bytes(range(256)) + b'zaab azb ~\x00\xff'
for n in (257, 271, 272, 273, 287, 288, 300):
    filler = (b'ab' * n)[:n]
    for k in (0, 15, 16, n - 17, n - 2, n - 1):
        d = bytearray(filler)
        d[k] = 0x7e
        d = bytes(d)
        out = data.translate(None, d)
        print(n, k, len(out), out.count(b'~'), data.strip(d)[:3], data.lstrip(d)[:3], data.rstrip(d)[-3:])
        assert bytearray(data).translate(None, bytearray(d)) == out
        assert bytearray(data).strip(d) == data.strip(d)
print(b'~ab~'.strip(b'ab' * 200 + b'~'), b'~ab~'.strip(b'ab' * 200), (b'ab' * 200 + b'~').translate(None, b'ab' * 200))
