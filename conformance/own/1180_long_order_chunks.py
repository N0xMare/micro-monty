# Ordering of long str and bytes whose first difference falls at each byte
# of a 32-byte chunk and past it, as an ordering compare may skip equal
# chunks (32 bytes on musl and wasm32) before it reads bytes, and the
# searches whose candidates compare that way.
def firsts(make):
    out = []
    for size in (31, 32, 33, 64, 70, 96, 300):
        for at in range(size):
            lo, hi = make(size, at)
            out.append((lo < hi, hi < lo, lo <= hi, lo > hi, min(lo, hi) is lo, max(hi, lo) is hi))
            out.append((sorted([hi, lo, hi]) == [lo, hi, hi], (lo, 1) < (hi, 0), [hi] > [lo]))
    return out


def byte_pair(size, at):
    # 0x7f against 0x80: wrong if a byte or word compares signed.
    base = bytes((i * 37 + 11) % 256 for i in range(size))
    return base[:at] + b'\x7f' + base[at + 1:], base[:at] + b'\x80' + base[at + 1:]


def low_high(size, at):
    # Low byte of a word higher on one side, high byte higher on the other:
    # wrong if a word compares little-endian.
    base = bytearray(b'm' * size)
    lo, hi = bytearray(base), bytearray(base)
    lo[at] = ord('a')
    hi[at] = ord('b')
    if at + 1 < size:
        lo[at + 1] = ord('z')
    return bytes(lo), bytes(hi)


def str_pair(size, at):
    base = 'é' * size
    return base[:at] + 'a' + base[at + 1:], base[:at] + '\U0001f642' + base[at + 1:]


for name, make in [('bytes', byte_pair), ('words', low_high), ('str', str_pair)]:
    rows = firsts(make)
    print(name, len(rows), all(r == (True, False, True, False, True, True) for r in rows[::2]),
          all(r == (True, True, True) for r in rows[1::2]))

# A prefix orders first; equal texts order equal.
for size in (0, 1, 31, 32, 33, 64, 65):
    p = 'q' * size
    print(size, p < p + 'q', p + 'q' > p, p <= p + '', p >= p + '', b'q' * size < b'q' * (size + 1))
print(bytearray(b'\xff' * 40) < b'\xff' * 40 + b'\x00', b'\x00' * 40 < bytearray(b'\x00' * 39 + b'\x01'))
print(sorted(['b' * 40, 'a' * 64 + 'c', 'a' * 64 + 'b', 'a' * 63, 'a' * 64]))

# Searches with long needles, found and not, from either end.
hay = 'ab' * 300 + 'x' + 'ab' * 300
for needle in ['ab' * 40 + 'x', 'x' + 'ba' * 40, 'ab' * 40 + 'y', 'b' + 'ab' * 50]:
    print(hay.find(needle), hay.rfind(needle), hay.count(needle), needle in hay, len(hay.split(needle)))
    nb = needle.encode()
    print(hay.encode().find(nb), hay.encode().rfind(nb), hay.startswith(needle), hay.endswith(needle))
